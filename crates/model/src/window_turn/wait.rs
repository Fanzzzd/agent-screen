//! How a `place_window` call waiting in line for a window ends (ADR 0030).

use crate::model::DisplayId;

/// The longest `timeout_seconds` a waiting call takes.
pub const MAX_WAIT_SECS: f64 = 600.0;

/// The wait when the call gives no `timeout_seconds`.
pub const DEFAULT_WAIT_SECS: f64 = super::QUEUE_SECS;

/// How long a call with `timeout_seconds` of `timeout` waits in line.
pub fn wait_secs(timeout: Option<f64>) -> f64 {
    timeout
        .unwrap_or(DEFAULT_WAIT_SECS)
        .clamp(0.0, MAX_WAIT_SECS)
}

/// What the call has left of its wait `elapsed_secs` after it started,
/// for anything it waits on next. None once the timeout has passed: the
/// call opens nothing that would wait a new timeout (#509).
pub fn left_secs(timeout: Option<f64>, elapsed_secs: f64) -> Option<f64> {
    let left = wait_secs(timeout) - elapsed_secs.max(0.0);
    (left > 0.0).then_some(left)
}

/// What a waiting call sees on one check.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is one fact a waiting call reads in one check"
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// The asking display is still the one that asked.
    pub live: bool,
    /// The window became the asking display's by the deadline
    /// ([`crate::model::Displays::turn_landed_by`]).
    pub arrived: bool,
    /// The mover recorded a failed move to this call.
    pub failed: bool,
    /// The asking display asked for another window since.
    pub superseded: bool,
    /// The window's app became a Protected App.
    pub protected: bool,
    /// A move of the window to the asking display runs.
    pub moving_to_us: bool,
    /// Another display of the session took this call's place in line.
    pub replaced_by: Option<DisplayId>,
    /// The window still has a turn slot.
    pub known: bool,
    /// The call's timeout has passed.
    pub due: bool,
}

/// How the check ends the call, in [`wake`]'s order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    /// The asking display ended.
    Ended,
    /// The window is here.
    Arrived,
    /// The move to this call failed: the call answers its error.
    Failed,
    /// The display asked for another window.
    Replaced,
    /// Another display of the session took the call's place (#500).
    ReplacedBy(DisplayId),
    /// The window has no turn any more.
    Unknown,
    /// The timeout passed: `window_pending`.
    Pending,
    /// A Protected App's window: the user gives it on a card.
    Protected,
    /// Keep waiting.
    Wait,
}

/// How one check of a waiting call ends it. A move running to the caller
/// holds off replacement and protection, which would strand the window it
/// brings. A request the display withdrew for another window says so
/// first, and a place another display of the session took wins over a
/// failed move: the window goes there now. A failure recorded for the call
/// wins over the timeout, so its error reaches the agent (#503). The timeout wins over protection, so
/// the Protected App card never opens a new full wait (#509).
pub fn wake(seen: Seen) -> Wake {
    if !seen.live {
        Wake::Ended
    } else if seen.arrived {
        Wake::Arrived
    } else if seen.superseded && !seen.moving_to_us {
        Wake::Replaced
    } else if let Some(to) = seen.replaced_by
        && !seen.moving_to_us
    {
        Wake::ReplacedBy(to)
    } else if seen.failed {
        Wake::Failed
    } else if !seen.known {
        Wake::Unknown
    } else if seen.due {
        Wake::Pending
    } else if seen.protected && !seen.moving_to_us {
        Wake::Protected
    } else {
        Wake::Wait
    }
}
