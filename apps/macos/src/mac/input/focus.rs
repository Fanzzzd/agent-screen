use super::on_agent_display_at;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::key_window::{
    AppWindow, KeyWindow, PostGate, RemoteWindow, key_window, remote_key_window,
};
use std::thread;
use std::time::Duration;

/// Result of a live frontmost reachability check before posting a key (#696).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LiveReach {
    Safe,
    /// Focus moved to a disallowed window or unreadable focus (`self.refused`
    /// or `Busy::KeyWindow` populated).
    Refused,
    /// Focus stayed on the Agent Display, but a remote `FrontStream` now sees a
    /// host user window off-display and must re-gate through Accessibility.
    Regate,
}

/// Result of preparing a target window for keyboard input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyPrep {
    /// Target is picked, focused/woken if needed, and ready for keys.
    Ready,
    /// No window can take keys, or stopped/refused/lost/busy.
    Unavailable,
    /// Target or host became frontmost before or during background-gated
    /// wake/focus preparation (or a frontmost remote stream saw an off-display
    /// host window); nothing was sent and the caller must re-gate.
    Regate,
}

/// Outcome of a background wake or focus-record step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WakeOutcome {
    /// Completed normally (or no wake/focus was needed).
    Done,
    /// Target or host became frontmost before sending the focus record or wake
    /// click; both were suppressed and a gated caller must re-gate.
    Regate,
    /// Aborted due to Takeover (`stopped`) or missing mouse event.
    Stopped,
}

/// Run the background wake sequence (`find_point` -> optional `send_focus` ->
/// `prepare_click` -> `deliver_click`), checking `stopped` and `fronted`
/// (target or host frontmost) before and after every blocking step so a host
/// coming to the front during AX lookup, focus settle, or routing suppresses
/// both the focus record and wake click and returns `WakeOutcome::Regate`.
#[expect(
    clippy::too_many_arguments,
    reason = "injectable step callbacks for deterministic wake race testing"
)]
pub(super) fn run_background_wake_with<S, Click>(
    state: &mut S,
    record: bool,
    stopped: &dyn Fn() -> bool,
    fronted: &dyn Fn() -> bool,
    find_point: impl FnOnce() -> Option<(f64, f64)>,
    on_before_send: impl FnOnce(&mut S),
    send_focus: impl FnOnce(&mut S) -> WakeOutcome,
    mark_focused: impl FnOnce(&mut S),
    prepare_click: impl FnOnce(&mut S, (f64, f64)) -> Option<Click>,
    deliver_click: impl FnOnce(&mut S, Click) -> WakeOutcome,
) -> WakeOutcome {
    if stopped() {
        return WakeOutcome::Stopped;
    }
    if fronted() {
        return WakeOutcome::Regate;
    }
    let at = find_point();
    if stopped() {
        return WakeOutcome::Stopped;
    }
    if fronted() {
        return WakeOutcome::Regate;
    }
    let Some(at) = at else {
        return if record {
            send_focus(state)
        } else {
            WakeOutcome::Done
        };
    };
    on_before_send(state);
    if record {
        match send_focus(state) {
            WakeOutcome::Done => {}
            other => return other,
        }
    } else {
        mark_focused(state);
    }
    if stopped() {
        return WakeOutcome::Stopped;
    }
    if fronted() {
        return WakeOutcome::Regate;
    }
    let Some(click) = prepare_click(state, at) else {
        return WakeOutcome::Stopped;
    };
    if stopped() {
        return WakeOutcome::Stopped;
    }
    if fronted() {
        return WakeOutcome::Regate;
    }
    deliver_click(state, click)
}

/// Orchestrate the post-pick wake, focus, and reachability phase of
/// `focus_something_waking_checked` so both panel-wake and sibling focus-wake
/// paths honor `gate` and return `KeyPrep::Regate` if the target or host
/// becomes frontmost before or during preparation (#696).
#[expect(
    clippy::too_many_arguments,
    reason = "injectable step callbacks for deterministic wake/focus gate testing"
)]
pub(super) fn prepare_wake_and_focus_with<S>(
    state: &mut S,
    is_remote: bool,
    wake: bool,
    gate: Option<PostGate>,
    stopped: &dyn Fn() -> bool,
    fronted: &dyn Fn() -> bool,
    check_front_remote: impl FnOnce(&mut S, PostGate) -> LiveReach,
    wake_panel: impl FnOnce(&mut S) -> WakeOutcome,
    focus_waking: impl FnOnce(&mut S) -> WakeOutcome,
    keys_reach: impl FnOnce(&mut S) -> bool,
) -> KeyPrep {
    if stopped() {
        return KeyPrep::Unavailable;
    }
    let is_front_now = fronted();
    if gate == Some(PostGate::Background) && is_front_now {
        return KeyPrep::Regate;
    }
    if wake {
        if is_remote && is_front_now {
            match check_front_remote(state, gate.unwrap_or(PostGate::FrontDiscrete)) {
                LiveReach::Safe => {}
                LiveReach::Refused => return KeyPrep::Unavailable,
                LiveReach::Regate => return KeyPrep::Regate,
            }
        } else if !is_front_now {
            match wake_panel(state) {
                WakeOutcome::Done => {}
                WakeOutcome::Stopped => return KeyPrep::Unavailable,
                WakeOutcome::Regate if gate.is_some() => return KeyPrep::Regate,
                WakeOutcome::Regate => {}
            }
        }
        if stopped() {
            return KeyPrep::Unavailable;
        }
        if gate == Some(PostGate::Background) && fronted() {
            return KeyPrep::Regate;
        }
    }
    match focus_waking(state) {
        WakeOutcome::Done => {}
        WakeOutcome::Stopped => return KeyPrep::Unavailable,
        WakeOutcome::Regate if gate.is_some() => return KeyPrep::Regate,
        WakeOutcome::Regate => {}
    }
    if stopped() {
        return KeyPrep::Unavailable;
    }
    if gate == Some(PostGate::Background) && fronted() {
        return KeyPrep::Regate;
    }
    if wake {
        if !keys_reach(state) {
            return KeyPrep::Unavailable;
        }
        if gate == Some(PostGate::Background) && fronted() {
            return KeyPrep::Regate;
        }
    }
    KeyPrep::Ready
}

/// Where keys posted to `target`'s app go, asked up to `tries` times 40 ms
/// apart until they stay on the Agent Displays, with the host app's windows as
/// last listed. Stops early if `stopped()` turns true (Takeover).
///
/// When `target.pid != host.pid` (an out-of-process hosted panel such as
/// `NSOpenPanel` or its Go-to-Folder sub-sheet, #696), checks BOTH the remote
/// view process's focused window and the host app's focused window against the
/// host app's on-screen windows and the remote process's panel bounds.
pub(super) fn key_window_now_checked(
    target: WindowTarget,
    host: WindowTarget,
    tries: usize,
    stopped: &dyn Fn() -> bool,
) -> (KeyWindow, Vec<crate::mac::windows::Window>) {
    let mut last = (KeyWindow::Elsewhere(None), Vec::new());
    for attempt in 0..tries {
        if stopped() {
            return (KeyWindow::Elsewhere(None), Vec::new());
        }
        if attempt > 0 {
            thread::sleep(Duration::from_millis(40));
            if stopped() {
                return (KeyWindow::Elsewhere(None), Vec::new());
            }
        }
        if target.pid == host.pid {
            let focused = crate::mac::ax::focused_window_id(target.pid);
            if stopped() {
                return (KeyWindow::Elsewhere(None), Vec::new());
            }
            if focused == Some(target.window_id) {
                return (KeyWindow::Target, Vec::new());
            }
            let windows: Vec<_> = crate::mac::windows::all()
                .into_iter()
                .filter(|w| w.target.pid == target.pid)
                .collect();
            let home = windows
                .iter()
                .find(|w| w.target.window_id == target.window_id)
                .and_then(|w| display_id_at(w.bounds));
            let listed: Vec<_> = windows
                .iter()
                .map(|w| {
                    let on_agent_display = on_agent_display_at(w.bounds);
                    AppWindow {
                        id: w.target.window_id,
                        on_agent_display,
                        on_other_display: on_agent_display
                            && home.is_some_and(|home| display_id_at(w.bounds) != Some(home)),
                    }
                })
                .collect();
            let reach = key_window(target.window_id, focused, &listed);
            if reach.safe() {
                return (reach, windows);
            }
            last = (reach, windows);
            continue;
        }

        // Out-of-process remote panel (`target.pid != host.pid`): check both
        // the remote XPC/appex process and the host app (#696).
        let remote_focused = crate::mac::ax::focused_window_id(target.pid);
        if stopped() {
            return (KeyWindow::Elsewhere(None), Vec::new());
        }
        let host_focused = crate::mac::ax::focused_window_id(host.pid);
        if stopped() {
            return (KeyWindow::Elsewhere(None), Vec::new());
        }
        let windows: Vec<_> = crate::mac::windows::all()
            .into_iter()
            .filter(|w| w.target.pid == host.pid)
            .collect();
        let remote_pairs =
            resolve_remote_views_with(target.window_id, remote_focused, attempt > 0, |fresh| {
                super::routing::remote_views_for(target.pid, fresh)
            });
        let home = windows
            .iter()
            .find(|w| w.target.window_id == host.window_id)
            .and_then(|w| display_id_at(w.bounds))
            .or_else(|| {
                remote_pairs
                    .iter()
                    .find(|&&(remote_id, _, _)| remote_id == target.window_id)
                    .and_then(|&(_, _, b)| display_id_at(b))
            });
        let host_listed: Vec<_> = windows
            .iter()
            .map(|w| {
                let on_agent_display = on_agent_display_at(w.bounds);
                AppWindow {
                    id: w.target.window_id,
                    on_agent_display,
                    on_other_display: on_agent_display
                        && home.is_some_and(|home| display_id_at(w.bounds) != Some(home)),
                }
            })
            .collect();
        let remote_listed: Vec<_> = remote_pairs
            .iter()
            .map(|&(remote_id, host_id, bounds)| {
                let on_agent_display = on_agent_display_at(bounds);
                RemoteWindow {
                    remote_id,
                    host_id,
                    on_agent_display,
                    on_other_display: on_agent_display
                        && home.is_some_and(|home| display_id_at(bounds) != Some(home)),
                }
            })
            .collect();
        let reach = remote_key_window(
            target.window_id,
            host.window_id,
            remote_focused,
            host_focused,
            &host_listed,
            &remote_listed,
        );
        if reach.safe() {
            return (reach, windows);
        }
        last = (reach, windows);
    }
    last
}

/// The display a window framed `bounds` is on.
fn display_id_at(bounds: Rect) -> Option<crate::model::DisplayId> {
    crate::mac::cg::active_displays()
        .into_iter()
        .find(|&d| crate::mac::cg::display_bounds(d).contains(bounds.mid()))
}

/// The display window `id` is on, checking on-screen windows first and
/// falling back to off-screen remote panel views (#696).
pub(super) fn display_id_of(id: u32) -> Option<crate::model::DisplayId> {
    crate::mac::windows::find(id)
        .map(|w| w.bounds)
        .or_else(|| super::routing::remote_view_bounds(id))
        .and_then(display_id_at)
}

/// The bounds of the display window `id` is on.
pub(super) fn display_of(id: u32) -> Option<Rect> {
    let window = crate::mac::windows::find(id)?;
    crate::mac::cg::active_displays()
        .into_iter()
        .map(crate::mac::cg::display_bounds)
        .find(|area| area.contains(window.bounds.mid()))
}

/// For a document window that draws its own title bar, a point 10 pt
/// outside its top-left corner. AppKit routes a click posted there to the
/// window by number and makes it key, but no view is there, and it is
/// beyond the 4 pt ring where a press resizes. Without it, AppKit drops the
/// next press as the window's first mouse, and every drag event after it
/// (custom-title-bar-first-press.md). Not for panels, lists and pop-ups:
/// they may close on a press outside them.
pub(super) fn beside(target: WindowTarget, bounds: Rect) -> Option<(f64, f64)> {
    let document = crate::mac::windows::find(target.window_id).is_some_and(|w| w.layer == 0);
    (document && crate::mac::ax::is_standard_window(target))
        .then_some((bounds.x - 10.0, bounds.y - 10.0))
}

/// A point on the strip along a window's top edge with nothing to press
/// there, as a tab in a full tab bar would be.
pub(super) fn title_bar_point(target: WindowTarget, bounds: Rect) -> Option<(f64, f64)> {
    [0.5, 0.6, 0.7, 0.8, 0.4, 0.3]
        .map(|f| (bounds.x + bounds.width * f, bounds.y + 6.0))
        .into_iter()
        .find(|&at| crate::mac::ax::on_title_bar(target, bounds, at))
}

/// Whether a cached remote-view snapshot must refresh live from
/// `cg::remote_panels()` before classifying focus (#696): true when
/// `remote_focused` is absent from `cached` (for example a newly opened
/// Go-to-Folder sheet whose host geometry stayed unchanged within
/// `PANEL_CACHE_TTL`), unknown (`None`), or `target_remote_id` is missing.
pub(super) fn needs_fresh_remote_views(
    target_remote_id: u32,
    remote_focused: Option<u32>,
    cached: &[(u32, u32, Rect)],
) -> bool {
    let has = |id: u32| cached.iter().any(|&(remote_id, _, _)| remote_id == id);
    !has(target_remote_id) || remote_focused.is_none_or(|id| !has(id))
}

fn resolve_remote_views_with(
    target_remote_id: u32,
    remote_focused: Option<u32>,
    force_fresh: bool,
    mut load: impl FnMut(bool) -> Vec<(u32, u32, Rect)>,
) -> Vec<(u32, u32, Rect)> {
    let pairs = load(force_fresh);
    if !force_fresh && needs_fresh_remote_views(target_remote_id, remote_focused, &pairs) {
        load(true)
    } else {
        pairs
    }
}

#[cfg(test)]
mod remote_cache_tests {
    use super::{needs_fresh_remote_views, resolve_remote_views_with};
    use crate::model::Rect;
    use agent_screen_model::key_window::{AppWindow, KeyWindow, RemoteWindow, remote_key_window};

    #[test]
    fn newly_opened_remote_sheet_missing_from_cache_refreshes_and_stays_safe() {
        let on_agent = Rect::new(2000.0, 100.0, 600.0, 400.0);
        let sheet_rect = Rect::new(2100.0, 180.0, 420.0, 120.0);
        let cached = vec![(8440, 49295, on_agent)];
        let fresh = vec![(8440, 49295, on_agent), (8441, 49301, sheet_rect)];

        assert!(needs_fresh_remote_views(8440, Some(8441), &cached));

        let mut fresh_calls = 0usize;
        let resolved = resolve_remote_views_with(8440, Some(8441), false, |want_fresh| {
            if want_fresh {
                fresh_calls += 1;
                fresh.clone()
            } else {
                cached.clone()
            }
        });
        assert_eq!(fresh_calls, 1);

        let host_listed = [
            AppWindow {
                id: 49295,
                on_agent_display: true,
                on_other_display: false,
            },
            AppWindow {
                id: 49301,
                on_agent_display: true,
                on_other_display: false,
            },
            AppWindow {
                id: 10,
                on_agent_display: false,
                on_other_display: false,
            },
        ];
        let remote_listed: Vec<_> = resolved
            .iter()
            .map(|&(remote_id, host_id, _)| RemoteWindow {
                remote_id,
                host_id,
                on_agent_display: true,
                on_other_display: false,
            })
            .collect();
        assert_eq!(
            remote_key_window(
                8440,
                49295,
                Some(8441),
                Some(49301),
                &host_listed,
                &remote_listed,
            ),
            KeyWindow::AgentDisplay
        );

        // Once the cache contains both target and focused sheet, no fresh scan runs.
        let mut cached_fresh_calls = 0usize;
        let hit = resolve_remote_views_with(8440, Some(8441), false, |want_fresh| {
            if want_fresh {
                cached_fresh_calls += 1;
            }
            fresh.clone()
        });
        assert_eq!(cached_fresh_calls, 0);
        assert_eq!(hit.len(), 2);

        // Unknown remote focus or missing target triggers a fresh scan.
        assert!(needs_fresh_remote_views(8440, None, &fresh));
        assert!(needs_fresh_remote_views(8440, Some(8440), &[]));
    }
}

#[cfg(test)]
mod wake_gate_tests {
    use super::{
        KeyPrep, LiveReach, WakeOutcome, prepare_wake_and_focus_with, run_background_wake_with,
    };
    use agent_screen_model::key_window::PostGate;
    use std::cell::Cell;

    #[derive(Default)]
    struct WakeLog(Vec<&'static str>);

    struct FakeClick;

    #[test]
    fn host_becoming_frontmost_during_remote_panel_ax_lookup_suppresses_focus_and_click() {
        let host_front = Cell::new(false);
        let mut log = WakeLog::default();

        let prep = prepare_wake_and_focus_with(
            &mut log,
            true,
            true,
            Some(PostGate::Background),
            &|| false,
            &|| host_front.get(),
            |_, _| panic!("front remote check should not run on background gate"),
            |log| {
                run_background_wake_with(
                    log,
                    true,
                    &|| false,
                    &|| host_front.get(),
                    || {
                        // Host activates while AX title_bar_point is running.
                        host_front.set(true);
                        Some((2100.0, 120.0))
                    },
                    |_| panic!("on_before_send must not run after host becomes frontmost"),
                    |log| {
                        log.0.push("focus");
                        WakeOutcome::Done
                    },
                    |_| {},
                    |log, _| {
                        log.0.push("prepare_click");
                        Some(FakeClick)
                    },
                    |log, _| {
                        log.0.push("deliver_click");
                        WakeOutcome::Done
                    },
                )
            },
            |log| {
                log.0.push("focus_waking");
                WakeOutcome::Done
            },
            |log| {
                log.0.push("keys_reach");
                true
            },
        );

        assert_eq!(prep, KeyPrep::Regate);
        assert!(log.0.is_empty());
    }

    #[test]
    fn host_becoming_frontmost_during_sibling_focus_wake_without_title_bar_suppresses_focus() {
        let host_front = Cell::new(false);
        let mut log = WakeLog::default();

        let prep = prepare_wake_and_focus_with(
            &mut log,
            true,
            true,
            Some(PostGate::Background),
            &|| false,
            &|| host_front.get(),
            |_, _| LiveReach::Safe,
            |_| WakeOutcome::Done,
            |log| {
                run_background_wake_with(
                    log,
                    true,
                    &|| false,
                    &|| host_front.get(),
                    || {
                        // Host activates during title_bar_point/beside fallback lookup.
                        host_front.set(true);
                        None
                    },
                    |_| {},
                    |log| {
                        log.0.push("focus");
                        WakeOutcome::Done
                    },
                    |_| {},
                    |_, _| Some(FakeClick),
                    |log, _| {
                        log.0.push("deliver_click");
                        WakeOutcome::Done
                    },
                )
            },
            |log| {
                log.0.push("keys_reach");
                true
            },
        );

        assert_eq!(prep, KeyPrep::Regate);
        assert!(log.0.is_empty());
    }

    #[test]
    fn host_becoming_frontmost_during_click_routing_suppresses_wake_click() {
        let host_front = Cell::new(false);
        let mut log = WakeLog::default();

        let outcome = run_background_wake_with(
            &mut log,
            true,
            &|| false,
            &|| host_front.get(),
            || Some((2100.0, 120.0)),
            |_| {},
            |log| {
                log.0.push("focus");
                WakeOutcome::Done
            },
            |_| {},
            |_, _| {
                host_front.set(true);
                Some(FakeClick)
            },
            |log, _| {
                log.0.push("deliver_click");
                WakeOutcome::Done
            },
        );

        assert_eq!(outcome, WakeOutcome::Regate);
        assert_eq!(log.0, ["focus"]);
    }

    #[test]
    fn background_host_completes_wake_and_front_stream_regates_on_off_display_window() {
        let mut log = WakeLog::default();

        let ready = prepare_wake_and_focus_with(
            &mut log,
            true,
            true,
            Some(PostGate::Background),
            &|| false,
            &|| false,
            |_, _| panic!("front check should not run in background"),
            |log| {
                run_background_wake_with(
                    log,
                    true,
                    &|| false,
                    &|| false,
                    || Some((2100.0, 120.0)),
                    |_| {},
                    |log| {
                        log.0.push("focus");
                        WakeOutcome::Done
                    },
                    |_| {},
                    |log, _| {
                        log.0.push("prepare_click");
                        Some(FakeClick)
                    },
                    |log, _| {
                        log.0.push("deliver_click");
                        WakeOutcome::Done
                    },
                )
            },
            |_| WakeOutcome::Done,
            |_| true,
        );
        assert_eq!(ready, KeyPrep::Ready);
        assert_eq!(log.0, ["focus", "prepare_click", "deliver_click"]);

        let regate = prepare_wake_and_focus_with(
            &mut log,
            true,
            true,
            Some(PostGate::FrontStream),
            &|| false,
            &|| true,
            |_, gate| {
                assert_eq!(gate, PostGate::FrontStream);
                LiveReach::Regate
            },
            |_| panic!("wake_panel must not run when host is already frontmost"),
            |_| panic!("focus_waking must not run after front check regates"),
            |_| true,
        );
        assert_eq!(regate, KeyPrep::Regate);
    }
}
