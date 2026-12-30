use super::{FrontState, combine_front_state, on_agent_display_at};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::key_window::{
    AppWindow, KeyWindow, PostGate, RemoteWindow, key_window, remote_key_window, stream_key_allowed,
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
    /// Target or host became frontmost (or front state was `Unknown`) before
    /// sending the focus record or wake click; both were suppressed and a gated
    /// caller must re-gate.
    Regate,
    /// Aborted due to Takeover (`stopped`) or missing mouse event.
    Stopped,
}

/// Outcome of a guarded agent key-down (and paired key-up when applicable) (#696).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyDelivery {
    /// Key-down was accepted and posted (along with any paired key-up).
    Sent,
    /// Aborted due to Takeover or cancellation (`stopped`).
    Stopped,
    /// Rejected by frontmost/host state (`Front` on `Background` gate,
    /// `Unknown` on any gate, or `LiveReach::Regate` on a front gate); caller
    /// must re-gate without incrementing delivery counts.
    Regate,
    /// Live focus check refused delivery (`LiveReach::Refused`; `refused` or
    /// `Busy::KeyWindow` already populated).
    Refused,
    /// App Turn was not granted (`app_turn::take_while` returned false without
    /// cancellation or frontmost rejection).
    Busy,
    /// macOS couldn't make the key's events: nothing was posted.
    Unbuilt,
}

/// Whether `front` rules out keys authorized as `gate`: always when
/// WindowServer can't say, and whenever a background-gated app is in front.
pub(super) fn gate_blocks(gate: Option<PostGate>, front: FrontState) -> bool {
    front == FrontState::Unknown
        || (gate == Some(PostGate::Background) && front.blocks_background())
}

/// Send `text` one character at a time: `build` its events, then `press` them,
/// told how many went before. Stops at the first character that can't be built
/// or isn't accepted, so nothing after it goes out. How many were accepted,
/// and `Sent` when that is all of them.
pub(super) fn stream_keys_with<S, E>(
    state: &mut S,
    text: &str,
    stopped: &dyn Fn() -> bool,
    mut build: impl FnMut(&S, char) -> Option<E>,
    mut press: impl FnMut(&mut S, usize, E) -> KeyDelivery,
) -> (usize, KeyDelivery) {
    let mut accepted = 0;
    for character in text.chars() {
        if stopped() {
            return (accepted, KeyDelivery::Stopped);
        }
        let Some(events) = build(state, character) else {
            tracing::warn!("input: macOS made no key event for character {accepted}; stopped");
            return (accepted, KeyDelivery::Unbuilt);
        };
        match press(state, accepted, events) {
            KeyDelivery::Sent => accepted += 1,
            end => return (accepted, end),
        }
    }
    (accepted, KeyDelivery::Sent)
}

/// What a wake click may do about the app being in front.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WakeKind {
    /// Tell the app in the background it has focus, then click.
    Record,
    /// Click only: the app in the background names a key window.
    Click,
    /// Click only, in an app a Keyboard Borrow has brought to the front,
    /// which the user allowed (ADR 0008).
    Borrowed,
}

impl WakeKind {
    /// `front` as it bears on this wake: a borrow expects its app in front.
    /// `Unknown` holds back every kind.
    pub(super) fn bearing(self, front: FrontState) -> FrontState {
        match (self, front) {
            (Self::Borrowed, FrontState::Front) => FrontState::Background,
            _ => front,
        }
    }
}

/// Run the background wake sequence (`find_point` -> optional `send_focus` ->
/// `prepare_click` -> `deliver_click`), checking `stopped` and `front_state`
/// before and after every blocking step so host activation or `Unknown` front
/// state during AX lookup, focus settle, or routing suppresses both the focus
/// record and wake click and returns `WakeOutcome::Regate`.
#[expect(
    clippy::too_many_arguments,
    reason = "injectable step callbacks for deterministic wake race testing"
)]
pub(super) fn run_background_wake_with<S, Click>(
    state: &mut S,
    record: bool,
    stopped: &dyn Fn() -> bool,
    front_state: &dyn Fn() -> FrontState,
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
    if front_state().blocks_background() {
        return WakeOutcome::Regate;
    }
    let at = find_point();
    if stopped() {
        return WakeOutcome::Stopped;
    }
    if front_state().blocks_background() {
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
    if front_state().blocks_background() {
        return WakeOutcome::Regate;
    }
    let Some(click) = prepare_click(state, at) else {
        return WakeOutcome::Stopped;
    };
    if stopped() {
        return WakeOutcome::Stopped;
    }
    if front_state().blocks_background() {
        return WakeOutcome::Regate;
    }
    deliver_click(state, click)
}

/// When a wake click stops. Waits for an App Turn call their check with every
/// display's turns locked, so they get only `flagged`.
#[derive(Clone, Copy)]
pub(super) struct Stops<'a> {
    /// Reads only this process's flags: no WindowServer or Accessibility call.
    pub(super) flagged: &'a dyn Fn() -> bool,
    /// Every reason to stop, `flagged` included. It may ask WindowServer, as a
    /// Keyboard Borrow's does, so it never runs with the App Turns locked.
    pub(super) full: &'a dyn Fn() -> bool,
}

impl<'a> Stops<'a> {
    /// For input that only a flag stops.
    pub(super) fn flag(flagged: &'a dyn Fn() -> bool) -> Self {
        Self {
            flagged,
            full: flagged,
        }
    }
}

/// Deliver the wake click (`moved`, guarded `down`, then paired `up`).
///
/// Separates `fronted_cached` (fast local activation-cache check safe to run
/// under the global App Turn mutex) from `front_live` (live WindowServer
/// PSN-first tri-state check run after the App Turn mutex is released and after
/// post preparation, immediately before posting the event). Both `Front` and
/// `Unknown` fail closed: the window is not marked woken, mouse-up is not sent,
/// and `WakeOutcome::Regate` is returned (#696).
#[expect(
    clippy::too_many_arguments,
    reason = "injectable wait and pre-post guards for deterministic wake-click testing"
)]
pub(super) fn deliver_wake_click_with<S>(
    state: &mut S,
    stops: Stops<'_>,
    fronted_cached: &dyn Fn() -> bool,
    front_live: &dyn Fn() -> FrontState,
    deliver_moved: impl FnOnce(&mut S, &dyn Fn() -> bool, &dyn Fn() -> bool),
    deliver_down: impl FnOnce(&mut S, &dyn Fn() -> bool, &dyn Fn() -> bool) -> bool,
    mark_woken: impl FnOnce(&mut S),
    deliver_up: impl FnOnce(&mut S),
    settle: impl FnOnce(),
) -> WakeOutcome {
    let stopped = stops.full;
    if stopped() {
        return WakeOutcome::Stopped;
    }
    if combine_front_state(fronted_cached(), front_live()).blocks_background() {
        return WakeOutcome::Regate;
    }
    let rejected_by_front = std::cell::Cell::new(false);
    // Fast local-only predicate safe while holding the App Turn mutex.
    let wait_allowed = || {
        if (stops.flagged)() {
            return false;
        }
        if fronted_cached() {
            rejected_by_front.set(true);
            return false;
        }
        true
    };
    // Live WindowServer pre-post guard run after the App Turn mutex is released
    // and after `prepare_post`, immediately before posting the event.
    let post_allowed = || {
        if stopped() {
            return false;
        }
        if combine_front_state(fronted_cached(), front_live()).blocks_background() {
            rejected_by_front.set(true);
            return false;
        }
        !stopped()
    };
    deliver_moved(state, &wait_allowed, &post_allowed);
    if stopped() {
        return WakeOutcome::Stopped;
    }
    if rejected_by_front.get()
        || combine_front_state(fronted_cached(), front_live()).blocks_background()
    {
        return WakeOutcome::Regate;
    }
    if !deliver_down(state, &wait_allowed, &post_allowed) {
        return if stopped() {
            WakeOutcome::Stopped
        } else if rejected_by_front.get()
            || combine_front_state(fronted_cached(), front_live()).blocks_background()
        {
            WakeOutcome::Regate
        } else {
            WakeOutcome::Stopped
        };
    }
    mark_woken(state);
    deliver_up(state);
    settle();
    WakeOutcome::Done
}

/// Deliver an agent key-down through separated wait and pre-post guards, and
/// run `after_down` (such as posting the paired key-up) only when key-down is
/// accepted (#696).
///
/// - `wait_allowed` (run under the global App Turn mutex) checks only fast
///   local state (`stopped` and, for `PostGate::Background`, `fronted_cached`)
///   with zero WindowServer or Accessibility IPC, so `stopped` must read only
///   a local flag.
/// - `post_allowed` (run after the App Turn mutex is released and after
///   `prepare_post`, immediately before posting) revalidates `stopped`, live
///   `FrontState` (failing closed on `Unknown`), `stream_key_allowed(gate, ...)`
///   with `check_live_reach`, and a final `stopped` check.
/// - When key-down is rejected, `after_down` never runs (no unpaired key-up).
#[expect(
    clippy::too_many_arguments,
    reason = "injectable wait, pre-post, and paired-release callbacks for deterministic key-delivery testing"
)]
pub(super) fn deliver_guarded_key_with<S>(
    state: &mut S,
    gate: PostGate,
    stopped: &dyn Fn() -> bool,
    fronted_cached: &dyn Fn() -> bool,
    front_live: &dyn Fn() -> FrontState,
    mut check_live_reach: impl FnMut(&mut S) -> LiveReach,
    deliver_down: impl FnOnce(&dyn Fn() -> bool, &mut dyn FnMut() -> bool) -> bool,
    after_down: impl FnOnce(&mut S),
) -> KeyDelivery {
    if stopped() {
        return KeyDelivery::Stopped;
    }
    if gate == PostGate::Background && fronted_cached() {
        return KeyDelivery::Regate;
    }
    let wait_rejected_front = std::cell::Cell::new(false);
    let post_outcome = std::cell::Cell::new(None);
    // Fast local-only predicate safe while holding the global App Turn mutex.
    let wait_allowed = || {
        if stopped() {
            return false;
        }
        if gate == PostGate::Background && fronted_cached() {
            wait_rejected_front.set(true);
            return false;
        }
        true
    };
    let delivered = {
        let mut post_allowed = || {
            if stopped() {
                post_outcome.set(Some(KeyDelivery::Stopped));
                return false;
            }
            let front = combine_front_state(fronted_cached(), front_live());
            if stopped() {
                post_outcome.set(Some(KeyDelivery::Stopped));
                return false;
            }
            if front == FrontState::Unknown {
                post_outcome.set(Some(KeyDelivery::Regate));
                return false;
            }
            let mut reach = LiveReach::Regate;
            let allowed = stream_key_allowed(gate, front == FrontState::Front, || {
                reach = check_live_reach(state);
                reach == LiveReach::Safe
            });
            if stopped() {
                post_outcome.set(Some(KeyDelivery::Stopped));
                return false;
            }
            if !allowed {
                post_outcome.set(Some(match reach {
                    LiveReach::Refused => KeyDelivery::Refused,
                    LiveReach::Regate | LiveReach::Safe => KeyDelivery::Regate,
                }));
                return false;
            }
            true
        };
        deliver_down(&wait_allowed, &mut post_allowed)
    };
    if delivered {
        after_down(state);
        return KeyDelivery::Sent;
    }
    if stopped() {
        return KeyDelivery::Stopped;
    }
    if let Some(outcome) = post_outcome.get() {
        return outcome;
    }
    if wait_rejected_front.get() {
        return KeyDelivery::Regate;
    }
    KeyDelivery::Busy
}

/// Orchestrate the post-pick wake, focus, and reachability phase of
/// `focus_something_waking_checked` so both panel-wake and sibling focus-wake
/// paths honor `gate` and return `KeyPrep::Regate` if the target or host
/// becomes frontmost or `Unknown` before or during preparation (#696).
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
    front_state: &dyn Fn() -> FrontState,
    check_front_remote: impl FnOnce(&mut S, PostGate) -> LiveReach,
    wake_panel: impl FnOnce(&mut S) -> WakeOutcome,
    focus_waking: impl FnOnce(&mut S) -> WakeOutcome,
    keys_reach: impl FnOnce(&mut S) -> bool,
) -> KeyPrep {
    if stopped() {
        return KeyPrep::Unavailable;
    }
    let blocks_prep = |front| gate_blocks(gate, front);
    let front = front_state();
    if blocks_prep(front) {
        return KeyPrep::Regate;
    }
    if wake {
        if is_remote && front == FrontState::Front {
            match check_front_remote(state, gate.unwrap_or(PostGate::FrontDiscrete)) {
                LiveReach::Safe => {}
                LiveReach::Refused => return KeyPrep::Unavailable,
                LiveReach::Regate => return KeyPrep::Regate,
            }
        } else if front.is_background() {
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
        if blocks_prep(front_state()) {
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
    if blocks_prep(front_state()) {
        return KeyPrep::Regate;
    }
    if wake {
        if !keys_reach(state) {
            return KeyPrep::Unavailable;
        }
        if blocks_prep(front_state()) {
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
            KeyWindow::AgentDisplay(Some(8441))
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
