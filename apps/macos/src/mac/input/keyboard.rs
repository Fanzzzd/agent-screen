use super::focus::{
    KeyPrep, LiveReach, Stops, WakeKind, WakeOutcome, beside, deliver_wake_click_with,
    display_id_of, gate_blocks, key_window_now_checked, prepare_wake_and_focus_with,
    run_background_wake_with, title_bar_point,
};
pub(super) use super::routing::keys_on_display;
use super::routing::{Hit, hits};
#[cfg(test)]
pub(super) use super::routing::{choose_for_keys, focused_hit};
use super::stamping::{character_events, deliver, deliver_guarded, key_event, post_now};
use super::worker::Worker;
use super::{
    Button, FrontState, Refused, SSFocusWithoutRaiseForHost, activations, app_or_host_front_cached,
    app_or_host_front_live, app_or_host_front_state, on_agent_display, on_agent_display_at,
};
use crate::mac::cg;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::app_turn::What;
use agent_screen_model::key_window::{
    AppWindow, Focus, KeyTarget, KeyWindow, PostGate, remote_stream_front_safe,
};
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventType};
use std::thread;
use std::time::{Duration, Instant};

/// Test builds in the e2e instance with `AGENTSCREEN_TEST_FOCUS_READ=fail`
/// take every key-window read before input for one that timed out, as on a
/// busy app (`shared_app::focus_record_needed`).
fn focus_read_fails_test() -> bool {
    cfg!(debug_assertions)
        && std::env::var("AGENTSCREEN_TEST_FOCUS_READ").as_deref() == Ok("fail")
        && std::env::var("AGENTSCREEN_INSTANCE").as_deref() == Ok("e2e")
}

impl Worker {
    /// Make `target` the window keys go to, without raising it.
    ///
    /// Focused before, it is focused again once the system's front app has
    /// changed since: the change, even a moment's while another app starts,
    /// takes key status from it, and Chrome then ignores clicks in its page.
    ///
    /// The app's key window may have moved to another of its windows
    /// since, as when the user clicked theirs or the agent's keys handed
    /// focus back: then focus the target again, and remember the window to
    /// hand focus back to once these keys are done.
    pub(super) fn focus(&mut self, target: WindowTarget) {
        self.focus_waking(target, true);
    }

    /// `focus`, with `wake` false where a click there would get in the way,
    /// as in a drag by the title bar.
    pub(super) fn focus_waking(&mut self, target: WindowTarget, wake: bool) {
        let _ = self.focus_waking_checked(target, target, wake, Stops::flag(&|| false));
    }

    pub(super) fn focus_waking_checked(
        &mut self,
        target: WindowTarget,
        host: WindowTarget,
        wake: bool,
        stops: Stops<'_>,
    ) -> WakeOutcome {
        let stopped = stops.full;
        if stopped() {
            return WakeOutcome::Stopped;
        }
        let initial_front = app_or_host_front_state(target, host);
        if initial_front == FrontState::Unknown {
            return WakeOutcome::Regate;
        }
        let was_front = initial_front == FrontState::Front;
        self.select_target(target, host);
        let read = crate::mac::ax::read_focused_window_id(target.pid);
        let answered = read.is_ok() && !focus_read_fails_test();
        let before = read.ok().flatten().filter(|_| answered);
        if stopped() {
            return WakeOutcome::Stopped;
        }
        let after_read = app_or_host_front_state(target, host);
        if after_read == FrontState::Unknown || (!was_front && after_read.blocks_background()) {
            return WakeOutcome::Regate;
        }
        if let Some(other) = before.filter(|&id| id != target.window_id) {
            let other = WindowTarget {
                pid: target.pid,
                window_id: other,
            };
            tracing::debug!(
                "input: keys in {target:?}'s app were in window {}",
                other.window_id
            );
            if !on_agent_display(other.window_id) {
                self.remember(other);
            }
            // A focus record doesn't make another window of an app in the
            // background key again; a click does.
            self.woken = None;
        } else if self.focused_at == Some(activations()) {
            return WakeOutcome::Done;
        }
        // Nor while the app names any window key, the target included:
        // AppKit in the app would take it for its app's activation (#273).
        // Nor where the read failed: the app may have a key window.
        let record = agent_screen_model::shared_app::focus_record_needed(before, answered);
        // A window of an app in the background becomes key on a click and
        // drops that click: a new window, or any once the front app has
        // changed. Spend one where nothing is pressed, unless it had one
        // since. Never in the user's front app, where it would take keys.
        if wake
            && self.woken != Some((target.window_id, activations()))
            && app_or_host_front_state(target, host).is_background()
        {
            let outcome = self.wake_with_point_checked(
                target,
                host,
                if record {
                    WakeKind::Record
                } else {
                    WakeKind::Click
                },
                stops,
                || {
                    let bounds = cg::window_bounds(target.window_id)
                        .filter(|_| on_agent_display(target.window_id));
                    let at = bounds.and_then(|bounds| {
                        title_bar_point(target, bounds).or_else(|| beside(target, bounds))
                    });
                    if let Some(at) = at {
                        tracing::debug!(
                            "input: waking {target:?} at {at:?}, key window {before:?}, focus record {record}"
                        );
                    } else {
                        tracing::debug!("input: no empty title bar to wake {target:?}");
                    }
                    at
                },
                |_| {},
            );
            if outcome == WakeOutcome::Done && !record && answered {
                self.focused_at = Some(activations());
            }
            return outcome;
        }
        if stopped() {
            return WakeOutcome::Stopped;
        }
        let before_record = app_or_host_front_state(target, host);
        if before_record == FrontState::Unknown {
            return WakeOutcome::Regate;
        }
        if record && before_record.is_background() {
            return self.send_focus_checked(target, host, stopped);
        }
        if !was_front && before_record.blocks_background() {
            return WakeOutcome::Regate;
        }
        if answered {
            self.focused_at = Some(activations());
        } else {
            // Not marked: the next input reads the key window again.
            tracing::debug!(
                "input: {target:?}'s app didn't name its key window in time; no focus record"
            );
        }
        WakeOutcome::Done
    }

    pub(super) fn send_focus_checked(
        &mut self,
        target: WindowTarget,
        host: WindowTarget,
        stopped: &dyn Fn() -> bool,
    ) -> WakeOutcome {
        if stopped() {
            return WakeOutcome::Stopped;
        }
        if app_or_host_front_state(target, host).blocks_background() {
            return WakeOutcome::Regate;
        }
        // Let AppKit in the target update its key-window routing before
        // events arrive (cua uses the same 50 ms settle).
        // SAFETY: plain integers in; the native side checks SkyLight's symbols
        // and both target and host processes before acting on them.
        let accepted =
            unsafe { SSFocusWithoutRaiseForHost(target.pid, host.pid, target.window_id) };
        if accepted {
            for _ in 0..5 {
                if stopped() {
                    return WakeOutcome::Stopped;
                }
                if app_or_host_front_state(target, host).blocks_background() {
                    return WakeOutcome::Regate;
                }
                thread::sleep(Duration::from_millis(10));
            }
            if stopped() {
                return WakeOutcome::Stopped;
            }
            if app_or_host_front_state(target, host).blocks_background() {
                return WakeOutcome::Regate;
            }
        } else if app_or_host_front_state(target, host).blocks_background() {
            return WakeOutcome::Regate;
        }
        self.focused_at = Some(activations());
        if stopped() {
            WakeOutcome::Stopped
        } else {
            WakeOutcome::Done
        }
    }

    fn select_target(&mut self, target: WindowTarget, host: WindowTarget) {
        self.lost = None;
        if matches!(&self.focused, Focus::Window(w) if w.target == target && w.host == host) {
            return;
        }
        let window = cg::on_screen_where(|pid, _, _| pid == host.pid)
            .into_iter()
            .find(|w| w.target == host);
        let (app, title) = window.map_or_else(
            || {
                (
                    crate::mac::app::name(host.pid).unwrap_or_else(|| "The app".into()),
                    String::new(),
                )
            },
            |w| (w.owner_name, w.title),
        );
        self.focused = Focus::Window(KeyTarget {
            target,
            host,
            app,
            title,
        });
        self.focused_at = None;
    }

    /// The user's window of an app to hand key focus back to: the latest,
    /// one per app.
    pub(super) fn remember(&mut self, window: WindowTarget) {
        self.restore.retain(|(w, _)| w.pid != window.pid);
        self.restore.push((window, 0));
    }

    /// Hand key focus back to the user's window the agent's keys took it
    /// from. The agent's window is focused again on its next keys.
    pub(super) fn restore_focus(&mut self, stopped: &std::sync::atomic::AtomicBool) {
        use agent_screen_model::shared_app::{
            HAND_BACK_RETRY_MS, HandBack, after_hand_back, hand_back,
        };
        use std::sync::atomic::Ordering;
        self.retry_at = None;
        if stopped.load(Ordering::Acquire) {
            return;
        }
        for (window, failures) in std::mem::take(&mut self.restore) {
            if stopped.load(Ordering::Acquire) {
                self.restore.push((window, failures));
                self.retry_at = None;
                continue;
            }
            // Not in the middle of another display's input to the app:
            // after its turn, or on the next hand-back.
            if !crate::mac::app_turn::take_while(window.pid, What::Keys, || {
                !stopped.load(Ordering::Acquire)
            }) {
                self.restore.push((window, failures));
                if !stopped.load(Ordering::Acquire) {
                    self.retry_at =
                        Some(Instant::now() + Duration::from_millis(HAND_BACK_RETRY_MS));
                }
                continue;
            }
            if stopped.load(Ordering::Acquire) {
                self.restore.push((window, failures));
                self.retry_at = None;
                continue;
            }
            let now = crate::mac::ax::focused_window_id(window.pid);
            // The window the agent's keys and clicks went to, in that app.
            let agent = self
                .focused
                .target()
                .filter(|f| f.pid == window.pid && f.window_id != window.window_id);
            let agent_main = agent
                .filter(|f| on_agent_display(f.window_id))
                .and_then(crate::mac::ax::is_main)
                .unwrap_or(false);
            tracing::debug!(
                "input: hand-back to {window:?}: focused {now:?}, agent's window {agent:?} main {agent_main}"
            );
            let step = hand_back(
                window.window_id,
                now,
                now.is_some_and(on_agent_display),
                agent_main,
            );
            // Still the user's, as when an action that will take it is
            // still running: keep it for that action's hand-back. Or the
            // app didn't answer in time, as under load: try again on the
            // next hand-back rather than lose the user's window. A window
            // the user picked since is left alone.
            //
            // Otherwise the agent's window is key: a focus record would
            // move nothing and only tell the app it became active (#273).
            // Make the user's window main through accessibility, as their
            // click would, so switching back to the app lands in it.
            let written = step == HandBack::Restore
                && !stopped.load(Ordering::Acquire)
                && {
                    let main =
                        crate::mac::ax::make_main_if(window, || !stopped.load(Ordering::Acquire));
                    tracing::debug!(
                        "input: focus back to {window:?} from {now:?}: made main through accessibility {main}, focused now {:?}",
                        crate::mac::ax::focused_window_id(window.pid)
                    );
                    main
                };
            if stopped.load(Ordering::Acquire) {
                if !written {
                    self.restore.push((window, failures));
                }
                self.retry_at = None;
                continue;
            }
            match after_hand_back(step, written, failures) {
                Some(failures) => {
                    if failures > 0 {
                        tracing::debug!(
                            "input: hand-back to {window:?} failed {failures} times; again in {HAND_BACK_RETRY_MS} ms"
                        );
                        self.retry_at =
                            Some(Instant::now() + Duration::from_millis(HAND_BACK_RETRY_MS));
                    }
                    self.restore.push((window, failures));
                }
                None if step != HandBack::Leave && !written => {
                    tracing::warn!("input: gave up handing focus back to {window:?}");
                }
                None => {}
            }
        }
    }

    /// A key the user types in the Viewer. The app may have moved its key
    /// window since the last key, or a shortcut opened a window: pick and
    /// focus as for an agent's keys, holding the app the same way.
    pub(super) fn viewer_key(&mut self, code: u16, down: bool, flags: CGEventFlags, within: Rect) {
        // A key-up goes where its key-down went.
        if !down {
            self.key(code, down, flags);
            return;
        }
        // Only a window on the Viewer's display: the one focused may have
        // closed or left, and the app would send the key to its own key
        // window, maybe the user's.
        let Some(()) = self.focus_something(within) else {
            tracing::debug!("input: key {code} dropped, no window on the display");
            return;
        };
        self.key(code, down, flags);
    }

    /// Text the user's input method finished in the Viewer: picked and
    /// focused as for the user's keys.
    pub(super) fn viewer_text(&mut self, text: &str, within: Rect) {
        let Some(()) = self.focus_something(within) else {
            tracing::debug!("input: composed text dropped, no window on the display");
            return;
        };
        let Some(target) = self.focused.target() else {
            return;
        };
        for (typed, character) in text.chars().enumerate() {
            if !self.character(target, character) {
                tracing::warn!("input: composed text stopped after {typed} characters");
                return;
            }
            thread::sleep(Duration::from_millis(4));
        }
    }

    /// One character to `target` as Unicode text, whatever the keyboard
    /// layout, with no modifiers. Newlines and tabs are the Return and Tab
    /// keys, so they submit and move between fields. False when it didn't
    /// go out.
    fn character(&mut self, target: WindowTarget, character: char) -> bool {
        let Some((down, up)) = character_events(self.source.as_deref(), character) else {
            return false;
        };
        if !deliver(&down, target.pid, true) {
            return false;
        }
        post_now(&up, target.pid, true);
        self.last_key = Some(Instant::now());
        true
    }

    /// A key of the user's to the focused window, already picked and focused.
    fn key(&mut self, code: u16, down: bool, flags: CGEventFlags) {
        let Some(target) = self.focused.target() else {
            tracing::debug!("input: key {code} dropped, no window focused");
            return;
        };
        let sent = key_event(self.source.as_deref(), code, down, flags, false)
            .is_some_and(|event| deliver(&event, target.pid, true));
        if sent {
            self.last_key = Some(Instant::now());
        } else {
            tracing::warn!("input: key {code} (down {down}) to {target:?} didn't go out");
        }
    }

    pub(super) fn flags_changed(&mut self, code: u16, flags: CGEventFlags) {
        let Some(target) = self.focused.target() else {
            return;
        };
        let Some(event) = CGEvent::new_keyboard_event(self.source.as_deref(), code, true) else {
            return;
        };
        CGEvent::set_type(Some(&event), CGEventType::FlagsChanged);
        CGEvent::set_flags(Some(&event), flags);
        deliver(&event, target.pid, true);
    }

    /// Keys go to the last clicked window. When nothing on this display has
    /// been clicked yet, pick its topmost window so typing still lands.
    ///
    /// A file panel takes keys only once clicked: no focus record makes
    /// it key. Click the strip along its top edge, above its controls,
    /// before its first keys.
    fn wake_panel_checked(&mut self, panel: Hit, stopped: &dyn Fn() -> bool) -> WakeOutcome {
        if stopped() {
            return WakeOutcome::Stopped;
        }
        let id = panel.target.window_id;
        if !panel.needs_wake(&self.pressed_panels) {
            return WakeOutcome::Done;
        }
        tracing::debug!("input: waking file panel {:?}", panel.target);
        let stops = Stops::flag(stopped);
        let outcome = self.wake_checked(panel.target, panel.host, panel.bounds, stops);
        if outcome == WakeOutcome::Done {
            self.pressed_panels.push(id);
        }
        outcome
    }

    /// Click the strip along a window's top edge, above its controls. A
    /// window that no focus record makes key, such as a file panel or the
    /// first window of an app just started in the background, becomes key
    /// on a click, and drops that click.
    pub(super) fn wake_checked(
        &mut self,
        target: WindowTarget,
        host: WindowTarget,
        bounds: Rect,
        stops: Stops<'_>,
    ) -> WakeOutcome {
        self.wake_strip_checked(target, host, bounds, WakeKind::Record, stops)
    }

    /// `wake_checked` as `kind`.
    pub(super) fn wake_strip_checked(
        &mut self,
        target: WindowTarget,
        host: WindowTarget,
        bounds: Rect,
        kind: WakeKind,
        stops: Stops<'_>,
    ) -> WakeOutcome {
        self.wake_with_point_checked(
            target,
            host,
            kind,
            stops,
            || {
                let middle = (bounds.x + bounds.width / 2.0, bounds.y + 6.0);
                Some(title_bar_point(target, bounds).unwrap_or(middle))
            },
            |worker| worker.select_target(target, host),
        )
    }

    fn wake_with_point_checked(
        &mut self,
        target: WindowTarget,
        host: WindowTarget,
        kind: WakeKind,
        stops: Stops<'_>,
        find_point: impl FnOnce() -> Option<(f64, f64)>,
        on_before_send: impl FnOnce(&mut Self),
    ) -> WakeOutcome {
        let stopped = stops.full;
        let front_state = || kind.bearing(app_or_host_front_state(target, host));
        run_background_wake_with(
            self,
            kind == WakeKind::Record,
            stopped,
            &front_state,
            find_point,
            on_before_send,
            |worker| worker.send_focus_checked(target, host, stopped),
            |worker| worker.focused_at = Some(activations()),
            |worker, at| {
                let group = worker.next_group();
                let none = CGEventFlags::empty();
                let left = Button::Left;
                // Build and route all three mouse events BEFORE checking
                // `stopped()`/`fronted()` so WindowServer routing queries
                // cannot race Takeover or host activation ahead of mouse-down
                // delivery, and once down is delivered it is always paired
                // with its up.
                let moved =
                    worker.mouse_event(CGEventType::MouseMoved, at, target, left, 0, group, none);
                let down = worker.mouse_event(left.down(), at, target, left, 1, group, none)?;
                let up = worker.mouse_event(left.up(), at, target, left, 1, group, none)?;
                Some((moved, down, up))
            },
            |worker, (moved, down, up)| {
                let fronted_cached =
                    || kind != WakeKind::Borrowed && app_or_host_front_cached(target, host);
                let fronted_live = || kind.bearing(app_or_host_front_live(target, host));
                deliver_wake_click_with(
                    worker,
                    stops,
                    &fronted_cached,
                    &fronted_live,
                    |_, wait_allowed, post_allowed| {
                        if let Some(ev) = moved {
                            let _ =
                                deliver_guarded(&ev, target.pid, false, wait_allowed, post_allowed);
                        }
                    },
                    |_, wait_allowed, post_allowed| {
                        deliver_guarded(&down, target.pid, false, wait_allowed, post_allowed)
                    },
                    |worker| worker.woken = Some((target.window_id, activations())),
                    |_| {
                        // Once mouse-down has been posted, always pair it with
                        // mouse-up so the button is never left stuck down:
                        // the press took the turn.
                        post_now(&up, target.pid, false);
                    },
                    || {
                        for _ in 0..5 {
                            if stopped() {
                                return;
                            }
                            thread::sleep(Duration::from_millis(10));
                        }
                    },
                )
            },
        )
    }

    fn focus_something(&mut self, within: Rect) -> Option<()> {
        (self.focus_something_waking_checked(within, true, None, &|| false) == KeyPrep::Ready)
            .then_some(())
    }

    pub(super) fn focus_something_waking_checked(
        &mut self,
        within: Rect,
        wake: bool,
        gate: Option<PostGate>,
        stopped: &dyn Fn() -> bool,
    ) -> KeyPrep {
        if stopped() {
            return KeyPrep::Unavailable;
        }
        self.refused = None;
        self.lost = None;
        // Keys from here to the end of the job are this display's turn at
        // the app: another session's keys or click can't make its own
        // window key in the middle. The pick is recorded only once the
        // turn is taken, so a repeat after `app_busy` still sees a window
        // opened since the last pick. A hosted panel's keys go to its
        // service: both turns, so neither is waited for with the other held.
        let take_turns = |hit: Hit| {
            let pids = [hit.host.pid, hit.target.pid];
            crate::mac::app_turn::take_all_while(&pids, What::Keys, || !stopped())
        };
        let peeked = self.peek_for_keys(within);
        if let Some(p) = peeked {
            if gate_blocks(gate, app_or_host_front_state(p.target, p.host)) {
                return KeyPrep::Regate;
            }
            if !take_turns(p) {
                return KeyPrep::Unavailable;
            }
        }
        if stopped() {
            return KeyPrep::Unavailable;
        }
        let Some(target) = self.pick_for_keys(within) else {
            return KeyPrep::Unavailable;
        };
        if gate_blocks(gate, app_or_host_front_state(target.target, target.host)) {
            return KeyPrep::Regate;
        }
        // Already held, unless this pick isn't the one just peeked.
        if !take_turns(target) {
            return KeyPrep::Unavailable;
        }
        tracing::debug!(
            "input: keys go to {:?} (app window {:?})",
            target.target,
            target.host
        );
        let front_state = || app_or_host_front_state(target.target, target.host);
        prepare_wake_and_focus_with(
            self,
            target.target.pid != target.host.pid,
            wake,
            gate,
            stopped,
            &front_state,
            |worker, live_gate| {
                worker.keys_still_reach_now(target.target, target.host, live_gate, stopped)
            },
            |worker| worker.wake_panel_checked(target, stopped),
            |worker| {
                worker.focus_waking_checked(target.target, target.host, wake, Stops::flag(stopped))
            },
            |worker| worker.keys_reach_checked(target.target, target.host, stopped),
        )
    }

    /// Single-attempt live check that keys to `target` (hosted by `host`) stay
    /// on this Agent Display and still satisfy `gate`, recording `self.refused`
    /// or `Busy::KeyWindow` if focus moved off-display or became unreadable (#696).
    pub(super) fn keys_still_reach_now(
        &mut self,
        target: WindowTarget,
        host: WindowTarget,
        gate: PostGate,
        stopped: &dyn Fn() -> bool,
    ) -> LiveReach {
        if stopped() {
            return LiveReach::Refused;
        }
        let (reach, windows) = key_window_now_checked(target, host, 1, stopped);
        if stopped() {
            return LiveReach::Refused;
        }
        if !self.accept_key_window(target, host, reach, &windows) {
            return LiveReach::Refused;
        }
        if target.pid != host.pid {
            let listed: Vec<_> = windows
                .iter()
                .map(|w| AppWindow {
                    id: w.target.window_id,
                    on_agent_display: on_agent_display_at(w.bounds),
                    on_other_display: false,
                })
                .collect();
            if !remote_stream_front_safe(gate, &listed, reach) {
                return LiveReach::Regate;
            }
        }
        LiveReach::Safe
    }

    fn accept_key_window(
        &mut self,
        target: WindowTarget,
        host: WindowTarget,
        reach: KeyWindow,
        windows: &[crate::mac::windows::Window],
    ) -> bool {
        if let KeyWindow::OtherSession(id) = reach {
            tracing::warn!(
                "input: keys for {target:?} (host {host:?}) refused: its app's focused window {id} is on another Agent Display"
            );
            if let Some(holder) = display_id_of(id) {
                crate::mac::app_turn::note(crate::mac::app_turn::Busy::KeyWindow {
                    pid: host.pid,
                    holder,
                });
            }
            return false;
        }
        let KeyWindow::Elsewhere(focused) = reach else {
            return true;
        };
        tracing::warn!(
            "input: keys for {target:?} (host {host:?}) refused: its app's focused window {focused:?} is off the Agent Displays"
        );
        let listed_title = focused
            .and_then(|id| windows.iter().find(|w| w.target.window_id == id))
            .map(|w| w.title.as_str());
        self.refused = Some(Refused {
            app: windows
                .first()
                .map(|w| w.app.clone())
                .or_else(|| crate::mac::windows::find(host.window_id).map(|w| w.app))
                .or_else(|| crate::mac::app::name(host.pid))
                .unwrap_or_else(|| "the app".into()),
            window: agent_screen_model::key_window::RefusedWindow::classify(focused, listed_title),
        });
        false
    }

    /// Whether keys posted to `target`'s app now stay on the Agent
    /// Displays. The app sends them to its focused window, which may be
    /// the user's in an app they use too: the focus record alone doesn't
    /// take key focus from another window of an app in the background, and
    /// the wake click may not have found a spot (#120). AppKit may take a
    /// moment to report the click's change. Notes why when they don't.
    pub(super) fn keys_reach_checked(
        &mut self,
        target: WindowTarget,
        host: WindowTarget,
        stopped: &dyn Fn() -> bool,
    ) -> bool {
        if stopped() {
            return false;
        }
        let (mut reach, mut windows) = key_window_now_checked(target, host, 5, stopped);
        if stopped() {
            return false;
        }
        // In the background the app makes a window its key window through
        // accessibility, as for its own main window, without coming to the
        // front; the window is on an Agent Display. Never in the user's
        // front app, where it would take their keys, and never after Takeover.
        if !reach.safe()
            && app_or_host_front_state(target, host).is_background()
            && !stopped()
            && crate::mac::ax::make_main_if(target, || {
                !stopped() && app_or_host_front_state(target, host).is_background()
            })
        {
            tracing::debug!("input: made {target:?} main through accessibility");
            if stopped() {
                return false;
            }
            (reach, windows) = key_window_now_checked(target, host, 3, stopped);
            if stopped() {
                return false;
            }
        }
        self.accept_key_window(target, host, reach, &windows)
    }

    fn pick_for_keys(&mut self, within: Rect) -> Option<Hit> {
        let list = hits();
        // A panel shown again reuses its window, and needs waking again.
        self.pressed_panels
            .retain(|&id| list.iter().any(|h| h.target.window_id == id));
        let picked = self.choose(&list, within)?;
        self.known = list
            .iter()
            .filter(|h| h.layer == 0 && within.contains(h.bounds.mid()))
            .map(|h| h.host.window_id)
            .collect();
        Some(picked)
    }

    pub(super) fn peek_for_keys(&mut self, within: Rect) -> Option<Hit> {
        self.choose(&hits(), within)
    }

    pub(super) fn choose(&mut self, list: &[Hit], within: Rect) -> Option<Hit> {
        match keys_on_display(list, within, &self.focused, &self.known) {
            Ok(picked) => picked,
            Err(lost) => {
                self.focused = Focus::Lost(lost.clone());
                self.lost = Some(lost);
                None
            }
        }
    }
}
