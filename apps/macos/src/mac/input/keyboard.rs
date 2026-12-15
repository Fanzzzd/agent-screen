use super::focus::{beside, display_id_of, key_window_now_checked, title_bar_point};
use super::routing::{Hit, hits};
use super::stamping::deliver;
use super::worker::Worker;
use super::{Button, Refused, SSFocusWithoutRaise, activations, is_front, on_agent_display};
use crate::mac::click_diagnostics::Event as ClickEvent;
use crate::mac::{cg, click_diagnostics as diagnostics};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::app_turn::What;
use agent_screen_model::key_window::KeyWindow;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags, CGEventType};
use std::thread;
use std::time::{Duration, Instant};

/// An ANSI keyboard type. A key event carries the Mac's keyboard type, and
/// apps translate the key code through the layout for that type: on a JIS
/// type the ANSI `]` key types `[` and `[` types `@`.
const ANSI_KEYBOARD: i64 = 40;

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
        self.focus_waking_checked(target, wake, &|| false);
    }

    pub(super) fn focus_waking_checked(
        &mut self,
        target: WindowTarget,
        wake: bool,
        stopped: &dyn Fn() -> bool,
    ) {
        if stopped() {
            return;
        }
        let read = crate::mac::ax::read_focused_window_id(target.pid);
        let answered = read.is_ok() && !focus_read_fails_test();
        let before = read.ok().flatten().filter(|_| answered);
        if stopped() {
            return;
        }
        diagnostics::emit(|| ClickEvent::Focus {
            target,
            ax_focused_window: before,
        });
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
        } else if self.focused == Some(target) && self.focused_at == activations() {
            return;
        }
        // Nor while the app names any window key, the target included:
        // AppKit in the app would take it for its app's activation (#273).
        // Nor where the read failed: the app may have a key window.
        let record = agent_screen_model::shared_app::focus_record_needed(before, answered);
        // A window of an app in the background becomes key on a click and
        // drops that click: a new window, or any once the front app has
        // changed. Spend one where nothing is pressed, unless it had one
        // since. Never in the user's front app, where it would take keys.
        if wake && self.woken != Some((target.window_id, activations())) && !is_front(target.pid) {
            let bounds =
                cg::window_bounds(target.window_id).filter(|_| on_agent_display(target.window_id));
            let at = bounds.and_then(|bounds| {
                title_bar_point(target, bounds).or_else(|| beside(target, bounds))
            });
            if stopped() {
                return;
            }
            if let Some(at) = at {
                tracing::debug!(
                    "input: waking {target:?} at {at:?}, key window {before:?}, focus record {record}"
                );
                self.wake_at_checked(target, at, record, stopped);
                return;
            }
            tracing::debug!("input: no empty title bar to wake {target:?}");
        }
        if stopped() {
            return;
        }
        if record {
            self.send_focus_checked(target, stopped);
        } else if answered {
            self.mark_focused(target);
        } else {
            // Not marked: the next input reads the key window again.
            tracing::debug!(
                "input: {target:?}'s app didn't name its key window in time; no focus record"
            );
        }
    }

    pub(super) fn send_focus_checked(
        &mut self,
        target: WindowTarget,
        stopped: &dyn Fn() -> bool,
    ) -> bool {
        if stopped() {
            return false;
        }
        // Let AppKit in the target update its key-window routing before
        // events arrive (cua uses the same 50 ms settle).
        // SAFETY: plain integers in; the native side checks SkyLight's symbols and the process before acting on them.
        let accepted = unsafe { SSFocusWithoutRaise(target.pid, target.window_id) };
        diagnostics::emit(|| ClickEvent::FocusRecord { target, accepted });
        if accepted {
            for _ in 0..5 {
                if stopped() {
                    return false;
                }
                thread::sleep(Duration::from_millis(10));
            }
            if stopped() {
                return false;
            }
        }
        self.mark_focused(target);
        !stopped()
    }

    /// `target` is the window keys go to from now on.
    fn mark_focused(&mut self, target: WindowTarget) {
        self.focused = Some(target);
        self.focused_at = activations();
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
            self.key(code, down, flags, false);
            return;
        }
        // Only a window on the Viewer's display: the one focused may have
        // closed or left, and the app would send the key to its own key
        // window, maybe the user's.
        let Some(()) = self.focus_something(within) else {
            tracing::debug!("input: key {code} dropped, no window on the display");
            return;
        };
        self.key(code, down, flags, false);
    }

    /// Text the user's input method finished in the Viewer: picked and
    /// focused as for the user's keys.
    pub(super) fn viewer_text(&mut self, text: &str, within: Rect) {
        let Some(()) = self.focus_something(within) else {
            tracing::debug!("input: composed text dropped, no window on the display");
            return;
        };
        let Some(target) = self.focused else {
            return;
        };
        for character in text.chars() {
            self.character(target, character);
            thread::sleep(Duration::from_millis(4));
        }
    }

    /// One character to `target` as Unicode text, whatever the keyboard
    /// layout, with no modifiers. Newlines and tabs are the Return and Tab
    /// keys, so they submit and move between fields.
    pub(super) fn character(&mut self, target: WindowTarget, character: char) {
        let code = match character {
            '\n' | '\r' => Some(36),
            '\t' => Some(48),
            _ => None,
        };
        let mut units = [0u16; 2];
        let units = character.encode_utf16(&mut units);
        for down in [true, false] {
            let Some(event) =
                CGEvent::new_keyboard_event(self.source.as_deref(), code.unwrap_or(0), down)
            else {
                continue;
            };
            CGEvent::set_flags(Some(&event), CGEventFlags::empty());
            if code.is_none() {
                // SAFETY: `units` is a live buffer of exactly `units.len()` UTF-16 code units, which CoreGraphics copies into the event before returning.
                unsafe {
                    CGEvent::keyboard_set_unicode_string(
                        Some(&event),
                        units.len() as _,
                        units.as_ptr(),
                    );
                };
            }
            deliver(&event, target.pid, true);
        }
        self.last_key = Some(Instant::now());
    }

    /// A key to the focused window, already picked and focused. `ansi` for
    /// an agent's chord, whose codes are ANSI key positions.
    pub(super) fn key(&mut self, code: u16, down: bool, flags: CGEventFlags, ansi: bool) {
        let Some(target) = self.focused else {
            tracing::debug!("input: key {code} dropped, no window focused");
            return;
        };
        self.key_to(target, code, down, flags, ansi);
    }

    pub(super) fn key_to(
        &mut self,
        target: WindowTarget,
        code: u16,
        down: bool,
        flags: CGEventFlags,
        ansi: bool,
    ) {
        let Some(event) = CGEvent::new_keyboard_event(self.source.as_deref(), code, down) else {
            return;
        };
        CGEvent::set_flags(Some(&event), flags);
        if ansi {
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::KeyboardEventKeyboardType,
                ANSI_KEYBOARD,
            );
        }
        deliver(&event, target.pid, true);
        self.last_key = Some(Instant::now());
    }

    pub(super) fn flags_changed(&mut self, code: u16, flags: CGEventFlags) {
        let Some(target) = self.focused else { return };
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
    fn wake_panel_checked(&mut self, panel: Hit, stopped: &dyn Fn() -> bool) {
        if stopped() {
            return;
        }
        let id = panel.target.window_id;
        if !panel.needs_wake(&self.pressed_panels) {
            return;
        }
        tracing::debug!("input: waking file panel {:?}", panel.target);
        if self.wake_checked(panel.target, panel.bounds, stopped) {
            self.pressed_panels.push(id);
        }
    }

    /// Click the strip along a window's top edge, above its controls. A
    /// window that no focus record makes key, such as a file panel or the
    /// first window of an app just started in the background, becomes key
    /// on a click, and drops that click.
    pub(super) fn wake_checked(
        &mut self,
        target: WindowTarget,
        bounds: Rect,
        stopped: &dyn Fn() -> bool,
    ) -> bool {
        if stopped() {
            return false;
        }
        let middle = (bounds.x + bounds.width / 2.0, bounds.y + 6.0);
        let at = title_bar_point(target, bounds).unwrap_or(middle);
        if stopped() {
            return false;
        }
        self.wake_at_checked(target, at, true, stopped)
    }

    /// The click, after a focus record when `record`.
    fn wake_at_checked(
        &mut self,
        target: WindowTarget,
        at: (f64, f64),
        record: bool,
        stopped: &dyn Fn() -> bool,
    ) -> bool {
        if stopped() {
            return false;
        }
        if record {
            if !self.send_focus_checked(target, stopped) {
                return false;
            }
        } else {
            self.mark_focused(target);
        }
        if stopped() {
            return false;
        }
        let group = self.next_group();
        let none = CGEventFlags::empty();
        let left = Button::Left;
        // Build and route all three mouse events BEFORE checking `stopped()`
        // so WindowServer routing queries cannot race Takeover ahead of
        // mouse-down delivery, and once down is delivered it is always paired
        // with its up.
        let moved = self.mouse_event(CGEventType::MouseMoved, at, target, left, 0, group, none);
        let down = self.mouse_event(left.down(), at, target, left, 1, group, none);
        let up = self.mouse_event(left.up(), at, target, left, 1, group, none);
        let (Some(down), Some(up)) = (down, up) else {
            return false;
        };
        if stopped() {
            return false;
        }
        self.woken = Some((target.window_id, activations()));
        if let Some(ev) = moved {
            deliver(&ev, target.pid, false);
        }
        if stopped() {
            return false;
        }
        deliver(&down, target.pid, false);
        deliver(&up, target.pid, false);
        for _ in 0..5 {
            if stopped() {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        true
    }

    fn focus_something(&mut self, within: Rect) -> Option<()> {
        self.focus_something_waking(within, true)
    }

    fn focus_something_waking(&mut self, within: Rect, wake: bool) -> Option<()> {
        self.focus_something_waking_checked(within, wake, &|| false)
    }

    pub(super) fn focus_something_waking_checked(
        &mut self,
        within: Rect,
        wake: bool,
        stopped: &dyn Fn() -> bool,
    ) -> Option<()> {
        if stopped() {
            return None;
        }
        self.refused = None;
        // Keys from here to the end of the job are this display's turn at
        // the app: another session's keys or click can't make its own
        // window key in the middle. The pick is recorded only once the
        // turn is taken, so a repeat after `app_busy` still sees a window
        // opened since the last pick.
        let peeked = self.peek_for_keys(within);
        if let Some(p) = peeked
            && !crate::mac::app_turn::take_while(p.host.pid, What::Keys, || !stopped())
        {
            return None;
        }
        if stopped() {
            return None;
        }
        let Some(target) = self.pick_for_keys(within) else {
            // The window left the display, as when the user took it back:
            // keys must not follow it to the user's screen.
            self.focused = None;
            return None;
        };
        if peeked.map(|p| p.host.pid) != Some(target.host.pid)
            && !crate::mac::app_turn::take_while(target.host.pid, What::Keys, || !stopped())
        {
            return None;
        }
        if stopped() {
            return None;
        }
        tracing::debug!(
            "input: keys go to {:?} (app window {:?})",
            target.target,
            target.host
        );
        self.wake_panel_checked(target, stopped);
        if stopped() {
            return None;
        }
        self.focus_waking_checked(target.target, wake, stopped);
        if stopped() {
            return None;
        }
        // Without the wake, as for `keys_target`, nothing goes out yet.
        if wake && !self.keys_reach_checked(target.target, stopped) {
            return None;
        }
        Some(())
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
        stopped: &dyn Fn() -> bool,
    ) -> bool {
        if stopped() {
            return false;
        }
        let (mut reach, mut windows) = key_window_now_checked(target, 5, stopped);
        if stopped() {
            return false;
        }
        // In the background the app makes a window its key window through
        // accessibility, as for its own main window, without coming to the
        // front; the window is on an Agent Display. Never in the user's
        // front app, where it would take their keys, and never after Takeover.
        if !reach.safe()
            && !is_front(target.pid)
            && !stopped()
            && crate::mac::ax::make_main_if(target, || !stopped())
        {
            tracing::debug!("input: made {target:?} main through accessibility");
            if stopped() {
                return false;
            }
            (reach, windows) = key_window_now_checked(target, 3, stopped);
            if stopped() {
                return false;
            }
        }
        // Still another session's window, as behind its dialog: the keys
        // would reach it (ADR 0030, App Turn).
        if let KeyWindow::OtherSession(id) = reach {
            tracing::warn!(
                "input: keys for {target:?} refused: its app's focused window {id} is on another Agent Display"
            );
            if let Some(holder) = display_id_of(id) {
                crate::mac::app_turn::note(crate::mac::app_turn::Busy::KeyWindow {
                    pid: target.pid,
                    holder,
                });
            }
            return false;
        }
        let KeyWindow::Elsewhere(focused) = reach else {
            return true;
        };
        tracing::warn!(
            "input: keys for {target:?} refused: its app's focused window {focused:?} is off the Agent Displays"
        );
        let window = focused.and_then(|id| windows.iter().find(|w| w.target.window_id == id));
        self.refused = Some(Refused {
            app: windows
                .first()
                .map(|w| w.app.clone())
                .or_else(|| crate::mac::windows::find(target.window_id).map(|w| w.app))
                .unwrap_or_else(|| "the app".into()),
            window: window.map(|w| w.title.clone()),
        });
        false
    }

    /// The window on the display keys go to: the one last focused, or a
    /// window its app opened on the display since, as a shortcut such as
    /// cmd+n does, or else the topmost. Records the display's windows, so
    /// the next call sees no window opened since this one.
    fn pick_for_keys(&mut self, within: Rect) -> Option<Hit> {
        let list = hits();
        // A panel shown again reuses its window, and needs waking again.
        self.pressed_panels
            .retain(|&id| list.iter().any(|h| h.target.window_id == id));
        let picked = choose_for_keys(&list, within, self.focused, &self.known);
        self.known = list
            .iter()
            .filter(|h| h.layer == 0 && within.contains(h.bounds.mid()))
            .map(|h| h.host.window_id)
            .collect();
        picked
    }

    /// What `pick_for_keys` would pick, recording nothing: a later pick
    /// still sees a window opened since the last one.
    pub(super) fn peek_for_keys(&self, within: Rect) -> Option<Hit> {
        choose_for_keys(&hits(), within, self.focused, &self.known)
    }
}

/// The hit of the window keys last went to, as it takes keys: a popover
/// whose arrow was clicked is the app's window, not the view that draws
/// its content (#306). A file panel takes them by its app's window.
/// The window on `within` keys go to: the app's window opened since
/// `known` was recorded, as cmd+n opens one, else the focused window, else
/// the topmost.
pub(super) fn choose_for_keys(
    list: &[Hit],
    within: Rect,
    focused: Option<WindowTarget>,
    known: &[u32],
) -> Option<Hit> {
    let on: Vec<_> = list
        .iter()
        .filter(|h| within.contains(h.bounds.mid()))
        .collect();
    let cached = focused_hit(list, focused).filter(|h| within.intersects(&h.bounds));
    // Documents only: a suggestions popup or panel is no new window.
    let opened = cached.and_then(|c| {
        on.iter()
            .find(|h| {
                h.layer == 0 && h.host.pid == c.host.pid && !known.contains(&h.host.window_id)
            })
            .map(|h| **h)
    });
    opened.or(cached).or_else(|| {
        on.iter()
            .find(|h| h.layer == 0)
            .or_else(|| on.first())
            .map(|h| **h)
    })
}

pub(super) fn focused_hit(hits: &[Hit], focused: Option<WindowTarget>) -> Option<Hit> {
    let focused = focused?;
    let hit = hits
        .iter()
        .find(|h| h.host == focused || h.target == focused)?;
    Some(match hit.content {
        Some(_) if hit.target != focused => Hit {
            target: hit.host,
            content: None,
            ..*hit
        },
        _ => *hit,
    })
}
