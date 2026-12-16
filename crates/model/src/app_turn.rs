//! App Turn: one Agent Display at a time delivers input to an app's
//! process, for one call (ADR 0030).
//!
//! An app sends every key to its key window and lets a click make a window
//! key, whichever display that window is on. Two sessions typing into
//! their own windows of one app at once would each move the key focus, and
//! the rest of one's text would land in the other's window. So one display
//! holds a process's turn for one call's delivery: a `type` with its
//! read-back, a key, a click, a drag, a menu press, or a launch from its
//! New Window press until its window is caught ([`What`]). Another display
//! waits up to [`WAIT_MS`], then is refused with nothing sent ([`enter`]).
//! No call goes ahead after the wait.
//!
//! A real-input loan (ADR 0013) takes the same turn. It moves the user's
//! own pointer, so it shares the turn with nobody, not even input from its
//! own display.

use crate::model::DisplayId;
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeMap;

/// How long a call waits for another display's turn at the same process.
pub const WAIT_MS: u64 = 15_000;

/// What a turn delivers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Keys,
    Pointer,
    Menu,
    Launch,
    /// A real-input loan: the user's pointer (ADR 0013).
    Loan,
}

impl What {
    /// What the holder is doing, for a reply: "typing into".
    pub fn doing(self) -> &'static str {
        match self {
            Self::Keys => "typing into",
            Self::Pointer => "clicking in",
            Self::Menu => "pressing a menu item in",
            Self::Launch => "opening a window of",
            Self::Loan => "using the user's pointer in",
        }
    }
}

/// One display's turn at a process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Turn {
    pub display: DisplayId,
    /// When the turn started, on the caller's clock.
    pub since_ms: u64,
    pub what: What,
}

/// What a call that wants a process's turn does now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enter {
    /// The turn is free, or already this display's: deliver.
    Go,
    /// Another display has it: wait for it to end.
    Wait { holder: Turn },
    /// Waited [`WAIT_MS`] for `holder`: send nothing.
    Refuse { holder: Turn },
}

/// Whether display `by`, wanting the turn for `what` after waiting
/// `waited_ms`, may deliver now. A display's calls share its own turn, as
/// a launch's wake click shares the launch's; a loan shares with nobody.
pub fn enter(held: Option<Turn>, by: DisplayId, what: What, waited_ms: u64) -> Enter {
    match held {
        None => Enter::Go,
        Some(h) if h.display == by && h.what != What::Loan && what != What::Loan => Enter::Go,
        Some(holder) if waited_ms < WAIT_MS => Enter::Wait { holder },
        Some(holder) => Enter::Refuse { holder },
    }
}

/// A posted press owes one release. A refused App Turn leaves that same
/// press available to a later call or Takeover cleanup.
pub fn release_button<T>(posted: &mut Option<T>, deliver: impl FnOnce(&T) -> bool) -> bool {
    posted.take_if(|press| deliver(press)).is_some()
}

/// The turns held now, by process id. A display that enters again while it
/// holds the turn adds to it; the turn ends when every entry has left.
#[derive(Debug, Default)]
pub struct Turns {
    held: BTreeMap<i32, (Turn, u32)>,
}

impl Turns {
    pub const fn new() -> Self {
        Self {
            held: BTreeMap::new(),
        }
    }

    /// [`enter`] for `pid`; on [`Enter::Go`] the turn is `by`'s until it
    /// [`leave`](Self::leave)s.
    pub fn enter(
        &mut self,
        pid: i32,
        by: DisplayId,
        what: What,
        now_ms: u64,
        waited_ms: u64,
    ) -> Enter {
        let held = self.held.get(&pid).map(|(turn, _)| *turn);
        let answer = enter(held, by, what, waited_ms);
        if answer == Enter::Go {
            self.held
                .entry(pid)
                .and_modify(|(_, entries)| *entries += 1)
                .or_insert((
                    Turn {
                        display: by,
                        since_ms: now_ms,
                        what,
                    },
                    1,
                ));
        }
        answer
    }

    /// One of `by`'s entries into `pid`'s turn is done.
    pub fn leave(&mut self, pid: i32, by: DisplayId) {
        let Some((turn, entries)) = self.held.get_mut(&pid) else {
            return;
        };
        if turn.display != by {
            return;
        }
        *entries -= 1;
        if *entries == 0 {
            self.held.remove(&pid);
        }
    }

    pub fn holder(&self, pid: i32) -> Option<Turn> {
        self.held.get(&pid).map(|(turn, _)| *turn)
    }
}

/// The `app_busy` reply for a call refused by `holder`'s turn, `secs` into
/// it: "Claude Code · Book flights is typing into `WeCom` (9 s). Nothing was
/// sent. Repeat the call."
pub fn busy_text(holder: &str, app: &str, what: What, secs: u64) -> String {
    format!(
        "{holder} is {} {app} ({secs} s). Nothing was sent. Repeat the call.",
        what.doing()
    )
}

/// The `app_busy` reply for keys whose app's key window stayed on
/// `holder`'s display after the target was made main, as behind a dialog
/// that session has open.
pub fn key_window_text(holder: &str, app: &str) -> String {
    format!(
        "{app}'s key window is on {holder}'s display, as when it has a dialog open, so keys would reach that window. Nothing was sent. Repeat the call."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: DisplayId = 1;
    const B: DisplayId = 2;
    const WECOM: i32 = 500;

    #[test]
    fn a_timed_out_release_can_be_retried_only_until_it_posts() {
        let mut turns = Turns::new();
        assert_eq!(turns.enter(WECOM, A, What::Keys, 0, 0), Enter::Go);
        let mut posted = Some(WECOM);
        let mut ups = Vec::new();
        let mut release = |turns: &mut Turns| {
            release_button(&mut posted, |&pid| {
                if turns.enter(pid, B, What::Pointer, WAIT_MS, WAIT_MS) != Enter::Go {
                    return false;
                }
                ups.push(pid);
                turns.leave(pid, B);
                true
            })
        };
        assert!(!release(&mut turns));
        turns.leave(WECOM, A);
        assert!(release(&mut turns));
        assert!(!release(&mut turns));
        assert_eq!(ups, [WECOM]);
    }

    // Rule 1: one display holds a process's turn for one call's delivery.
    #[test]
    fn one_display_holds_the_turn_until_its_call_leaves() {
        let mut turns = Turns::default();
        assert_eq!(turns.enter(WECOM, A, What::Keys, 0, 0), Enter::Go);
        let holder = turns.holder(WECOM).unwrap();
        assert_eq!((holder.display, holder.what), (A, What::Keys));
        // A's own wake click shares its turn and leaves it held.
        assert_eq!(turns.enter(WECOM, A, What::Pointer, 10, 0), Enter::Go);
        turns.leave(WECOM, A);
        assert!(matches!(
            turns.enter(WECOM, B, What::Keys, 20, 0),
            Enter::Wait { .. }
        ));
        turns.leave(WECOM, A);
        assert_eq!(turns.holder(WECOM), None);
        assert_eq!(turns.enter(WECOM, B, What::Keys, 30, 0), Enter::Go);
        // Another process is another turn.
        assert_eq!(turns.enter(WECOM + 1, A, What::Keys, 30, 0), Enter::Go);
    }

    // Rule 2: another display waits up to WAIT_MS, then is refused.
    #[test]
    fn another_display_waits_then_is_refused_with_the_holder() {
        let mut turns = Turns::default();
        turns.enter(WECOM, A, What::Keys, 0, 0);
        let holder = turns.holder(WECOM).unwrap();
        assert_eq!(
            turns.enter(WECOM, B, What::Pointer, 100, WAIT_MS - 1),
            Enter::Wait { holder }
        );
        assert_eq!(
            turns.enter(WECOM, B, What::Pointer, 100, WAIT_MS),
            Enter::Refuse { holder }
        );
        // A refusal takes nothing: the turn stays A's.
        assert_eq!(turns.holder(WECOM), Some(holder));
        // B leaving what it never entered changes nothing.
        turns.leave(WECOM, B);
        assert_eq!(turns.holder(WECOM), Some(holder));
        assert_eq!(
            busy_text("Claude Code · Book flights", "WeCom", holder.what, 9),
            "Claude Code · Book flights is typing into WeCom (9 s). Nothing was sent. Repeat the call."
        );
    }

    // Rule 3: keys whose key window is another session's are refused,
    // naming it.
    #[test]
    fn another_sessions_key_window_names_that_session() {
        use crate::key_window::{AppWindow, KeyWindow, key_window};
        let ours = AppWindow {
            id: 1,
            on_agent_display: true,
            on_other_display: false,
        };
        let theirs = AppWindow {
            id: 2,
            on_agent_display: true,
            on_other_display: true,
        };
        let reach = key_window(1, Some(2), &[ours, theirs]);
        assert_eq!(reach, KeyWindow::OtherSession(2));
        assert!(!reach.safe());
        assert_eq!(
            key_window_text("Codex · Reply", "WeCom"),
            "WeCom's key window is on Codex · Reply's display, as when it has a dialog open, so keys would reach that window. Nothing was sent. Repeat the call."
        );
    }

    // Rule 4: a real-input loan takes the same turn and shares it with
    // nobody, its own display included.
    #[test]
    fn a_loan_shares_the_turn_with_nobody() {
        let mut turns = Turns::default();
        assert_eq!(turns.enter(WECOM, A, What::Loan, 0, 0), Enter::Go);
        assert!(matches!(
            turns.enter(WECOM, A, What::Keys, 1, 0),
            Enter::Wait { .. }
        ));
        assert!(matches!(
            turns.enter(WECOM, B, What::Keys, 1, 0),
            Enter::Wait { .. }
        ));
        turns.leave(WECOM, A);
        assert_eq!(turns.enter(WECOM, A, What::Keys, 2, 0), Enter::Go);
        // Background input in flight holds the loan off, from its own
        // display too.
        assert!(matches!(
            turns.enter(WECOM, A, What::Loan, 3, 0),
            Enter::Wait { .. }
        ));
        assert!(matches!(
            turns.enter(WECOM, A, What::Loan, 3, WAIT_MS),
            Enter::Refuse { .. }
        ));
    }
}
