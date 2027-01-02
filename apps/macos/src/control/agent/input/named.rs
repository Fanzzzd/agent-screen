//! A press in the window its action names.

use super::super::Args;
use super::super::wire::{own_windows, window_id_arg};
use crate::control::off;
use crate::control::server::ControlError;
use crate::control::server::cast::id32;
use crate::mac::input::{Admit, Only, host_at, landing_at, window_in};
use crate::mac::{cg, windows};
use crate::model::DisplayId;
use gpui::AsyncApp;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// The window a press at `at` that names `window` on display `id` goes to,
/// None where there is none, or why it would miss. Both come from one look,
/// so the window found is the one that was checked. Blocking.
pub(in crate::control::agent) fn aimed_host(
    at: (f64, f64),
    window: u32,
    id: DisplayId,
) -> Result<Option<u32>, String> {
    let Some(target) = window_in(window, cg::display_bounds(id)) else {
        return Err(format!("window {window} is no longer on display {id}"));
    };
    let Some(landing) = landing_at(at) else {
        return Ok(None);
    };
    let over = landing.window.window;
    if landing.window.pid != target.pid {
        // What sits above the panels, as an input method's candidates do, may
        // be another process's.
        if !(0..=8).contains(&landing.level) {
            return Ok(Some(over));
        }
        return Err(format!(
            "window {over} of another app covers that point of window {window} and could not go behind it. Move or close window {over}, or act on an element of window {window} instead"
        ));
    }
    if windows::lands_beside(&landing, target) {
        return Err(format!(
            "window {over} of the same app is at that point, not window {window}. To act in window {over}, name that one. Otherwise move or close it, or act on an element of window {window}"
        ));
    }
    Ok(Some(over))
}

/// A press that goes only to the window found at its point once the named
/// window was known to take it there.
pub(in crate::control::agent) struct NamedPress {
    at: (f64, f64),
    named: u32,
    only: Only,
}

impl NamedPress {
    /// None for a press that names no window, or that a queued element
    /// action binds to its own.
    pub(super) async fn look(
        id: DisplayId,
        p: &Args<'_>,
        at: (f64, f64),
        cx: &mut AsyncApp,
    ) -> Result<Option<Self>, ControlError> {
        let Some(named) = window_id_arg(p)
            .filter(|_| own_windows(p).is_none())
            .map(id32)
        else {
            return Ok(None);
        };
        let host = off(cx, move || aimed_host(at, named, id))
            .await
            .map_err(|why| {
                ControlError::failed(format!("nothing was sent: {why}")).with_sent(false)
            })?;
        Ok(Some(Self {
            at,
            named,
            only: Only {
                // Just outside a window, a press takes its edge: that of the
                // named one alone.
                host: host.unwrap_or(named),
                missed: Arc::default(),
            },
        }))
    }

    pub(super) fn only(&self) -> Only {
        self.only.clone()
    }

    /// An error unless `window`, which an action found at the point itself,
    /// is the one the press is bound to.
    pub(in crate::control::agent) fn takes(&self, window: u32) -> Result<(), ControlError> {
        self.only
            .missed
            .store(window != self.only.host, Ordering::Relaxed);
        self.check()
    }

    /// `only`, for a press through accessibility.
    pub(super) fn admit(&self) -> Admit {
        let (at, only) = (self.at, self.only());
        Box::new(move || {
            let there = host_at(at).is_some_and(|(now, _)| now.window_id == only.host);
            only.missed.store(!there, Ordering::Relaxed);
            there
        })
    }

    /// The error of a press that was held back.
    pub(super) fn check(&self) -> Result<(), ControlError> {
        if !self.only.missed.load(Ordering::Relaxed) {
            return Ok(());
        }
        Err(ControlError::failed(format!(
            "nothing was sent: the press at that point would have gone to another window than {}. Take a screenshot before you act again",
            self.named
        ))
        .with_sent(false))
    }
}
