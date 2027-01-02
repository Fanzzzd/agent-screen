//! A real input gesture whose window is watched, and the log of its escape.

use crate::control::off;
use crate::loan::{Location, Permit, Watched};
use crate::mac::aerospace::AeroSpace;
use crate::mac::{app, claims};
use crate::model::WindowTarget;
use agent_screen_model::containment::{ManagedOn, REAL_INPUT_WATCH, mover};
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
    /// When the input was out.
    pub(super) since: Instant,
}

impl Gesture {
    /// The watch's time runs from `ended`, however late the watch begins.
    pub(super) fn new(request: u64, window: Watched, ended: Instant) -> Self {
        Self {
            request,
            before: window.before,
            recorded: window.record.is_some(),
            permit: window.permit.until(ended + REAL_INPUT_WATCH),
            since: ended,
        }
    }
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

/// Where a window that left its display was found.
pub(super) struct Escape {
    after: Location,
    landed: Option<String>,
    elapsed_ms: u128,
}

impl Escape {
    /// Never asks the window manager, whose answer can take seconds.
    pub(super) async fn read(gesture: &Gesture, target: WindowTarget, cx: &AsyncApp) -> Self {
        let elapsed_ms = gesture.since.elapsed().as_millis();
        let after = off(cx, move || Location::read(target)).await;
        let landed = after
            .display
            .zip(MainThreadMarker::new())
            .and_then(|(display, mtm)| app::screen_name(display, mtm));
        Self {
            after,
            landed,
            elapsed_ms,
        }
    }

    /// Log the escape and what is done about it, on a task of its own: the
    /// window manager may take seconds to say where it files the window.
    pub(super) fn log(
        self,
        gesture: &Gesture,
        target: WindowTarget,
        action: String,
        cx: &AsyncApp,
    ) {
        let (request, before, recorded) = (gesture.request, gesture.before, gesture.recorded);
        cx.background_executor()
            .spawn(async move {
                let filed = Filed::read(target.window_id);
                tracing::warn!(
                    "real_input escape: request={request} window={} pid={} before={before} after={} record={recorded} managed_by={} mover={:?} elapsed_ms={} action={action}",
                    target.window_id,
                    target.pid,
                    self.after,
                    filed.name(),
                    mover(filed.managed_on(), self.landed.as_deref()),
                    self.elapsed_ms,
                );
            })
            .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac::input::Forwarder;

    #[test]
    fn a_watch_that_begins_late_has_only_the_time_left_since_the_input() {
        let target = WindowTarget {
            pid: 40,
            window_id: 701_301,
        };
        let gesture = |ended| {
            let window = Watched {
                target,
                before: Location {
                    frame: None,
                    display: None,
                    claim: None,
                },
                record: Some(1),
                permit: Permit::for_test(Forwarder::for_display(701), target.window_id),
            };
            Gesture::new(1, window, ended)
        };
        let now = Instant::now();
        assert!(!gesture(now).permit.expired());
        let earlier = now.checked_sub(REAL_INPUT_WATCH).unwrap();
        assert!(gesture(earlier).permit.expired());
    }
}
