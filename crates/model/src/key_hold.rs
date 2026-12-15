//! The user's input held while a new window of the agent's has their app's
//! key focus (#110). `launch_app` asks a running app the user types in,
//! such as a browser, for a new window; the window takes the app's key
//! focus until Agent Screen hands it back to the user's window, about a
//! second later, and the user's keys typed meanwhile reached the agent's
//! window. So key and mouse button events bound for that app are held from
//! just before the window is asked for until focus is back, then sent on in
//! order. Events for any other app pass.
//!
//! Held input goes out only once the user's window is confirmed key, as
//! it may hold a password: where that window can't be made key again, it
//! goes out only if the app's key window is off the Agent Displays, and is
//! otherwise discarded. Losing what the user typed beats sending it to an
//! agent.

#[cfg(not(test))]
use crate::prelude::*;
/// The longest input is held, in ms, whatever happens to the hand-back.
pub const MAX_HOLD_MS: u64 = 3000;

/// Held events past which the hold ends, as no one types that much in
/// `MAX_HOLD_MS`. Events keep being held until it has ended, and none is
/// dropped for the count.
pub const MAX_EVENTS: usize = 512;

/// What happens to one event the hold sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// On its way, as without a hold.
    Pass,
    /// Taken into the hold.
    Hold,
    /// Taken into the hold, which is full: end it now.
    HoldAndEnd,
}

/// Why a hold ended, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Focus is back in the user's window.
    HandedBack,
    /// The user pressed a mouse button: the hold ends at once, and the
    /// press goes out after the keys before it.
    Pressed,
    /// `MAX_EVENTS` were held.
    Full,
    /// `MAX_HOLD_MS` went by first.
    TimedOut,
    /// The new window never came: the press failed or the catch gave up.
    NoWindow,
    /// The launch ended or failed before the hand-back.
    Abandoned,
}

/// What kind of input an event is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    KeyDown,
    KeyUp,
    /// A modifier key's change.
    Modifiers,
    /// A modifier key's change that leaves none down: the end of a tap of
    /// a modifier alone, or of a chord.
    ModifiersUp,
    MouseDown,
    MouseUp,
    MouseDragged,
    /// Anything else, which passes.
    Other,
}

impl Kind {
    fn mouse(self) -> bool {
        matches!(self, Self::MouseDown | Self::MouseUp | Self::MouseDragged)
    }
}

/// What the hold sees of one event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    /// The front app when the event came, the one it goes to.
    pub front: i32,
    pub kind: Kind,
    /// The key code or mouse button, to pair a release with its press.
    pub code: i64,
    /// One Agent Screen sent itself, from a hold or an Input Loan.
    pub ours: bool,
}

/// Where held input goes when a hold ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    /// Sent on to the app's key window.
    Send,
    /// Key downs dropped and counted; the rest sent on (`sent_on_discard`).
    Discard,
}

/// Where held input goes. `front_is_app`: the held app is still the front
/// app, which posted input reaches. `user_key`: its key window is the
/// user's, confirmed. Otherwise `key_window_on_agent_display` says where
/// its key window is, None when accessibility didn't say.
pub fn destination(
    front_is_app: bool,
    user_key: bool,
    key_window_on_agent_display: Option<bool>,
) -> Destination {
    match (front_is_app, user_key, key_window_on_agent_display) {
        (false, _, _) => Destination::Discard,
        (true, true, _) => Destination::Send,
        (true, false, Some(false)) => Destination::Send,
        (true, false, _) => Destination::Discard,
    }
}

/// Whether a held event of `kind` still goes out when the hold's input is
/// discarded. Only a key down types anything. A mouse event goes to the
/// window under the pointer, on the user's screen, never to an Agent
/// Display's; a key up or modifier change types nothing, and dropping one
/// whose press went out would leave the key held in the app.
pub fn sent_on_discard(kind: Kind) -> bool {
    kind != Kind::KeyDown
}

/// Input held for app `app`. `E` is the event, kept as it came.
#[derive(Debug)]
pub struct KeyHold<E> {
    app: i32,
    /// Another app whose input is held too: Agent Screen during a front
    /// hold, while it stands in front of `app`.
    also: Option<i32>,
    held: Vec<(Kind, E)>,
    /// Presses held, by kind and code, whose releases are held with them.
    pressed: Vec<(bool, i64)>,
    open: bool,
    ended: Option<End>,
}

impl<E> KeyHold<E> {
    pub fn new(app: i32) -> Self {
        Self {
            app,
            also: None,
            held: Vec::new(),
            pressed: Vec::new(),
            open: true,
            ended: None,
        }
    }

    /// Hold the input bound for `other` too.
    #[must_use]
    pub fn also(mut self, other: i32) -> Self {
        self.also = Some(other);
        self
    }

    pub fn app(&self) -> i32 {
        self.app
    }

    /// Whether it holds any key down.
    pub fn typed(&self) -> bool {
        self.held.iter().any(|(kind, _)| *kind == Kind::KeyDown)
    }

    pub fn holds_nothing(&self) -> bool {
        self.held.is_empty()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn ended(&self) -> Option<End> {
        self.ended
    }

    /// What to do with `event`. On `Hold` and `HoldAndEnd` it is kept; on
    /// `Pass` it comes back to go on its way.
    pub fn see(&mut self, seen: Seen, event: E) -> (Verdict, Option<E>) {
        // Input for another app goes there, as the user means it to.
        let bound = seen.front == self.app || Some(seen.front) == self.also;
        if !self.open || seen.ours || seen.kind == Kind::Other || !bound {
            return (Verdict::Pass, Some(event));
        }
        let press = (seen.kind.mouse(), seen.code);
        match seen.kind {
            Kind::KeyDown | Kind::MouseDown => {
                if !self.pressed.contains(&press) {
                    self.pressed.push(press);
                }
            }
            // A release or drag whose press went out before the hold goes
            // out too, so no key or button is left held.
            Kind::KeyUp | Kind::MouseUp | Kind::MouseDragged if !self.pressed.contains(&press) => {
                return (Verdict::Pass, Some(event));
            }
            Kind::KeyUp | Kind::MouseUp => self.pressed.retain(|p| *p != press),
            _ => {}
        }
        self.held.push((seen.kind, event));
        if self.held.len() >= MAX_EVENTS {
            (Verdict::HoldAndEnd, None)
        } else {
            (Verdict::Hold, None)
        }
    }

    /// Take over yielding hold `old` (`menu_guard`), which ends handed
    /// back: what it held comes first in this one, and the releases of its
    /// presses are held with them, so nothing it held goes out while the
    /// agent's menu it guarded may still take it.
    #[must_use]
    pub fn take_over(mut self, old: &mut Self) -> Self {
        let pressed = core::mem::take(&mut old.pressed);
        let mut held = old.release(End::HandedBack);
        held.append(&mut self.held);
        self.held = held;
        self.pressed.extend(pressed);
        self
    }

    /// End the hold, if it is still open, and take what it held, in the
    /// order it came, with each event's kind, for `destination` to decide.
    pub fn release(&mut self, why: End) -> Vec<(Kind, E)> {
        if self.open {
            self.open = false;
            self.ended = Some(why);
        }
        self.pressed.clear();
        core::mem::take(&mut self.held)
    }
}

/// What the armed hold makes of one event of the user's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmedEvent {
    /// One Agent Screen posted, tagged: it passes.
    Ours,
    /// The Stop chord's key down: seen before anything is held.
    StopChord,
    /// The pointer moved, with no button.
    Moved,
    /// A key, a modifier change or a mouse button.
    Input(Kind),
}

/// What happens to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmedVerdict {
    Pass,
    /// Swallow it and stop: the mode goes to Ask.
    Stop,
    /// A touch that passes: in Auto a pointer move revokes the grant.
    Touched,
    /// Held, to go out once the user's front is back.
    Hold,
    /// Held, and the hold is full: restore now.
    HoldAndEnd,
    /// The hold is full and ending: swallowed, not kept.
    Drop,
}

/// The armed hold of a grant, front hold or Keyboard Borrow the Autonomy
/// Mode opened (ADR 0025). It holds nothing and runs no clock until the
/// user's first key or press; from then `MAX_HOLD_MS` and `MAX_EVENTS`
/// bound it. In Auto that first event ends the operation; in YOLO the
/// operation runs `HELD_GRACE_MS` more.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Armed {
    first: Option<u64>,
    count: usize,
}

const _: () = assert!(
    crate::user_activity::HELD_GRACE_MS
        + crate::front_hold::GIVE_BACK_MS
        + crate::front_hold::KEYS_BACK_MS
        <= MAX_HOLD_MS
);

impl Armed {
    pub fn new() -> Self {
        Self::default()
    }

    /// When the first event was held; None while nothing is.
    pub fn first(&self) -> Option<u64> {
        self.first
    }

    pub fn held(&self) -> usize {
        self.count
    }

    /// The first held event came at `now`: the clocks start.
    pub fn first_held(&mut self, now: u64) {
        self.first.get_or_insert(now);
    }

    /// When the operation must stop: at the first held event in Auto, and
    /// `HELD_GRACE_MS` after it in YOLO. None before anything is held.
    pub fn deadline(&self, mode: crate::autonomy::Mode) -> Option<u64> {
        let first = self.first?;
        if self.count >= MAX_EVENTS {
            // Full: the operation stops now, whatever the mode.
            return Some(first);
        }
        Some(match mode {
            crate::autonomy::Mode::Yolo => first + crate::user_activity::HELD_GRACE_MS,
            _ => first,
        })
    }

    /// When the hold must have let go of everything, whatever happens.
    pub fn limit(&self) -> Option<u64> {
        Some(self.first? + MAX_HOLD_MS)
    }

    /// One event of the user's at `now`, in `mode`. The chord comes first.
    pub fn see(
        &mut self,
        event: ArmedEvent,
        mode: crate::autonomy::Mode,
        now: u64,
    ) -> ArmedVerdict {
        match event {
            ArmedEvent::Ours => ArmedVerdict::Pass,
            ArmedEvent::StopChord => ArmedVerdict::Stop,
            // In YOLO the mouse is detached from the cursor: a move bends
            // nothing.
            ArmedEvent::Moved if mode == crate::autonomy::Mode::Yolo => ArmedVerdict::Pass,
            ArmedEvent::Moved => ArmedVerdict::Touched,
            ArmedEvent::Input(Kind::Other) => ArmedVerdict::Pass,
            ArmedEvent::Input(kind) => {
                self.first_held(now);
                if self.count + 1 < MAX_EVENTS {
                    self.count += 1;
                    ArmedVerdict::Hold
                } else if self.count + 1 == MAX_EVENTS {
                    self.count += 1;
                    ArmedVerdict::HoldAndEnd
                } else if matches!(
                    kind,
                    Kind::Modifiers | Kind::ModifiersUp | Kind::KeyUp | Kind::MouseUp
                ) {
                    // Full and ending: a release, or a modifier change,
                    // is always kept, so no press goes out without the
                    // release that ends it. `MAX_HOLD_MS` bounds them.
                    self.count += 1;
                    ArmedVerdict::Hold
                } else {
                    // A new press or a drag isn't kept, nor counted.
                    ArmedVerdict::Drop
                }
            }
        }
    }
}

/// The mouse buttons the user holds, kept apart by who has seen the press:
/// a loan posts its synthetic release unless the user's press reached
/// macOS, and a press the armed hold swallowed never did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UserButtons {
    /// Presses macOS has: seen passing the observer, or posted by a replay.
    pub delivered: u8,
    /// Presses the hold swallowed and has not yet replayed or discarded.
    pub held: u8,
}

impl UserButtons {
    pub const LEFT: u8 = 1;
    pub const RIGHT: u8 = 2;
    pub const OTHER: u8 = 4;

    /// Packed for an atomic: delivered in the low byte, held in the high.
    pub const fn to_bits(self) -> u16 {
        (self.delivered as u16) | ((self.held as u16) << 8)
    }

    pub const fn from_bits(bits: u16) -> Self {
        Self {
            delivered: (bits & 0xff) as u8,
            held: (bits >> 8) as u8,
        }
    }

    /// The observer saw the button change.
    pub fn on_delivered(&mut self, bit: u8, down: bool) {
        if down {
            self.delivered |= bit;
        } else {
            self.delivered &= !bit;
            self.held &= !bit;
        }
    }

    /// The hold swallowed the button change. It leaves `delivered` alone.
    pub fn on_held(&mut self, bit: u8, down: bool) {
        if down {
            self.held |= bit;
        } else {
            self.held &= !bit;
        }
    }

    /// The hold posted the button change to macOS.
    pub fn on_replayed(&mut self, bit: u8, down: bool) {
        self.held &= !bit;
        if down {
            self.delivered |= bit;
        } else {
            self.delivered &= !bit;
        }
    }

    /// The hold ended: what it never replayed is gone.
    pub fn clear_held(&mut self) {
        self.held = 0;
    }

    /// A loan's synthetic release is due: macOS has no user press of it.
    pub fn should_release_synthetic(&self, bit: u8) -> bool {
        self.delivered & bit == 0
    }

    /// The user holds some button, delivered or not.
    pub fn any_down(&self) -> bool {
        (self.delivered | self.held) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_press_still_releases_the_loan_button() {
        let mut b = UserButtons::default();
        b.on_held(UserButtons::LEFT, true);
        assert!(b.any_down());
        assert!(b.should_release_synthetic(UserButtons::LEFT));
    }

    #[test]
    fn delivered_press_is_the_users_to_release() {
        let mut b = UserButtons::default();
        b.on_delivered(UserButtons::LEFT, true);
        assert!(b.any_down());
        assert!(!b.should_release_synthetic(UserButtons::LEFT));
    }

    #[test]
    fn held_then_replayed_becomes_delivered() {
        let mut b = UserButtons::default();
        b.on_held(UserButtons::LEFT, true);
        b.on_replayed(UserButtons::LEFT, true);
        assert_eq!(b.held, 0);
        assert!(!b.should_release_synthetic(UserButtons::LEFT));
        b.on_delivered(UserButtons::LEFT, false);
        assert!(!b.any_down());
    }

    #[test]
    fn held_down_and_up_replayed_ends_clear() {
        let mut b = UserButtons::default();
        b.on_held(UserButtons::LEFT, true);
        b.on_held(UserButtons::LEFT, false);
        b.on_replayed(UserButtons::LEFT, true);
        b.on_replayed(UserButtons::LEFT, false);
        assert_eq!(b, UserButtons::default());
        assert!(!b.any_down());
    }

    #[test]
    fn discarded_held_press_clears() {
        let mut b = UserButtons::default();
        b.on_held(UserButtons::RIGHT, true);
        b.clear_held();
        assert!(!b.any_down());
        assert_eq!(b.delivered, 0);
    }

    #[test]
    fn delivered_down_with_held_up_waits_for_replay() {
        let mut b = UserButtons::default();
        b.on_delivered(UserButtons::LEFT, true);
        b.on_held(UserButtons::LEFT, false);
        assert!(!b.should_release_synthetic(UserButtons::LEFT));
        b.on_replayed(UserButtons::LEFT, false);
        assert!(b.should_release_synthetic(UserButtons::LEFT));
    }

    #[test]
    fn buttons_are_independent_and_pack() {
        let mut b = UserButtons::default();
        b.on_held(UserButtons::LEFT, true);
        b.on_delivered(UserButtons::OTHER, true);
        assert!(b.should_release_synthetic(UserButtons::RIGHT));
        assert!(b.should_release_synthetic(UserButtons::LEFT));
        assert!(!b.should_release_synthetic(UserButtons::OTHER));
        assert_eq!(UserButtons::from_bits(b.to_bits()), b);
    }

    use crate::autonomy::Mode;

    #[test]
    fn no_clock_runs_before_the_first_held_event() {
        let mut armed = Armed::new();
        assert_eq!(armed.deadline(Mode::Auto), None);
        assert_eq!(armed.limit(), None);
        assert_eq!(
            armed.see(ArmedEvent::Ours, Mode::Auto, 100),
            ArmedVerdict::Pass
        );
        assert_eq!(
            armed.see(ArmedEvent::Input(Kind::Other), Mode::Auto, 100),
            ArmedVerdict::Pass
        );
        assert_eq!(armed.first(), None);
        assert_eq!(
            armed.see(ArmedEvent::Input(Kind::KeyDown), Mode::Auto, 500),
            ArmedVerdict::Hold
        );
        assert_eq!(armed.first(), Some(500));
        assert_eq!(armed.limit(), Some(500 + MAX_HOLD_MS));
        // A later event doesn't move the clock.
        armed.see(ArmedEvent::Input(Kind::KeyUp), Mode::Auto, 900);
        assert_eq!(armed.first(), Some(500));
        assert_eq!(armed.held(), 2);
    }

    #[test]
    fn autos_deadline_is_the_first_event_and_yolos_is_1_5_s_later() {
        let mut armed = Armed::new();
        armed.see(ArmedEvent::Input(Kind::MouseDown), Mode::Yolo, 1_000);
        assert_eq!(armed.deadline(Mode::Auto), Some(1_000));
        assert_eq!(
            armed.deadline(Mode::Yolo),
            Some(1_000 + crate::user_activity::HELD_GRACE_MS)
        );
    }

    #[test]
    fn tagged_events_pass_and_moves_touch_only_in_auto() {
        let mut armed = Armed::new();
        assert_eq!(
            armed.see(ArmedEvent::Ours, Mode::Yolo, 0),
            ArmedVerdict::Pass
        );
        assert_eq!(
            armed.see(ArmedEvent::Moved, Mode::Yolo, 0),
            ArmedVerdict::Pass
        );
        assert_eq!(
            armed.see(ArmedEvent::Moved, Mode::Auto, 0),
            ArmedVerdict::Touched
        );
        assert_eq!(armed.first(), None);
    }

    #[test]
    fn the_stop_chord_is_seen_before_anything_is_held() {
        let mut armed = Armed::new();
        assert_eq!(
            armed.see(ArmedEvent::StopChord, Mode::Yolo, 0),
            ArmedVerdict::Stop
        );
        assert_eq!(armed.held(), 0);
        assert_eq!(armed.first(), None);
    }

    #[test]
    fn an_armed_hold_ends_when_full() {
        let mut armed = Armed::new();
        for n in 1..MAX_EVENTS {
            assert_eq!(
                armed.see(ArmedEvent::Input(Kind::KeyDown), Mode::Yolo, n as u64),
                ArmedVerdict::Hold
            );
        }
        assert_eq!(
            armed.see(ArmedEvent::Input(Kind::KeyUp), Mode::Yolo, 999),
            ArmedVerdict::HoldAndEnd
        );
        // Full: YOLO's grace is over at once.
        assert_eq!(armed.deadline(Mode::Yolo), Some(1));
        // Past the cap a drag or a new key isn't kept; a release is, so
        // the presses already held end.
        assert_eq!(
            armed.see(ArmedEvent::Input(Kind::MouseDragged), Mode::Yolo, 1000),
            ArmedVerdict::Drop
        );
        assert_eq!(
            armed.see(ArmedEvent::Input(Kind::KeyDown), Mode::Yolo, 1001),
            ArmedVerdict::Drop
        );
        assert_eq!(
            armed.see(ArmedEvent::Input(Kind::KeyUp), Mode::Yolo, 1002),
            ArmedVerdict::Hold
        );
        // A long drag past the cap counts nothing, and the Shift release
        // after it is still kept.
        let kept = armed.held();
        for n in 0..4 * MAX_EVENTS {
            assert_eq!(
                armed.see(
                    ArmedEvent::Input(Kind::MouseDragged),
                    Mode::Yolo,
                    1003 + n as u64
                ),
                ArmedVerdict::Drop
            );
        }
        assert_eq!(armed.held(), kept);
        assert_eq!(
            armed.see(ArmedEvent::Input(Kind::Modifiers), Mode::Yolo, 9999),
            ArmedVerdict::Hold
        );
        assert_eq!(
            armed.see(ArmedEvent::Input(Kind::MouseUp), Mode::Yolo, 9999),
            ArmedVerdict::Hold
        );
    }

    fn seen(kind: Kind, code: i64) -> Seen {
        Seen {
            front: 7,
            kind,
            code,
            ours: false,
        }
    }

    fn kinds<E>(held: Vec<(Kind, E)>) -> Vec<E> {
        held.into_iter().map(|(_, e)| e).collect()
    }

    #[test]
    fn input_for_the_app_is_held_in_order_and_released_whole() {
        let mut hold = KeyHold::new(7);
        assert_eq!(
            hold.see(seen(Kind::KeyDown, 0), "a down"),
            (Verdict::Hold, None)
        );
        assert_eq!(
            hold.see(seen(Kind::MouseDown, 0), "press"),
            (Verdict::Hold, None)
        );
        assert_eq!(
            hold.see(seen(Kind::MouseUp, 0), "release"),
            (Verdict::Hold, None)
        );
        assert_eq!(
            hold.see(seen(Kind::KeyUp, 0), "a up"),
            (Verdict::Hold, None)
        );
        assert_eq!(
            kinds(hold.release(End::HandedBack)),
            vec!["a down", "press", "release", "a up"]
        );
        assert_eq!(hold.ended(), Some(End::HandedBack));
        assert_eq!(
            hold.see(seen(Kind::KeyUp, 1), "b up"),
            (Verdict::Pass, Some("b up"))
        );
    }

    #[test]
    fn other_apps_input_moves_and_our_own_pass() {
        let mut hold = KeyHold::new(7);
        let other = Seen {
            front: 8,
            ..seen(Kind::KeyDown, 0)
        };
        assert_eq!(hold.see(other, "other"), (Verdict::Pass, Some("other")));
        assert_eq!(
            hold.see(seen(Kind::Other, 0), "move"),
            (Verdict::Pass, Some("move"))
        );
        let ours = Seen {
            ours: true,
            ..seen(Kind::KeyDown, 0)
        };
        assert_eq!(
            hold.see(ours, "replayed"),
            (Verdict::Pass, Some("replayed"))
        );
        assert!(hold.is_open());
    }

    #[test]
    fn a_front_hold_holds_keys_for_agent_screen_in_front_of_the_app() {
        let mut hold = KeyHold::new(7).also(8);
        let to_agent_screen = Seen {
            front: 8,
            ..seen(Kind::KeyDown, 1)
        };
        assert!(!hold.typed());
        assert_eq!(hold.see(to_agent_screen, "a"), (Verdict::Hold, None));
        assert_eq!(hold.see(seen(Kind::KeyDown, 2), "b"), (Verdict::Hold, None));
        let elsewhere = Seen {
            front: 9,
            ..seen(Kind::KeyDown, 3)
        };
        assert_eq!(hold.see(elsewhere, "c"), (Verdict::Pass, Some("c")));
        assert!(hold.typed());
        assert_eq!(kinds(hold.release(End::HandedBack)), vec!["a", "b"]);
    }

    #[test]
    fn a_release_or_drag_whose_press_went_out_before_passes() {
        let mut hold = KeyHold::new(7);
        assert_eq!(
            hold.see(seen(Kind::KeyUp, 4), "up"),
            (Verdict::Pass, Some("up"))
        );
        assert_eq!(
            hold.see(seen(Kind::MouseDragged, 0), "drag"),
            (Verdict::Pass, Some("drag"))
        );
        assert_eq!(
            hold.see(seen(Kind::MouseUp, 0), "mup"),
            (Verdict::Pass, Some("mup"))
        );
        // A key's code and a button's number don't pair with each other.
        hold.see(seen(Kind::KeyDown, 0), "a down");
        assert_eq!(
            hold.see(seen(Kind::MouseUp, 0), "m"),
            (Verdict::Pass, Some("m"))
        );
        assert_eq!(
            hold.see(seen(Kind::KeyUp, 0), "a up"),
            (Verdict::Hold, None)
        );
    }

    #[test]
    fn a_full_hold_ends_and_drops_nothing() {
        let mut hold = KeyHold::new(7);
        for i in 0..MAX_EVENTS - 1 {
            assert_eq!(
                hold.see(seen(Kind::Modifiers, 56), i),
                (Verdict::Hold, None)
            );
        }
        assert_eq!(
            hold.see(seen(Kind::Modifiers, 56), MAX_EVENTS - 1),
            (Verdict::HoldAndEnd, None)
        );
        // Until it has ended, input is still held.
        assert_eq!(
            hold.see(seen(Kind::Modifiers, 56), MAX_EVENTS),
            (Verdict::HoldAndEnd, None)
        );
        assert_eq!(hold.release(End::Full).len(), MAX_EVENTS + 1);
    }

    #[test]
    fn held_input_goes_only_to_the_users_key_window() {
        use Destination::*;
        assert_eq!(destination(true, true, Some(true)), Send);
        assert_eq!(destination(true, false, Some(false)), Send);
        assert_eq!(destination(true, false, Some(true)), Discard);
        assert_eq!(destination(true, false, None), Discard);
        assert_eq!(destination(false, true, Some(false)), Discard);
    }

    #[test]
    fn a_discard_drops_only_key_downs() {
        // Mouse events go to the window under the pointer, on the user's
        // screen; key ups and modifier changes type nothing and keep the
        // app's key state paired.
        assert!(!sent_on_discard(Kind::KeyDown));
        for kind in [
            Kind::KeyUp,
            Kind::Modifiers,
            Kind::MouseDown,
            Kind::MouseUp,
            Kind::MouseDragged,
        ] {
            assert!(sent_on_discard(kind), "{kind:?}");
        }
    }

    #[test]
    fn a_failed_press_ends_the_hold_with_the_users_input_intact() {
        let mut hold = KeyHold::new(7);
        hold.see(seen(Kind::KeyDown, 0), "a down");
        hold.see(seen(Kind::KeyUp, 0), "a up");
        assert_eq!(kinds(hold.release(End::NoWindow)), vec!["a down", "a up"]);
        assert_eq!(hold.ended(), Some(End::NoWindow));
        assert_eq!(destination(true, true, Some(false)), Destination::Send);
    }
}
