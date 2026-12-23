//! The user's real input is shared by every Agent Session. A grant admits
//! new requests too; a loan runs one complete operation at a time.
//! The platform must acknowledge release of a cancelled loan before another
//! loan can begin. Time here is monotonic milliseconds supplied by the caller.

use crate::autonomy::Mode;
use crate::model::DisplayId;
#[cfg(not(test))]
use crate::prelude::*;

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};

mod coordinator;
mod enqueue;
mod grant;
mod loan;
mod waiters;

pub use coordinator::{
    Click, Direct, DirectAction, DisplayGeometry, Drag, Front, FrontMethod, Gate, GeometryChange,
    HeldElement, HeldPopup, InputQueue, Look, MenuItem, Plan, WAITING_LINE_MS,
};

pub use waiters::{Seat, Waiters};

pub const IDLE_MS: u64 = 30_000;
pub const MAX_REQUESTS: usize = 256;
/// One Agent Session's share of `MAX_REQUESTS`, kept results included, so a
/// session that never says done cannot shut out the others.
pub const MAX_SESSION_REQUESTS: usize = 64;
pub type RequestId = u64;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Owner {
    pub session: String,
    pub connection: u64,
    pub display: DisplayId,
    generation: u64,
}

impl Owner {
    /// Whether `other` is a display of the same Agent Session, on the same
    /// connection. A session with several displays has one owner per
    /// display, and declares itself done for all of them at once.
    pub fn same_session(&self, other: &Self) -> bool {
        self.session == other.session && self.connection == other.connection
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    User,
    Disconnected,
    DisplayEnded,
    /// The same session asked for something else before this one ran.
    Replaced,
    Takeover,
    /// The owning session cancelled it.
    Withdrawn,
    /// The platform could not run it: a window left the display, or secure
    /// input was on.
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Queued,
    Running,
    /// The platform still owns input until it acknowledges cleanup.
    Stopping(Stop),
    Stopped(Stop),
    Completed,
    Declined,
}

impl Request {
    fn counts_waiter(&self) -> bool {
        self.front || !self.status.terminal()
    }

    /// Whether any of the agent's calls waits to perform it now.
    pub fn attached(&self) -> bool {
        self.waiters.current() > 0
    }

    /// A front request that ended, and a call has yet to read how.
    fn unread(&self) -> bool {
        self.front && self.waiters.count() > 0 && self.status.terminal()
    }

    /// End it while it still waits: nothing of it went out.
    fn end_unrun(&mut self, status: Status, now: u64) {
        self.status = status;
        self.times.ended = Some(now);
        self.sent = Some(false);
    }
}

impl Status {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Stopped(_) | Self::Completed | Self::Declined)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent request flags, each read on its own"
)]
pub struct Request {
    pub id: RequestId,
    pub owner: Owner,
    /// The caller keeps this token across waits and retries.
    pub operation: String,
    pub reason: String,
    pub status: Status,
    /// How many of the agent's calls wait to perform it now: the call that
    /// asked, a retry of it, an `input_queue wait`. A call that gives up
    /// waiting leaves its request queued, and runnable only while another
    /// still waits (#342). A front request counts them to its end and past
    /// it, until each has read how it ended.
    pub waiters: Waiters,
    /// When, by the queue's clock, the agent asked, the user's approval
    /// came to cover it, its loan started, and its loan ended, so the agent
    /// can tell the user's time from the executor's.
    pub times: Times,
    /// An action refused only because the user's window of the target app
    /// has focus (`enqueue_front`). It needs no grant and never takes the
    /// user's pointer: it runs through the background route once that app
    /// is no longer in front, and only while one of the agent's calls waits
    /// for it.
    pub front: bool,
    /// Its target belongs to a Protected App: only the user's Allow covers
    /// it, never a grant the Autonomy Mode opened (ADR 0025).
    pub ask_only: bool,
    /// Only an Allow given while it waited covers it: not a grant the mode
    /// opened, nor a grant of the user's it arrives in. Direct input on a
    /// User Display aimed at a Protected App or a macOS prompt (ADR 0032).
    pub each: bool,
    /// The user's Allow covered it while it waited (`allow`).
    pub approved: bool,
    /// Short structured purpose declared by the agent (<= 40 chars, #412).
    pub purpose: Option<String>,
    /// Expected duration in seconds declared by the agent (#412).
    pub expect_secs: Option<u64>,
    /// Peer label this request explicitly deferred behind (`after: <peer>`, #412).
    pub deferred_after: Option<String>,
    /// Whether anything of it was sent before it ended. None until it ends,
    /// and when its run can't tell.
    pub sent: Option<bool>,
    /// A call read how it ended (`Queue::read_front`), for a front request.
    pub read: bool,
}

/// Compact read-only queue summary item exposed to every session (`queue: [...]`, #412).
/// `s` is always elapsed seconds waiting/running; `expect_s` is the optional
/// agent-declared expected duration (`expectS` in JSON).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueEntry {
    pub id: RequestId,
    pub peer: String,
    pub purpose: Option<String>,
    pub s: u64,
    pub expect_s: Option<u64>,
    pub state: &'static str,
}

impl QueueEntry {
    pub fn to_json(&self) -> serde_json::Value {
        let mut obj = serde_json::Map::new();
        obj.insert("peer".into(), serde_json::json!(self.peer));
        if let Some(purpose) = &self.purpose {
            obj.insert("purpose".into(), serde_json::json!(purpose));
        }
        obj.insert("s".into(), serde_json::json!(self.s));
        if let Some(expect_s) = self.expect_s {
            obj.insert("expectS".into(), serde_json::json!(expect_s));
        }
        obj.insert("state".into(), serde_json::json!(self.state));
        serde_json::Value::Object(obj)
    }
}

/// Milliseconds on the clock the queue is given as `now`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Times {
    pub asked: u64,
    pub allowed: Option<u64>,
    pub started: Option<u64>,
    pub ended: Option<u64>,
}

impl Times {
    /// How long the request waited for the user's approval.
    pub fn approval_ms(&self) -> Option<u64> {
        Some(self.allowed?.saturating_sub(self.asked))
    }

    /// How long it waited for its turn once allowed, the user's hand
    /// resting before the first loan included.
    pub fn turn_ms(&self) -> Option<u64> {
        Some(self.started?.saturating_sub(self.allowed?))
    }

    /// How long its loan ran, the executor's own time.
    pub fn run_ms(&self) -> Option<u64> {
        Some(self.ended?.saturating_sub(self.started?))
    }

    /// From the ask to the loan's end, or to `now` while it hasn't ended.
    pub fn elapsed_ms(&self, now: u64) -> u64 {
        self.ended.unwrap_or(now).saturating_sub(self.asked)
    }
}

/// Who opened a grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opened {
    /// The user, with Allow.
    User,
    /// The Autonomy Mode, with no card (ADR 0025).
    Mode(Mode),
}

#[derive(Clone, Debug)]
pub struct Grant {
    pub id: u64,
    pub since_ms: u64,
    pub idle_since_ms: Option<u64>,
    pub opened: Opened,
    /// An armed hold runs for it: the mode opened it. Allow makes the
    /// grant the user's but leaves this set, so cleanup still ends the
    /// hold (ADR 0025).
    pub armed: bool,
    /// A loan ran in it: only then may cleanup put the pointer and front
    /// app back. A grant that ends before any loan, as one the mode opened
    /// whose Red Glow didn't show, moved nothing (#342).
    pub loaned: bool,
    /// A pop-up a real click opened keeps the grant open (ADR 0028).
    pub popup: Option<PopupHold>,
    /// When opened from a single display's "Let the agent continue" hands line,
    /// restricts execution and admission strictly to that display's non-protected
    /// participants.
    scoped_display: Option<DisplayId>,
    participants: BTreeSet<Owner>,
    done: BTreeSet<Owner>,
}

/// A grant held open for a pop-up one of its real clicks opened, so the
/// agent's app stays in front until the agent has acted in the pop-up
/// (`popup_hold`, ADR 0028).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PopupHold {
    /// The click's request: tells this hold from the next one.
    pub request: RequestId,
    pub owner: Owner,
    /// The pop-up's window.
    pub window: u32,
    /// The grant ends then at the latest: the cap after the click, or
    /// after the session's last typing (`popup_hold::renewed`).
    pub until_ms: u64,
    /// When the click that began the hold ran: the hold ends
    /// `POPUP_HOLD_MAX_MS` after it at the latest.
    pub began_ms: u64,
    /// The session typed under the hold: the app may have drawn its
    /// results in a new pop-up (`popup_hold::follows`).
    pub typed: bool,
    /// The holding session's next loan on that display, while it runs: the
    /// hold stays through it, and what the loan did decides whether it
    /// goes on (`Queue::finish`).
    pub next: Option<RequestId>,
    /// The hold is over while a loan still runs. The grant ends with that
    /// loan, before any other starts: nothing of another session runs in
    /// a grant that was held until the user's front app is back.
    over: bool,
}

impl Grant {
    /// The user's approval covers this owner's requests: it was waiting
    /// outside a Takeover at approval, or arrived during the grant (and stays
    /// within `scoped_display` when opened via `allow_hands`).
    pub fn admits(&self, owner: &Owner) -> bool {
        self.scoped_display.is_none_or(|d| owner.display == d) && self.participants.contains(owner)
    }
}

/// Kept until the platform has finished restoration or user-revocation
/// cleanup. A subsequent user touch changes restore to false. `restore`
/// is never set for a grant in which no loan ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrantEnd {
    pub id: u64,
    pub restore: bool,
    pub loaned: bool,
    pub opened: Opened,
    /// The grant's armed hold must end with it.
    pub armed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnqueueError {
    Full,
    /// This session holds `MAX_SESSION_REQUESTS` records; done releases them.
    SessionFull,
    Invalid,
    Closed,
}

/// An `input_queue` call, checked before anything changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Request,
    Wait(RequestId),
    Status(Option<RequestId>),
    Withdraw(RequestId),
    Defer(RequestId),
    Done,
}

impl Action {
    pub fn parse(name: &str, request: Option<RequestId>) -> Result<Self, &'static str> {
        match (name, request) {
            ("request", _) => Ok(Self::Request),
            ("wait", Some(id)) => Ok(Self::Wait(id)),
            ("status", id) => Ok(Self::Status(id)),
            ("withdraw", Some(id)) => Ok(Self::Withdraw(id)),
            ("defer", Some(id)) => Ok(Self::Defer(id)),
            ("wait" | "withdraw" | "defer", None) => {
                Err("wait, withdraw and defer need a request id")
            }
            // done forgets the session's results: a request id with it
            // would name a request that is gone once done has succeeded.
            ("done", None) => Ok(Self::Done),
            ("done", Some(_)) => Err(
                "done covers all of this session's requests and clears their results; call it without a request id",
            ),
            _ => Err("action is request, wait, status, withdraw, defer or done"),
        }
    }
}

#[derive(Default, Debug)]
pub struct Queue {
    next: RequestId,
    approval: u64,
    next_owner: u64,
    owners: BTreeMap<DisplayId, Owner>,
    closed: BTreeSet<u64>,
    pending_end: Option<GrantEnd>,
    requests: BTreeMap<RequestId, Request>,
    waiting: VecDeque<RequestId>,
    active: Option<RequestId>,
    grant: Option<Grant>,
    takeovers: BTreeSet<DisplayId>,
}

#[cfg(test)]
mod tests;
