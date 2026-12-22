//! A real input gesture whose window is watched, and the log of its escape.

use crate::control::off;
use crate::loan::{Location, Permit};
use crate::mac::aerospace::AeroSpace;
use crate::mac::{app, claims};
use crate::model::WindowTarget;
use agent_screen_model::containment::{ManagedOn, mover};
use gpui::AsyncApp;
use objc2::MainThreadMarker;
use std::time::Instant;

pub(super) struct Gesture {
    pub(super) request: u64,
    pub(super) before: Location,
    /// Whether the window was recorded on the display before the input. An
    /// unrecorded one is never moved.
    pub(super) recorded: bool,
    pub(super) permit: Permit,
    pub(super) since: Instant,
}

/// What the running window manager says about a window.
enum Filed {
    Nowhere,
    AeroSpace(String),
    Unreadable,
}

impl Filed {
    fn read(window: u32) -> Self {
        match AeroSpace::current() {
            Some(aerospace) => match aerospace.whereabouts(window) {
                Ok(Some((monitor, _))) => Self::AeroSpace(monitor),
                Ok(None) => Self::Nowhere,
                Err(_) => Self::Unreadable,
            },
            None if claims::requires_confirmation() => Self::Unreadable,
            None => Self::Nowhere,
        }
    }

    fn managed_on(&self) -> ManagedOn<'_> {
        match self {
            Self::Nowhere => ManagedOn::Nowhere,
            Self::AeroSpace(monitor) => ManagedOn::Monitor(monitor),
            Self::Unreadable => ManagedOn::Unreadable,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Nowhere => "none",
            Self::AeroSpace(_) => "aerospace",
            Self::Unreadable => "unreadable",
        }
    }
}

impl Gesture {
    /// Log one escape, and what is done about it. Asks the window manager,
    /// so it runs only once the window has left.
    pub(super) async fn log_escape(&self, target: WindowTarget, action: &str, cx: &AsyncApp) {
        let elapsed_ms = self.since.elapsed().as_millis();
        let (after, filed) = off(cx, move || {
            (Location::read(target), Filed::read(target.window_id))
        })
        .await;
        let landed = after
            .display
            .zip(MainThreadMarker::new())
            .and_then(|(display, mtm)| app::screen_name(display, mtm));
        tracing::warn!(
            "real_input escape: request={} window={} pid={} before={} after={after} record={} managed_by={} mover={:?} elapsed_ms={elapsed_ms} action={action}",
            self.request,
            target.window_id,
            target.pid,
            self.before,
            self.recorded,
            filed.name(),
            mover(filed.managed_on(), landed.as_deref()),
        );
    }
}
