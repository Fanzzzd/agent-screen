//! Keeping an agent's window on its Agent Display for a few seconds after
//! something that may make its app or a window manager move it: a placement,
//! or real input that changed the window's geometry.

use core::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// After `place_window`: the window goes back each time it leaves.
    Placement,
    /// After a real input gesture: the window goes back twice at most, and
    /// only until the user touches the mouse or keyboard.
    RealInput,
}

/// What one look at the window found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sight {
    /// Closed, taken back, or recorded for someone else.
    Gone,
    Takeover,
    /// Display bounds and window frames disagree until the layout settles.
    DisplaysChanging,
    Home,
    Away,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Wait,
    PutBack,
    End(End),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Settled,
    NotOurs,
    Takeover,
    UserActed,
    KeepsLeaving,
}

/// How long after a gesture its window may still be put back, however long
/// the looks and the moves take.
pub const REAL_INPUT_WATCH: Duration = Duration::from_secs(3);

const EVERY: Duration = Duration::from_millis(250);
/// Changing displays cost a placement no look, so rounds bound a layout that
/// never settles.
const MAX_ROUNDS: u32 = 40;
const MAX_PUT_BACKS: u32 = 2;

impl Policy {
    /// Three seconds of looks. Real input also looks at time zero.
    const fn looks(self) -> u32 {
        match self {
            Self::Placement => 12,
            Self::RealInput => 13,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Watch {
    policy: Policy,
    rounds: u32,
    looks: u32,
    put_backs: u32,
    ended: Option<End>,
}

impl Watch {
    pub const fn new(policy: Policy) -> Self {
        Self {
            policy,
            rounds: 0,
            looks: 0,
            put_backs: 0,
            ended: None,
        }
    }

    /// How long to wait before the next look, or None once the watch is over.
    pub fn next_look(&self) -> Option<Duration> {
        if self.ended.is_some() || self.is_spent() {
            None
        } else if self.policy == Policy::RealInput && self.rounds == 0 {
            Some(Duration::ZERO)
        } else {
            Some(EVERY)
        }
    }

    /// How often `step` asked for the window to be put back.
    pub fn put_backs(&self) -> u32 {
        self.put_backs
    }

    /// `user_still` is false once the user touched the mouse or keyboard
    /// since the gesture. A placement ignores it.
    pub fn step(&mut self, sight: Sight, user_still: bool) -> Step {
        if let Some(end) = self.ended {
            return Step::End(end);
        }
        self.rounds += 1;
        if sight != Sight::DisplaysChanging || self.policy == Policy::RealInput {
            self.looks += 1;
        }
        let step = self.decide(sight, user_still);
        match step {
            Step::Wait => {}
            Step::PutBack => self.put_backs += 1,
            Step::End(end) => self.ended = Some(end),
        }
        step
    }

    fn decide(&self, sight: Sight, user_still: bool) -> Step {
        let real_input = self.policy == Policy::RealInput;
        match sight {
            Sight::Gone => Step::End(End::NotOurs),
            Sight::Takeover if real_input => Step::End(End::Takeover),
            _ if real_input && !user_still => Step::End(End::UserActed),
            Sight::Away if real_input && self.put_backs == MAX_PUT_BACKS => {
                Step::End(End::KeepsLeaving)
            }
            Sight::Away => Step::PutBack,
            Sight::Home | Sight::Takeover | Sight::DisplaysChanging if self.is_spent() => {
                Step::End(End::Settled)
            }
            Sight::Home | Sight::Takeover | Sight::DisplaysChanging => Step::Wait,
        }
    }

    fn is_spent(&self) -> bool {
        self.looks >= self.policy.looks() || self.rounds >= MAX_ROUNDS
    }
}

/// Where a window manager files a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedOn<'a> {
    /// No window manager files it.
    Nowhere,
    Monitor(&'a str),
    /// The window manager did not answer, or cannot be asked.
    Unreadable,
}

/// Who most likely moved a window off its display. For diagnostics only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mover {
    WindowManager,
    AppLikely,
    Unknown,
}

/// A manager that moved the window files it on the monitor it landed on.
pub fn mover(managed_on: ManagedOn<'_>, landed: Option<&str>) -> Mover {
    match (managed_on, landed) {
        (ManagedOn::Unreadable, _) | (_, None) => Mover::Unknown,
        (ManagedOn::Monitor(monitor), Some(landed)) if monitor == landed => Mover::WindowManager,
        (ManagedOn::Monitor(_) | ManagedOn::Nowhere, Some(_)) => Mover::AppLikely,
    }
}

#[cfg(test)]
mod tests;
