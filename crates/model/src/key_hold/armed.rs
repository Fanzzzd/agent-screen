//! The armed hold of an Autonomy Mode's grant, and the user's mouse
//! buttons kept apart by who has seen the press.

use super::{Kind, MAX_EVENTS, MAX_HOLD_MS};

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
