//! Type-ahead into a closed pop-up button (#219).

use super::focus::{
    KeyDelivery, LiveReach, Stops, WakeOutcome, deliver_guarded_key_with, gate_blocks,
    stream_keys_with,
};
use super::forwarder::{AgentStop, Forwarder};
use super::hand_back::TakenBy;
use super::stamping::{deliver_guarded, key_sent_within, letter_key_events, post_now};
use super::worker::Worker;
use super::{
    Admit, FrontState, PopupTyped, app_or_host_front_cached, app_or_host_front_live,
    app_or_host_front_state,
};
use crate::mac::ax::Sendable;
use crate::mac::{app_turn, ax, cg};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::app_turn::What;
use agent_screen_model::key_window::PostGate;
use agent_screen_model::type_ahead::{KEY_GAP, Pacer};
use std::cell::Cell;
use std::thread;
use std::time::{Duration, Instant};

/// How long `settle_key` waits for the pop-up to show a new item.
const KEY_SETTLE: Duration = Duration::from_millis(90);

/// The pause between keys for an `AppKit` pop-up, which shows nothing new
/// until the typing stops.
const NATIVE_KEY_GAP: Duration = Duration::from_millis(8);

/// How long an `AppKit` pop-up may take to choose the item once the typing
/// stops. It drops the search if its app stops being active before that.
const NATIVE_COMMIT: Duration = Duration::from_millis(1800);

/// After a key, give the app a moment to take it and to run what a new
/// choice triggers, such as a change handler that focuses another field,
/// so the focus check before the next key sees it: until the pop-up shows
/// another item, at most `KEY_SETTLE`, then a little longer, never past
/// `until`, which leaves time for that check before the next key is due
/// (`type_ahead::Pacer`). `before` is what the pop-up showed just before
/// the key.
fn settle_key(element: &Sendable, before: Option<&str>, until: Instant) {
    let shows_by = until.min(Instant::now() + KEY_SETTLE);
    loop {
        let left = shows_by.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        thread::sleep(Duration::from_millis(15).min(left));
        if ax::string_attribute(element.get(), "AXValue").as_deref() != before {
            let left = until.saturating_duration_since(Instant::now());
            thread::sleep(Duration::from_millis(80).min(left));
            return;
        }
    }
}

/// How long a type-ahead search may go on after its last key.
const SEARCH: Duration = Duration::from_millis(1200);

/// Wait out the search that a key sent at `last_key` may have started, or
/// until the user takes over. False on a Takeover.
pub(super) fn wait_typeahead(last_key: Option<Instant>, stopped: &AgentStop) -> bool {
    let until = last_key.map_or_else(Instant::now, |at| at + SEARCH);
    while Instant::now() < until {
        if stopped.is_set() {
            return false;
        }
        thread::sleep(
            Duration::from_millis(10).min(until.saturating_duration_since(Instant::now())),
        );
    }
    !stopped.is_set()
}

/// What the app being in front, as it was before any preparation, allows
/// for the whole title. None when WindowServer can't say.
pub(super) fn popup_gate(front: FrontState) -> Option<PostGate> {
    match front {
        FrontState::Background => Some(PostGate::Background),
        FrontState::Front => Some(PostGate::FrontStream),
        FrontState::Unknown => None,
    }
}

/// Give the button its app's keys: `focus`, `keys_reach`, `make_key`, then
/// `write_focus`, which sets `AXFocused` only if the check it is handed says
/// yes just before the write. An app that comes to the front on the way, or
/// one WindowServer can't place, ends it with nothing typed: `gate` is what
/// was allowed before, and never grows.
#[expect(
    clippy::too_many_arguments,
    reason = "injectable step callbacks for deterministic pop-up gate testing"
)]
pub(super) fn prepare_popup_with<S>(
    state: &mut S,
    gate: PostGate,
    stopped: &dyn Fn() -> bool,
    front_state: &dyn Fn() -> FrontState,
    focus: impl FnOnce(&mut S) -> WakeOutcome,
    keys_reach: impl FnOnce(&mut S) -> bool,
    make_key: impl FnOnce(&mut S) -> WakeOutcome,
    write_focus: impl FnOnce(&mut S, &dyn Fn() -> bool) -> Result<(), PopupTyped>,
) -> Result<(), PopupTyped> {
    let check = || {
        if stopped() {
            return Err(PopupTyped::Stopped(0));
        }
        if gate_blocks(Some(gate), front_state()) {
            return Err(PopupTyped::Regate(0));
        }
        if stopped() {
            return Err(PopupTyped::Stopped(0));
        }
        Ok(())
    };
    let step = |outcome| match outcome {
        WakeOutcome::Done => check(),
        WakeOutcome::Regate => Err(PopupTyped::Regate(0)),
        WakeOutcome::Stopped => Err(PopupTyped::Stopped(0)),
    };
    check()?;
    step(focus(state))?;
    let reach = keys_reach(state);
    check()?;
    if !reach {
        return Err(PopupTyped::Refused);
    }
    step(make_key(state))?;
    let held_back = Cell::new(None);
    let wrote = write_focus(state, &|| match check() {
        Ok(()) => true,
        Err(why) => {
            held_back.set(Some(why));
            false
        }
    });
    if stopped() {
        return Err(PopupTyped::Stopped(0));
    }
    held_back.take().map_or(wrote, Err)
}

/// A closed pop-up button and where its keys go.
struct Button {
    /// The window that hosts it.
    target: WindowTarget,
    element: Sendable,
    element_pid: i32,
    /// The process its keys are posted to. An `ExtensionKit` `.appex` button
    /// may report its own service's pid while hosted inside `target.pid`
    /// (#205); the service then has window 0 here, since `target`'s window
    /// is the host's.
    keys: WindowTarget,
    /// Drawn by its app, not by a web page.
    native: bool,
    within: Rect,
}

impl Button {
    fn new(target: WindowTarget, element: Sendable, within: Rect) -> Self {
        let element_pid = ax::pid_of(element.get()).unwrap_or(target.pid);
        let remote = element_pid != target.pid && cg::is_remote_view_service(element_pid);
        Self {
            target,
            native: ax::in_web_area(element.get()) == Some(false),
            element,
            element_pid,
            keys: key_target(target, remote.then_some(element_pid)),
            within,
        }
    }

    fn placed(&self) -> bool {
        cg::window_bounds(self.target.window_id).is_some_and(|b| self.within.contains(b.mid()))
    }

    fn focused(&self) -> bool {
        ax::is_focused_element(self.target.pid, self.element.get())
            || (self.element_pid != self.target.pid
                && ax::is_focused_element(self.element_pid, self.element.get()))
    }

    fn front(&self) -> FrontState {
        app_or_host_front_state(self.keys, self.target)
    }

    /// Wait until the pop-up shows another item than `before`.
    fn await_choice(&self, before: Option<&str>, stopped: &dyn Fn() -> bool) {
        let until = Instant::now() + NATIVE_COMMIT;
        while Instant::now() < until
            && !stopped()
            && ax::string_attribute(self.element.get(), "AXValue").as_deref() == before
        {
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Whether a key now reaches the button: its window is on the display
    /// and its app's key window, and it is the focused element.
    fn takes_keys(&self) -> bool {
        self.placed()
            && (ax::is_window_or_sheet_focused(self.target)
                || (self.keys.pid != self.target.pid
                    && ax::focused_window_id(self.target.pid).is_none()))
            && self.focused()
    }

    /// Make the button its app's focused element, keys going to it. When it
    /// was asked to take focus.
    fn ready(
        &self,
        w: &mut Worker,
        gate: PostGate,
        stopped: &AgentStop,
        admit: &Admit,
    ) -> Result<Instant, PopupTyped> {
        let target = self.target;
        let is_stopped = || stopped.is_set();
        if !self.placed() {
            return Err(PopupTyped::Gone);
        }
        // The service's turn too, and before the gap between keys counts.
        let pids = [target.pid, self.element_pid];
        let turn = app_turn::take_all_while(&pids, What::Keys, || !is_stopped());
        if is_stopped() {
            return Err(PopupTyped::Stopped(0));
        }
        if !turn {
            return Err(PopupTyped::Busy);
        }
        // Keys typed while an earlier search goes on add to it.
        if !wait_typeahead(key_sent_within(self.keys.pid, SEARCH), stopped) {
            return Err(PopupTyped::Stopped(0));
        }
        if !self.placed() {
            return Err(PopupTyped::Gone);
        }
        // Before the focus write, and after every wait above.
        if !admit() {
            return Err(PopupTyped::Stopped(0));
        }
        w.refused = None;
        prepare_popup_with(
            w,
            gate,
            &is_stopped,
            &|| self.front(),
            |w| {
                w.focus_waking_checked(
                    target,
                    target,
                    false,
                    TakenBy::Agent,
                    Stops::flag(&is_stopped),
                )
            },
            |w| w.keys_reach_checked(target, target, &is_stopped),
            |w| {
                if ax::is_window_or_sheet_focused(target) || !self.front().is_background() {
                    return WakeOutcome::Done;
                }
                let _ = ax::make_main_if(target, || !is_stopped() && self.front().is_background());
                w.send_focus_checked(target, target, &is_stopped)
            },
            |w, allowed| self.write_focus(w, gate, &is_stopped, allowed),
        )?;
        // The keys go to the app's focused element, which must be the
        // button: read it back. Chromium moves focus a moment after it
        // answers: look for up to 300 ms, and send nothing if it never
        // arrives.
        let asked = Instant::now();
        while !self.focused() {
            if is_stopped() {
                return Err(PopupTyped::Stopped(0));
            }
            if asked.elapsed() >= Duration::from_millis(300) {
                return Err(PopupTyped::Unfocused);
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(asked)
    }

    fn write_focus(
        &self,
        w: &mut Worker,
        gate: PostGate,
        stopped: &dyn Fn() -> bool,
        allowed: &dyn Fn() -> bool,
    ) -> Result<(), PopupTyped> {
        let mut refused = false;
        let answer = ax::set_attribute_result_if(
            self.element.get(),
            "AXFocused",
            objc2_core_foundation::CFBoolean::new(true),
            || {
                // In a front app the write would take the user's key focus
                // if they went to a window of theirs since.
                refused = gate != PostGate::Background
                    && w.keys_still_reach_now(self.target, self.target, gate, stopped)
                        != LiveReach::Safe;
                !refused && allowed()
            },
        );
        match answer {
            Some(ax::Action::Done) => Ok(()),
            Some(_) => Err(PopupTyped::Unfocused),
            None if refused => Err(PopupTyped::Refused),
            None => Err(PopupTyped::Busy),
        }
    }

    /// Type `keys`, the first one following the button's focus at `asked`.
    fn type_keys(
        &self,
        w: &mut Worker,
        keys: &str,
        gate: PostGate,
        asked: Instant,
        stopped: &dyn Fn() -> bool,
    ) -> PopupTyped {
        // The pacing reads one clock, from the button's focus check on.
        let mut pacer = Pacer::new();
        let clock = |at: Instant| at.saturating_duration_since(asked);
        let mut shown = None;
        let held_back = Cell::new(None);
        let (typed, end) = stream_keys_with(
            w,
            keys,
            stopped,
            |w, character| letter_key_events(w.source.as_deref(), character),
            |w, typed, (down, up)| {
                if typed > 0 && self.native {
                    thread::sleep(NATIVE_KEY_GAP);
                } else if typed > 0 {
                    let until = asked + pacer.settle_until(clock(Instant::now()));
                    settle_key(&self.element, shown.as_deref(), until);
                }
                let checked_from = clock(Instant::now());
                shown = ax::string_attribute(self.element.get(), "AXValue");
                let mut sent_at = Duration::ZERO;
                let delivery = deliver_guarded_key_with(
                    w,
                    gate,
                    stopped,
                    &|| app_or_host_front_cached(self.keys, self.target),
                    &|| app_or_host_front_live(self.keys, self.target),
                    // `takes_keys` has just said so, for every gate.
                    |_| LiveReach::Safe,
                    |wait_allowed, post_allowed| {
                        deliver_guarded(&down, self.keys.pid, true, wait_allowed, || {
                            // The app sends every key to its key window and
                            // focused element: another one now would get the
                            // rest, as a window the user clicked, or a field
                            // the page's change handler or the pop-up's
                            // action focused. A Take Back moves the window
                            // off the display. Checked once per key, last
                            // but for the front app: a second check would
                            // push the key past `KEY_GAP`.
                            if !self.takes_keys() {
                                held_back.set(Some(PopupTyped::Interrupted(typed)));
                                return false;
                            }
                            let now = clock(Instant::now());
                            pacer.checked(checked_from, now);
                            if pacer.too_late(now) {
                                tracing::info!(
                                    "input: pop-up key {typed} of {} would go out {:?} after the last, past {KEY_GAP:?}; the slowest check took {:?}",
                                    keys.chars().count(),
                                    pacer.gap(now).unwrap_or_default(),
                                    pacer.slowest_check(),
                                );
                                held_back.set(Some(PopupTyped::Slow(typed)));
                                return false;
                            }
                            // The key's event time, which the app's search
                            // measures, is stamped as it goes out.
                            sent_at = now;
                            post_allowed()
                        })
                    },
                    |_| post_now(&up, self.keys.pid, true),
                );
                if delivery == KeyDelivery::Sent {
                    pacer.sent(sent_at);
                    thread::sleep(Duration::from_millis(4));
                }
                delivery
            },
        );
        popup_end(typed, end, held_back.take())
    }
}

/// The front-check identity of a button's keys: its remote service when it
/// has one, whose own window isn't known, or the window itself.
pub(super) fn key_target(target: WindowTarget, service: Option<i32>) -> WindowTarget {
    service.map_or(target, |pid| WindowTarget { pid, window_id: 0 })
}

/// How a title ended after `typed` keys. `held_back` is why the button's own
/// check refused the last one.
pub(super) fn popup_end(
    typed: usize,
    end: KeyDelivery,
    held_back: Option<PopupTyped>,
) -> PopupTyped {
    match end {
        KeyDelivery::Sent => PopupTyped::Typed,
        KeyDelivery::Stopped => PopupTyped::Stopped(typed),
        KeyDelivery::Regate => PopupTyped::Regate(typed),
        KeyDelivery::Unbuilt => PopupTyped::Unbuilt(typed),
        KeyDelivery::Refused | KeyDelivery::Busy => held_back.unwrap_or(if typed == 0 {
            PopupTyped::Busy
        } else {
            PopupTyped::Interrupted(typed)
        }),
    }
}

impl Forwarder {
    /// Type `keys` into a closed pop-up button, as type-ahead, with keys
    /// posted to the button's process only. No menu opens, so nothing takes
    /// the user's keyboard (ADR 0001): the keys never hold a space, and no
    /// click wakes the window. The first key goes out only once the button
    /// is its app's focused element. Each key goes out only while the
    /// button's window is on this display and is its app's key window, the
    /// app hasn't come to the front since the call began, no Takeover
    /// started, and the last key went out less than `type_ahead::KEY_GAP`
    /// before.
    ///
    /// A user who clicks their own window of the same app between the check
    /// and the key could still get that one key: the check is an AX call,
    /// the key a post, and nothing makes them one step.
    pub(crate) async fn choose_closed_popup(
        &self,
        target: WindowTarget,
        element: Sendable,
        keys: String,
        within: Rect,
        admit: Admit,
    ) -> PopupTyped {
        if keys.contains(char::is_whitespace) || keys.is_empty() {
            return PopupTyped::Spaced;
        }
        let stopped = self.stopped.clone();
        self.run(move |w| {
            let button = Button::new(target, element, within);
            // Before the waits for a turn and an earlier search, in which
            // the user may bring the app to the front.
            let Some(gate) = popup_gate(button.front()) else {
                return PopupTyped::Regate(0);
            };
            match button.ready(w, gate, &stopped, &admit) {
                Ok(_) if !admit() => PopupTyped::Stopped(0),
                Ok(asked) => {
                    let active = button.native && w.hold_active(target, &|| stopped.is_set());
                    let asked = asked.max(Instant::now());
                    let before = ax::string_attribute(button.element.get(), "AXValue");
                    let typed = button.type_keys(w, &keys, gate, asked, &|| stopped.is_set());
                    if active && typed == PopupTyped::Typed {
                        button.await_choice(before.as_deref(), &|| stopped.is_set());
                    }
                    typed
                }
                Err(why) => why,
            }
        })
        .await
        .unwrap_or(PopupTyped::Gone)
    }
}
