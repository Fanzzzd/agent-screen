//! Explicit `end_display` transaction state machine (OS-free domain rules).
//!
//! Tracks each ended virtual Agent Display `(display_id, lifetime)` through
//! explicit per-window and display-level states (`returning`, `returned`,
//! `transit`, `failed`, `review`) so `end_display` never reports a premature
//! `returned` outcome before handover restoration or Transit Display parking
//! is confirmed.

mod registry;
mod transaction;

pub use registry::EndTransactions;
pub use transaction::EndDisplayTransaction;

#[cfg(not(test))]
use crate::prelude::*;
use core::fmt::Write as _;

use crate::model::{DisplayId, Disposition, WindowId, WindowTarget};

/// Maximum number of ended display transactions kept for idempotent
/// `end_display` calls and diagnostics.
pub const KEEP: usize = crate::ended::KEEP;

/// Explicit display-level outcome of an `end_display` transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndDisplayState {
    /// One or more handover returns or transit placements are still in flight
    /// (including handovers deferred while a Window Turn transfer settles).
    Returning,
    /// Every returning handover was confirmed back with the user (or none
    /// existed) and no windows stay on the display for review.
    Returned,
    /// Returning handovers are confirmed parked on the Transit Display pending
    /// user pickup, with no in-flight returns, failures, or review windows.
    Transit,
    /// One or more handover returns failed explicitly with a reason and remain
    /// on the ended display for dismissal; never collapsed into `Returned`.
    Failed,
    /// The display ended in review: one or more non-handover windows stay on
    /// the display for the user to review, or the user closed the display for
    /// dismissal.
    Review,
}

impl EndDisplayState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Returning => "returning",
            Self::Returned => "returned",
            Self::Transit => "transit",
            Self::Failed => "failed",
            Self::Review => "review",
        }
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "returning" => Some(Self::Returning),
            "returned" => Some(Self::Returned),
            "transit" => Some(Self::Transit),
            "failed" => Some(Self::Failed),
            "review" => Some(Self::Review),
            _ => None,
        }
    }

    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Returning)
    }
}

/// Explicit per-window state of a Handover within an `end_display` transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoverReturnState {
    /// Return or transit parking is still in flight.
    Returning {
        /// True while waiting for an active Window Turn transfer to settle or
        /// roll back before returning home.
        deferred_for_turn: bool,
    },
    /// Confirmed back on the user's screen or Dock (or already closed/left).
    Returned,
    /// Confirmed parked on the Transit Display `display`.
    Transit { display: DisplayId },
    /// Return explicitly failed with `reason`; stays on the ended display for
    /// review and dismissal.
    Failed { reason: String },
}

impl HandoverReturnState {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Returning { .. } => "returning",
            Self::Returned => "returned",
            Self::Transit { .. } => "transit",
            Self::Failed { .. } => "failed",
        }
    }

    pub const fn is_returning(&self) -> bool {
        matches!(self, Self::Returning { .. })
    }

    pub const fn is_terminal(&self) -> bool {
        !self.is_returning()
    }
}

/// A non-handover window staying on an ended display for the user's review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewWindow {
    pub window_id: WindowId,
    pub app: Option<String>,
    pub origin: String,
    pub disposition: Option<Disposition>,
    pub off_screen: Option<String>,
}

/// One Handover tracked by an `end_display` transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoverEntry {
    pub target: WindowTarget,
    pub app: Option<String>,
    pub state: HandoverReturnState,
}

/// Explicit failure entry for a Handover that could not return.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedHandover {
    pub window_id: WindowId,
    pub app: Option<String>,
    pub reason: String,
}

/// Error returned when an illegal transaction state transition is attempted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransitionError {
    /// No transaction exists for `(display, lifetime)`.
    UnknownTransaction { display: DisplayId, lifetime: u64 },
    /// The window is not tracked as a returning handover in this transaction.
    UnknownWindow { window: WindowId },
    /// The handover already reached a terminal state and cannot be overwritten.
    AlreadyTerminal {
        window: WindowId,
        current: HandoverReturnState,
    },
    /// A failure transition requires a non-empty reason.
    EmptyFailureReason,
}

/// Snapshot of a display-end transaction's current state and disjoint window
/// buckets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransactionSummary {
    pub state: EndDisplayState,
    pub review: Vec<ReviewWindow>,
    pub returning: Vec<WindowId>,
    pub returned: Vec<WindowId>,
    pub transit: Vec<WindowId>,
    pub transit_display: Option<DisplayId>,
    pub failed: Vec<FailedHandover>,
}

impl TransactionSummary {
    /// Human- and agent-facing note describing the exact transaction outcome,
    /// without ever claiming unconfirmed or failed handovers returned.
    pub fn note(&self) -> String {
        let mut note = String::new();
        match self.state {
            EndDisplayState::Returning => {
                let n = self.returning.len();
                let (noun, verb) = if n == 1 {
                    ("window", "is")
                } else {
                    ("windows", "are")
                };
                write!(
                    note,
                    "The display ended, and {n} handed-over {noun} {verb} still returning to the user."
                )
                .ok();
                append_review_clause(&mut note, &self.review, true);
                append_returned_count(&mut note, self.returned.len(), true);
                append_transit_count(&mut note, self.transit.len());
                append_failed_count(&mut note, self.failed.len());
                note.push_str(" Call end_display again to check the final status.");
            }
            EndDisplayState::Failed => {
                let n = self.failed.len();
                let (noun, verb) = if n == 1 {
                    ("window", "remains")
                } else {
                    ("windows", "remain")
                };
                write!(
                    note,
                    "The display ended, but {n} handed-over {noun} failed to return and {verb} on the display for the user to review."
                )
                .ok();
                append_review_clause(&mut note, &self.review, true);
                append_returned_count(&mut note, self.returned.len(), false);
                append_transit_count(&mut note, self.transit.len());
            }
            EndDisplayState::Review => {
                append_review_clause(&mut note, &self.review, false);
                if !self.returned.is_empty() {
                    if self.returned.len() == 1 {
                        note.push_str(" The window the user handed over returned to them.");
                    } else {
                        note.push_str(" The windows the user handed over returned to them.");
                    }
                }
                append_transit_count(&mut note, self.transit.len());
            }
            EndDisplayState::Transit => {
                let n = self.transit.len();
                let (noun, verb, poss, obj) = if n == 1 {
                    ("window", "waits", "its", "it")
                } else {
                    ("windows", "wait", "their", "them")
                };
                write!(
                    note,
                    "The display ended, and {n} handed-over {noun} {verb} on the Transit Display until the user activates {poss} app or takes {obj} back."
                )
                .ok();
                append_returned_count(&mut note, self.returned.len(), false);
            }
            EndDisplayState::Returned => {
                note.push_str("The display closed: none of your windows was left on it.");
                if !self.returned.is_empty() {
                    if self.returned.len() == 1 {
                        note.push_str(" The window the user handed over returned to them.");
                    } else {
                        note.push_str(" The windows the user handed over returned to them.");
                    }
                }
            }
        }
        note
    }
}

fn append_review_clause(note: &mut String, review: &[ReviewWindow], secondary: bool) {
    if review.is_empty() {
        return;
    }
    let n = review.len();
    let suffix = if n == 1 { "" } else { "s" };
    if secondary {
        write!(
            note,
            " The display also waits for the user to review its {n} window{suffix}."
        )
        .ok();
    } else {
        write!(
            note,
            "The display waits for the user to review its {n} window{suffix}."
        )
        .ok();
    }
    let unset = review.iter().filter(|w| w.disposition.is_none()).count();
    if unset > 0 {
        let them = if unset == 1 { "it" } else { "them" };
        write!(
            note,
            " {unset} had no disposition, so the user decides {them} without your verdict."
        )
        .ok();
    }
}

fn append_returned_count(note: &mut String, count: usize, already: bool) {
    if count == 0 {
        return;
    }
    let noun = if count == 1 { "window" } else { "windows" };
    if already {
        write!(note, " {count} handed-over {noun} already returned.").ok();
    } else {
        write!(note, " {count} handed-over {noun} returned to the user.").ok();
    }
}

fn append_transit_count(note: &mut String, count: usize) {
    if count == 0 {
        return;
    }
    let (noun, verb, poss, obj) = if count == 1 {
        ("window", "waits", "its", "it")
    } else {
        ("windows", "wait", "their", "them")
    };
    write!(
        note,
        " {count} handed-over {noun} {verb} on the Transit Display until the user activates {poss} app or takes {obj} back."
    )
    .ok();
}

fn append_failed_count(note: &mut String, count: usize) {
    if count == 0 {
        return;
    }
    let (noun, verb) = if count == 1 {
        ("window", "remains")
    } else {
        ("windows", "remain")
    };
    write!(
        note,
        " {count} handed-over {noun} failed to return and {verb} on the display for review."
    )
    .ok();
}

#[cfg(test)]
mod tests;
