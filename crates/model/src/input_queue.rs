//! The user's real input is shared by every Agent Session. A grant admits
//! new requests too; a loan runs one complete operation at a time.
//! The platform must acknowledge release of a cancelled loan before another
//! loan can begin. Time here is monotonic milliseconds supplied by the caller.

use crate::autonomy::Mode;
use crate::model::DisplayId;
use crate::popup_hold::{self, Held, Input, Next};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub const IDLE_MS: u64 = 30_000;
pub const MAX_REQUESTS: usize = 256;
/// One Agent Session's share of MAX_REQUESTS, kept results included, so a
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
    pub fn same_session(&self, other: &Owner) -> bool {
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
    /// Whether any of the agent's calls waits to perform it now.
    pub fn attached(&self) -> bool {
        self.waiters > 0
    }
}

impl Status {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Stopped(_) | Self::Completed | Self::Declined)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
    /// still waits (#342).
    pub waiters: u32,
    /// When, by the queue's clock, the agent asked, the user's approval
    /// came to cover it, its loan started, and its loan ended, so the agent
    /// can tell the user's time from the executor's.
    pub times: Times,
    /// An action refused only because the user's window of the target app
    /// has focus (`enqueue_front`). It needs no grant and never takes the
    /// user's pointer: it runs through the background route once that app
    /// is no longer in front, while the agent's call waits.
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
    /// This session holds MAX_SESSION_REQUESTS records; done releases them.
    SessionFull,
    Invalid,
    Closed,
}

/// An input_queue call, checked before anything changes.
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

impl Queue {
    /// Called only by authoritative display creation, never by an input
    /// request. A reused physical display gets a fresh lifetime identity.
    pub fn register(
        &mut self,
        session: String,
        connection: u64,
        display: DisplayId,
    ) -> Option<Owner> {
        if self.closed.contains(&connection) || self.next_owner == u64::MAX {
            return None;
        }
        if let Some(owner) = self.owners.get(&display) {
            return (owner.connection == connection && owner.session == session)
                .then(|| owner.clone());
        }
        self.next_owner += 1;
        let owner = Owner {
            session,
            connection,
            display,
            generation: self.next_owner,
        };
        self.owners.insert(display, owner.clone());
        Some(owner)
    }

    /// Rebind a live display's queue owner to `connection` when the same
    /// `session` re-attaches from another connection (e.g. a second MCP
    /// connection reusing the same User Display). Returns `None` if
    /// `connection` is closed or another session owns `display`.
    pub fn rebind_owner(
        &mut self,
        session: &str,
        connection: u64,
        display: DisplayId,
        now: u64,
    ) -> Option<Owner> {
        if self.closed.contains(&connection) || self.next_owner == u64::MAX {
            return None;
        }
        if let Some(existing) = self.owners.get(&display) {
            if existing.session != session {
                return None;
            }
            if existing.connection == connection {
                return Some(existing.clone());
            }
            self.next_owner += 1;
            let old_gen = existing.generation;
            let owner = Owner {
                session: session.to_string(),
                connection,
                display,
                generation: self.next_owner,
            };
            self.owners.insert(display, owner.clone());
            self.remove_owners(
                |o| o.display == display && o.generation == old_gen,
                Stop::Disconnected,
                now,
            );
            return Some(owner);
        }
        self.register(session.to_string(), connection, display)
    }

    pub fn pending_end(&self) -> Option<GrantEnd> {
        self.pending_end
    }

    /// Called after held-input cleanup and any normal restoration. Until
    /// then a second grant cannot overwrite the saved physical state.
    pub fn acknowledge_end(&mut self, id: u64) -> bool {
        if self.active.is_some() || !self.pending_end.is_some_and(|end| end.id == id) {
            return false;
        }
        self.pending_end = None;
        true
    }

    /// A card carries this revision so its delayed answer cannot approve
    /// again after a revocation or decline.
    pub fn approval(&self) -> u64 {
        self.approval
    }

    pub fn grant(&self) -> Option<&Grant> {
        self.grant.as_ref()
    }

    pub fn request(&self, id: RequestId) -> Option<&Request> {
        self.requests.get(&id)
    }

    pub fn active(&self) -> Option<&Request> {
        self.active.and_then(|id| self.request(id))
    }

    pub fn waiting(&self) -> impl Iterator<Item = &Request> {
        self.waiting.iter().filter_map(|id| self.request(*id))
    }

    /// Every request not yet forgotten, terminal ones included.
    pub fn requests(&self) -> impl Iterator<Item = &Request> {
        self.requests.values()
    }

    /// The request a retry of `operation` by `owner` joins: the latest one
    /// of that kind (`front`) with the same operation, waiting, running or
    /// ended and not yet read, unless a newer action replaced it or the
    /// agent withdrew it. A retry after input_pending then waits on it, or
    /// reads what came of it, and never sends the action a second time.
    pub fn retry_of(&self, owner: &Owner, operation: &str, front: bool) -> Option<RequestId> {
        self.requests
            .values()
            .rev()
            .find(|r| &r.owner == owner && r.operation == operation && r.front == front)
            .filter(|r| !matches!(r.status, Status::Stopped(Stop::Replaced | Stop::Withdrawn)))
            .map(|r| r.id)
    }

    pub fn owner(&self, display: DisplayId) -> Option<&Owner> {
        self.owners.get(&display)
    }

    /// The owning session cancels its own request. A queued one stops at
    /// once; a running one keeps its loan until the platform releases held
    /// input and calls finish. Other sessions' grant share is untouched.
    pub fn withdraw(&mut self, id: RequestId, owner: &Owner, now: u64) -> bool {
        let Some(r) = self.requests.get_mut(&id) else {
            return false;
        };
        if r.owner != *owner {
            return false;
        }
        match r.status {
            Status::Queued => {
                let was_ask_only = r.ask_only;
                r.status = Status::Stopped(Stop::Withdrawn);
                r.times.ended = Some(now);
                if r.front {
                    return true;
                }
                self.waiting.retain(|queued| *queued != id);
                if self.grant.is_none() || (self.mode_grant().is_some() && was_ask_only) {
                    self.approval = self.approval.saturating_add(1);
                }
            }
            Status::Running if self.active == Some(id) => {
                r.status = Status::Stopping(Stop::Withdrawn);
            }
            _ => return false,
        }
        self.refresh_idle(now);
        self.tick(now);
        true
    }

    /// Attach or update structured negotiation intent (`purpose` <= 40 chars,
    /// `expect_secs`) on an existing request owned by `owner` (#412).
    pub fn set_intent(
        &mut self,
        id: RequestId,
        owner: &Owner,
        purpose: Option<&str>,
        expect_secs: Option<u64>,
    ) -> bool {
        let Some(r) = self.requests.get_mut(&id) else {
            return false;
        };
        if r.owner != *owner {
            return false;
        }
        if let Some(clean) = purpose.and_then(crate::window_turn::clean_purpose) {
            r.purpose = Some(clean);
        }
        if let Some(secs) = expect_secs.and_then(crate::window_turn::clean_expect_secs) {
            r.expect_secs = Some(secs);
        }
        true
    }

    /// Move a queued request owned by `owner` behind all currently queued
    /// requests matching `peer_matches` (`after: <peer>`, #412). Returns `true`
    /// if a matching peer was found and the request is now ordered after it.
    pub fn defer_after(
        &mut self,
        id: RequestId,
        owner: &Owner,
        after_peer: String,
        peer_matches: impl Fn(&Owner) -> bool,
    ) -> bool {
        let Some(r) = self.requests.get(&id) else {
            return false;
        };
        if r.owner != *owner || r.status != Status::Queued || r.front {
            return false;
        }
        let Some(my_pos) = self.waiting.iter().position(|&q| q == id) else {
            return false;
        };
        let last_target = self
            .waiting
            .iter()
            .enumerate()
            .rev()
            .find(|&(_, &q)| {
                q != id
                    && self
                        .requests
                        .get(&q)
                        .is_some_and(|other| peer_matches(&other.owner))
            })
            .map(|(idx, _)| idx);
        let Some(target_pos) = last_target else {
            return false;
        };
        if my_pos < target_pos {
            self.waiting.remove(my_pos);
            // After removing `my_pos`, `target_pos` shifted left by 1, so
            // inserting at `target_pos` places `id` immediately after it.
            self.waiting.insert(target_pos, id);
            if self.approval != u64::MAX {
                self.approval = self.approval.saturating_add(1);
            }
        }
        if let Some(r) = self.requests.get_mut(&id) {
            r.deferred_after = Some(after_peer);
        }
        true
    }

    /// Compact shared read-only view of every running and queued real-input
    /// request across all sessions (`queue: [{peer, purpose?, s, expectS?, state}]`, #412).
    pub fn entries(&self, now: u64, peer_of: impl Fn(&Owner) -> String) -> Vec<QueueEntry> {
        let mut out = Vec::new();
        if let Some(active_id) = self.active
            && let Some(r) = self.requests.get(&active_id)
        {
            out.push(QueueEntry {
                id: r.id,
                peer: peer_of(&r.owner),
                purpose: r.purpose.clone(),
                s: r.times.elapsed_ms(now) / 1000,
                expect_s: r.expect_secs,
                state: "running",
            });
        }
        // Running front requests execute outside the single pointer-grant slot
        // (`self.active`), so include them alongside `self.active` as `running`.
        let mut front_running: Vec<&Request> = self
            .requests
            .values()
            .filter(|r| r.status == Status::Running && r.front && Some(r.id) != self.active)
            .collect();
        front_running.sort_by_key(|r| r.id);
        for r in front_running {
            out.push(QueueEntry {
                id: r.id,
                peer: peer_of(&r.owner),
                purpose: r.purpose.clone(),
                s: r.times.elapsed_ms(now) / 1000,
                expect_s: r.expect_secs,
                state: "running",
            });
        }
        for &id in &self.waiting {
            if let Some(r) = self.requests.get(&id) {
                let state = if r.deferred_after.is_some() {
                    "deferred"
                } else {
                    "waiting"
                };
                out.push(QueueEntry {
                    id: r.id,
                    peer: peer_of(&r.owner),
                    purpose: r.purpose.clone(),
                    s: r.times.elapsed_ms(now) / 1000,
                    expect_s: r.expect_secs,
                    state,
                });
            }
        }
        // Front-blocked requests bypass the pointer-grant FIFO (`waiting`)
        // because they run in the background once the user's window blurs,
        // but they are still queued in the Input Queue and belong in the
        // shared read-only summary.
        let mut front_queued: Vec<&Request> = self
            .requests
            .values()
            .filter(|r| r.status == Status::Queued && r.front && Some(r.id) != self.active)
            .collect();
        front_queued.sort_by_key(|r| r.id);
        for r in front_queued {
            out.push(QueueEntry {
                id: r.id,
                peer: peer_of(&r.owner),
                purpose: r.purpose.clone(),
                s: r.times.elapsed_ms(now) / 1000,
                expect_s: r.expect_secs,
                state: "waiting_for_app",
            });
        }
        out
    }

    /// A retry returns the newest request with the same token, including a
    /// declined or completed result, so a decline is never silently
    /// reapproved. The one exception: a token whose newest request the same
    /// session replaced or withdrew starts a fresh request. The old one keeps
    /// its stopped result for any call still waiting on its id. The
    /// platform forgets requests only after delivery.
    pub fn enqueue(
        &mut self,
        owner: Owner,
        operation: String,
        reason: String,
        now: u64,
    ) -> Result<RequestId, EnqueueError> {
        self.insert(owner, operation, reason, now, false, true, false, false)
    }

    /// As `enqueue`, for a request only the user's own Allow on its card
    /// may cover (`Request::each`): it never joins an open grant, and a
    /// grant the mode opens never runs it.
    pub fn enqueue_each(
        &mut self,
        owner: Owner,
        operation: String,
        reason: String,
        now: u64,
    ) -> Result<RequestId, EnqueueError> {
        self.insert(owner, operation, reason, now, false, true, true, true)
    }

    /// As `enqueue`, for a target that belongs to a Protected App when
    /// `ask_only`: a grant the mode opened does not admit it.
    pub fn enqueue_for(
        &mut self,
        owner: Owner,
        operation: String,
        reason: String,
        ask_only: bool,
        now: u64,
    ) -> Result<RequestId, EnqueueError> {
        self.insert(owner, operation, reason, now, false, true, ask_only, false)
    }

    /// Queue an action that only the user's front app blocks: their window
    /// of the target's app has focus, so posting it would reach their
    /// window or take its focus. It waits outside the grant's FIFO, and
    /// `start_front` runs it once the app is no longer in front. A newer
    /// action of the same owner replaces it, as for loans.
    pub fn enqueue_front(
        &mut self,
        owner: Owner,
        operation: String,
        reason: String,
        now: u64,
    ) -> Result<RequestId, EnqueueError> {
        self.insert(owner, operation, reason, now, true, true, false, false)
    }

    /// As `enqueue_front`, beside the owner's other requests rather than
    /// in their place: a preview of the waiting line next to a preview
    /// approval request, as another session's would be (`debugShow`).
    pub fn enqueue_front_beside(
        &mut self,
        owner: Owner,
        operation: String,
        reason: String,
        now: u64,
    ) -> Result<RequestId, EnqueueError> {
        self.insert(owner, operation, reason, now, true, false, false, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert(
        &mut self,
        owner: Owner,
        operation: String,
        reason: String,
        now: u64,
        front: bool,
        replaces: bool,
        ask_only: bool,
        each: bool,
    ) -> Result<RequestId, EnqueueError> {
        if self.owners.get(&owner.display) != Some(&owner) {
            return Err(EnqueueError::Closed);
        }
        if let Some(id) = self.retry_of(&owner, &operation, front) {
            // Expire first: a retry at or after the idle deadline must not
            // make the old grant busy again.
            self.tick(now);
            let mode_grant = self.mode_grant().is_some();
            if let Some(r) = self.requests.get_mut(&id) {
                r.waiters += 1;
                // Never weaken protection on retry: attaching a protected or
                // per-request `each` plan to an earlier unprotected/planless
                // request upgrades its flags, invalidates stale approval state,
                // and updates the shown reason.
                if r.status == Status::Queued {
                    let upgraded = (ask_only && !r.ask_only) || (each && !r.each);
                    if ask_only {
                        r.ask_only = true;
                    }
                    if each && !r.each {
                        r.each = true;
                        r.approved = false;
                    }
                    if upgraded {
                        if !reason.trim().is_empty() {
                            r.reason = reason;
                        }
                        self.approval = self.approval.saturating_add(1);
                    }
                    if (r.each && !r.approved) || (r.ask_only && mode_grant) {
                        r.times.allowed = None;
                    }
                }
            }
            self.refresh_idle(now);
            return Ok(id);
        }
        if operation.trim().is_empty() || reason.trim().is_empty() {
            return Err(EnqueueError::Invalid);
        }
        // Expire before admitting a late arrival to an old grant.
        self.tick(now);
        // The session's own cap first, so the session that fills it is told
        // what to clear.
        // A front request that ended keeps nothing a caller still needs
        // to read, beyond a withdraw's answer: it doesn't count.
        let counts = |r: &&Request| !(r.front && r.status.terminal());
        let held = self
            .requests
            .values()
            .filter(counts)
            .filter(|r| r.owner.connection == owner.connection)
            .count();
        if held >= MAX_SESSION_REQUESTS {
            return Err(EnqueueError::SessionFull);
        }
        if self.requests.values().filter(counts).count() >= MAX_REQUESTS || self.next == u64::MAX {
            return Err(EnqueueError::Full);
        }
        self.next += 1;
        let id = self.next;
        // An agent waits on one action at a time: an older queued action
        // of the same session would otherwise run later, out of context.
        let mut replaced_any = false;
        let requests = &mut self.requests;
        self.waiting.retain(|queued| {
            let Some(r) = requests.get_mut(queued) else {
                return false;
            };
            if r.owner == owner && replaces {
                r.status = Status::Stopped(Stop::Replaced);
                r.times.ended = Some(now);
                replaced_any = true;
                false
            } else {
                true
            }
        });
        if replaces {
            self.drop_fronts(&owner);
        }
        if front {
            self.requests.insert(
                id,
                Request {
                    id,
                    owner,
                    operation,
                    reason,
                    status: Status::Queued,
                    waiters: 1,
                    times: Times {
                        asked: now,
                        ..Times::default()
                    },
                    front: true,
                    ask_only: false,
                    each: false,
                    approved: false,
                    purpose: None,
                    expect_secs: None,
                    deferred_after: None,
                },
            );
            return Ok(id);
        }
        let mut allowed = None;
        if !self.takeovers.contains(&owner.display)
            && let Some(grant) = self.grant.as_mut()
            && grant.scoped_display.is_none_or(|d| d == owner.display)
            && (grant.scoped_display.is_none() || !ask_only)
            && (grant.opened == Opened::User || !ask_only)
            && !each
        {
            grant.participants.insert(owner.clone());
            grant.done.remove(&owner);
            allowed = Some(now);
        }
        self.requests.insert(
            id,
            Request {
                id,
                owner,
                operation,
                reason,
                status: Status::Queued,
                waiters: 1,
                times: Times {
                    asked: now,
                    allowed,
                    ..Times::default()
                },
                front: false,
                ask_only,
                each,
                approved: false,
                purpose: None,
                expect_secs: None,
                deferred_after: None,
            },
        );
        self.waiting.push_back(id);
        // Invalidate any rendered card's approval token whenever the waiting
        // queue changes, so an in-flight Allow (e.g. awaiting `real_input::save`)
        // cannot approve a request that was absent from the card the user clicked.
        if self.approval != u64::MAX {
            self.approval = self.approval.saturating_add(1);
        }
        self.refresh_idle(now);
        Ok(id)
    }

    /// Only the user's approval calls this. Cleanup of an interrupted loan
    /// must finish first, even if the user immediately approves again.
    /// Allow while a grant the mode opened is open makes it the user's,
    /// and admits every waiting owner.
    pub fn allow(&mut self, approval: u64, now: u64) -> bool {
        self.allow_inner(approval, now, |_| true, false)
    }

    /// Like [`Queue::allow`], restricting mode-grant `ask_only` admission to
    /// requests passing `visible` and requiring at least one matching visible
    /// request beside a mode grant so a delayed Allow whose visible requests
    /// were withdrawn, hidden, or entered Takeover never silently converts the
    /// mode grant to `Opened::User` or drops its pop-up hold.
    pub fn allow_matching(
        &mut self,
        approval: u64,
        now: u64,
        visible: impl Fn(RequestId) -> bool,
    ) -> bool {
        self.allow_inner(approval, now, visible, true)
    }

    fn allow_inner(
        &mut self,
        approval: u64,
        now: u64,
        visible: impl Fn(RequestId) -> bool,
        require_mode_match: bool,
    ) -> bool {
        if approval == self.approval
            && self.approval != u64::MAX
            && self
                .grant
                .as_ref()
                .is_some_and(|g| matches!(g.opened, Opened::Mode(_)))
        {
            // Beside an open mode grant, the approval card only displays
            // uncovered visible `ask_only` requests: never mark hidden
            // non-`ask_only` or hidden lapsed requests approved.
            let waiting: Vec<(RequestId, Owner)> = self
                .waiting()
                .filter(|r| {
                    r.ask_only && visible(r.id) && !self.takeovers.contains(&r.owner.display)
                })
                .map(|r| (r.id, r.owner.clone()))
                .collect();
            if waiting.is_empty()
                && (require_mode_match
                    || self.waiting().any(|r| r.ask_only)
                    || !self
                        .waiting()
                        .any(|r| !self.takeovers.contains(&r.owner.display)))
            {
                return false;
            }
            for (id, _) in &waiting {
                if let Some(r) = self.requests.get_mut(id) {
                    r.times.allowed.get_or_insert(now);
                    r.approved = true;
                }
            }
            self.approval += 1;
            if let Some(grant) = self.grant.as_mut() {
                grant.opened = Opened::User;
                // The user's grant stays for its idle time anyway, and
                // runs everything it admits: nothing is held in it.
                grant.popup = None;
                grant
                    .participants
                    .extend(waiting.into_iter().map(|(_, o)| o));
            }
            self.refresh_idle(now);
            return true;
        }
        if approval != self.approval
            || self.approval == u64::MAX
            || self.grant.is_some()
            || self.pending_end.is_some()
            || self.active.is_some()
        {
            return false;
        }
        let waiting: Vec<(RequestId, Owner)> = self
            .waiting()
            .filter(|r| !self.takeovers.contains(&r.owner.display))
            .map(|r| (r.id, r.owner.clone()))
            .collect();
        if waiting.is_empty() {
            return false;
        }
        let mut participants = BTreeSet::new();
        for (id, owner) in waiting {
            if let Some(r) = self.requests.get_mut(&id) {
                r.times.allowed = Some(now);
                r.approved = true;
                participants.insert(owner);
            }
        }
        self.approval += 1;
        self.grant = Some(Grant {
            id: self.approval,
            since_ms: now,
            idle_since_ms: None,
            opened: Opened::User,
            armed: false,
            loaned: false,
            popup: None,
            scoped_display: None,
            participants,
            done: BTreeSet::new(),
        });
        true
    }

    /// "Let the agent continue" on `display`'s "Waiting for your mouse" line:
    /// opens a user grant ONLY for non-`each`, non-`ask_only` waiting requests
    /// (requiring `display` to have one ready), so clicking it on an Auto wait
    /// can never silently approve an unrelated Protected App request on
    /// another display.
    pub fn allow_hands(&mut self, display: DisplayId, approval: u64, now: u64) -> bool {
        if approval != self.approval
            || self.approval == u64::MAX
            || self.grant.is_some()
            || self.pending_end.is_some()
            || self.active.is_some()
        {
            return false;
        }
        let display_ready = self.waiting().any(|r| {
            r.owner.display == display
                && !self.takeovers.contains(&r.owner.display)
                && !r.each
                && !r.ask_only
        });
        if !display_ready {
            return false;
        }
        let participants: BTreeSet<Owner> = self
            .waiting()
            .filter(|r| {
                r.owner.display == display
                    && !self.takeovers.contains(&r.owner.display)
                    && !r.each
                    && !r.ask_only
            })
            .map(|r| r.owner.clone())
            .collect();
        for id in &self.waiting {
            if let Some(r) = self.requests.get_mut(id)
                && r.owner.display == display
                && !self.takeovers.contains(&r.owner.display)
                && !r.each
                && !r.ask_only
            {
                r.times.allowed = Some(now);
                r.approved = true;
            }
        }
        self.approval += 1;
        self.grant = Some(Grant {
            id: self.approval,
            since_ms: now,
            idle_since_ms: None,
            opened: Opened::User,
            armed: false,
            loaned: false,
            popup: None,
            scoped_display: Some(display),
            participants,
            done: BTreeSet::new(),
        });
        true
    }

    /// The Autonomy Mode opens a grant, with no card: as `allow`, with no
    /// approval number, admitting only owners with a waiting request that
    /// is not `ask_only`. It ends as soon as nothing waits or runs.
    pub fn open_by_mode(&mut self, mode: Mode, now: u64) -> bool {
        if mode == Mode::Ask
            || self.approval == u64::MAX
            || self.grant.is_some()
            || self.pending_end.is_some()
            || self.active.is_some()
        {
            return false;
        }
        let admitted: Vec<RequestId> = self
            .waiting()
            .filter(|r| self.runnable(r) && !r.ask_only)
            .map(|r| r.id)
            .collect();
        if admitted.is_empty() {
            return false;
        }
        let mut participants = BTreeSet::new();
        for id in &admitted {
            if let Some(r) = self.requests.get_mut(id) {
                r.times.allowed = Some(now);
                participants.insert(r.owner.clone());
            }
        }
        // A card still up for the batch can't approve it a second time.
        self.approval += 1;
        self.grant = Some(Grant {
            id: self.approval,
            since_ms: now,
            idle_since_ms: None,
            opened: Opened::Mode(mode),
            armed: true,
            loaned: false,
            popup: None,
            scoped_display: None,
            participants,
            done: BTreeSet::new(),
        });
        true
    }

    /// Whether the open grant is the mode's, and in which mode.
    pub fn mode_grant(&self) -> Option<Mode> {
        match self.grant.as_ref()?.opened {
            Opened::Mode(mode) => Some(mode),
            Opened::User => None,
        }
    }

    /// Waiting requests the open grant doesn't run: in a grant the mode
    /// opened, those for a Protected App, whose card shows beside it.
    pub fn outside_grant(&self) -> impl Iterator<Item = &Request> {
        let mode = self.mode_grant().is_some();
        self.waiting().filter(move |r| mode && r.ask_only)
    }

    /// FIFO among eligible requests. A Takeover cannot block other sessions.
    pub fn start(&mut self, now: u64) -> Option<RequestId> {
        self.tick(now);
        if self.grant.is_none() || self.active.is_some() {
            return None;
        }
        let index = self
            .waiting
            .iter()
            .position(|id| self.requests.get(id).is_some_and(|r| self.covered(r)))?;
        let id = self.waiting.remove(index)?;
        let r = self.requests.get_mut(&id)?;
        r.status = Status::Running;
        r.times.allowed.get_or_insert(now);
        r.times.started = Some(now);
        let grant = self.grant.as_mut()?;
        grant.participants.insert(r.owner.clone());
        grant.done.remove(&r.owner);
        grant.idle_since_ms = None;
        grant.loaned = true;
        // While a pop-up holds the grant, only its session's next loan on
        // that display starts (`covered`): that is the next input. The
        // hold stays through it, and what the loan did decides (`finish`).
        if let Some(hold) = grant.popup.as_mut() {
            hold.next = Some(id);
        }
        self.active = Some(id);
        Some(id)
    }

    /// The front request `id` runs now: its app is no longer in front.
    /// A call waits for it, or, once the call answered `input_pending`, the
    /// request's background run sends it, unless a newer action of the
    /// agent replaced it first. False when it can't: it isn't queued, or
    /// its display is in a Takeover.
    pub fn start_front(&mut self, id: RequestId, now: u64) -> bool {
        let paused = self
            .requests
            .get(&id)
            .is_some_and(|r| self.takeovers.contains(&r.owner.display));
        let Some(r) = self.requests.get_mut(&id) else {
            return false;
        };
        if !r.front || r.status != Status::Queued || paused {
            return false;
        }
        r.status = Status::Running;
        r.times.started = Some(now);
        true
    }

    /// The front request `id` ran (`sent`) or could not. One still queued
    /// can only fail: its run ended before sending, as when it lapsed or
    /// the window under its click changed.
    pub fn finish_front(&mut self, id: RequestId, sent: bool, now: u64) -> bool {
        let Some(r) = self.requests.get_mut(&id) else {
            return false;
        };
        let ends = match r.status {
            Status::Running => true,
            Status::Queued => !sent,
            _ => false,
        };
        if !r.front || !ends {
            return false;
        }
        r.status = if sent {
            Status::Completed
        } else {
            Status::Stopped(Stop::Failed)
        };
        r.times.ended = Some(now);
        true
    }

    /// The front request `id` started, but its app came back to the front
    /// before it sent anything: it waits again.
    pub fn requeue_front(&mut self, id: RequestId) -> bool {
        let Some(r) = self.requests.get_mut(&id) else {
            return false;
        };
        if !r.front || r.status != Status::Running {
            return false;
        }
        r.status = Status::Queued;
        r.times.started = None;
        true
    }

    /// `owner` acted on its display another way: what it queued earlier no
    /// longer applies, as when a newer action replaces it.
    pub fn replace_fronts(&mut self, owner: &Owner) {
        self.drop_fronts(owner);
    }

    /// Forget `owner`'s front requests still waiting, and those that ended:
    /// a newer action replaced them, and no call reads them any more.
    fn drop_fronts(&mut self, owner: &Owner) {
        self.requests.retain(|_, r| {
            !(r.front && r.owner == *owner && (r.status == Status::Queued || r.status.terminal()))
        });
    }

    /// Front requests still waiting for their app to leave the front.
    pub fn fronts(&self) -> impl Iterator<Item = &Request> {
        self.requests
            .values()
            .filter(|r| r.front && r.status == Status::Queued)
    }

    /// Whether `start` would hand out a loan now.
    pub fn ready(&self) -> bool {
        self.grant.is_some()
            && self.active.is_none()
            && self.pending_end.is_none()
            && self.waiting().any(|r| self.covered(r))
    }

    /// Checked before each real event, not just at the beginning of a drag.
    pub fn may_send(&self, id: RequestId, owner: &Owner) -> bool {
        self.grant.is_some()
            && self.owners.get(&owner.display) == Some(owner)
            && self.active == Some(id)
            && self.request(id).is_some_and(|r| {
                r.owner == *owner
                    && r.status == Status::Running
                    && !self.takeovers.contains(&owner.display)
            })
    }

    /// Called after the platform has released the operation's held inputs.
    /// Stale completions cannot release another session's loan. For a loan
    /// that sent something, whole or in part; `finish_unsent` for one that
    /// was refused first.
    pub fn finish(&mut self, id: RequestId, now: u64) -> bool {
        self.finish_as(id, Input::Sent, now)
    }

    /// As `finish`, for a loan that sent nothing: it was refused before
    /// its first event, as a click whose target changed. Call `fail`
    /// first, so the request reads stopped. A pop-up hold it ran under
    /// goes on (`popup_hold::after_next_input`).
    pub fn finish_unsent(&mut self, id: RequestId, now: u64) -> bool {
        self.finish_as(id, Input::Nothing, now)
    }

    fn finish_as(&mut self, id: RequestId, input: Input, now: u64) -> bool {
        if self.active != Some(id) {
            return false;
        }
        let Some(r) = self.requests.get_mut(&id) else {
            return false;
        };
        r.status = match r.status {
            Status::Stopping(why) => Status::Stopped(why),
            Status::Running => Status::Completed,
            _ => return false,
        };
        r.times.ended = Some(now);
        self.active = None;
        // The holding session's next loan is over, with no pop-up of its
        // own to hold for (`hold_popup` would have begun a new hold): what
        // it sent decides whether the hold goes on. Once over, the grant
        // ends in `tick`, whatever waits.
        if let Some(hold) = self.grant.as_mut().and_then(|g| g.popup.as_mut())
            && hold.next == Some(id)
        {
            hold.next = None;
            hold.over |= popup_hold::after_next_input(Next::Other, input, false) == Held::Ends;
        }
        self.refresh_idle(now);
        self.tick(now);
        true
    }

    /// The running real click `id` opened pop-up `window`: the grant stays
    /// open after the loan, until `until` at the latest, so the app stays
    /// in front for the agent's next action (ADR 0028). Call it before
    /// `finish`. False, and no hold, unless the mode opened the grant
    /// (`popup_hold::after_click`) and the click is still running: one the
    /// user stopped ends the grant. A click that ran under a hold, as its
    /// session's next input, begins a new one with the pop-up it opened.
    pub fn hold_popup(&mut self, id: RequestId, window: u32, until: u64) -> bool {
        if self.active != Some(id) || self.mode_grant().is_none() {
            return false;
        }
        let Some(r) = self
            .requests
            .get(&id)
            .filter(|r| r.status == Status::Running)
        else {
            return false;
        };
        let owner = r.owner.clone();
        if let Some(grant) = self.grant.as_mut() {
            grant.popup = Some(PopupHold {
                request: id,
                owner,
                window,
                until_ms: until,
                began_ms: until.saturating_sub(popup_hold::POPUP_HOLD_CAP_MS),
                typed: false,
                next: None,
                over: false,
            });
        }
        true
    }

    /// The pop-up that holds the grant open, if any. Not one whose hold is
    /// over and only waits for its loan to end.
    pub fn popup_hold(&self) -> Option<&PopupHold> {
        self.held().filter(|hold| !hold.over)
    }

    /// The grant's hold as it is, one that is over included: until the
    /// grant has ended, nothing of another session starts in it.
    fn held(&self) -> Option<&PopupHold> {
        self.grant.as_ref()?.popup.as_ref()
    }

    /// The hold that real click `request` began is over: the pop-up
    /// closed, or the session is done. The grant ends with it, as it would
    /// have after the click, and the user's front app comes back before
    /// anything else runs: what other sessions have waiting gets a new
    /// grant. While a loan still runs, the click itself or the session's
    /// next, the grant ends with that loan, unless it opens a pop-up of
    /// its own (`hold_popup`). False for another hold, as one the next
    /// real click began in the meantime.
    pub fn release_popup(&mut self, request: RequestId, now: u64) -> bool {
        if self.popup_hold().map(|hold| hold.request) != Some(request) {
            return false;
        }
        self.end_hold();
        self.tick(now);
        true
    }

    /// The holding session's next input on the held display, one that
    /// took no loan, is over: it was `next`, it sent `input`, and a pop-up
    /// of the held app was still open after it or not (`open_after`). The
    /// hold that real click `request` began ends or goes on by it
    /// (`popup_hold::after_next_input`). Typing that keeps it renews its
    /// cap (`popup_hold::renewed`). Whether it ended.
    pub fn next_input(
        &mut self,
        request: RequestId,
        next: Next,
        input: Input,
        open_after: bool,
        now: u64,
    ) -> bool {
        if self.popup_hold().map(|hold| hold.request) != Some(request) {
            return false;
        }
        match popup_hold::after_next_input(next, input, open_after) {
            Held::Ends => self.release_popup(request, now),
            Held::Stays => {
                if input == Input::Sent
                    && let Some(hold) = self.grant.as_mut().and_then(|g| g.popup.as_mut())
                {
                    hold.typed = true;
                    hold.until_ms = popup_hold::renewed(hold.began_ms, now);
                }
                false
            }
        }
    }

    /// The pop-up the hold of real click `request` is for left the
    /// screen, and `successor` is another pop-up of its app on the display,
    /// if any. After typing the hold follows it, since the app may have
    /// drawn its results for the new text there (`popup_hold::follows`);
    /// otherwise the hold ends (`release_popup`). Whether it ended.
    pub fn popup_gone(&mut self, request: RequestId, successor: Option<u32>, now: u64) -> bool {
        let Some(hold) = self
            .grant
            .as_mut()
            .and_then(|g| g.popup.as_mut())
            .filter(|hold| hold.request == request && !hold.over)
        else {
            return false;
        };
        if let Some(window) = popup_hold::follows(hold.window, hold.typed, successor) {
            hold.window = window;
            return false;
        }
        self.release_popup(request, now)
    }

    /// The hold is over. The grant ends with it in the next `tick`, or
    /// once the loan that still runs is over, and until then nothing new
    /// starts in it (`covered`).
    fn end_hold(&mut self) {
        if let Some(hold) = self.grant.as_mut().and_then(|g| g.popup.as_mut()) {
            hold.over = true;
        }
    }

    /// Physical input revokes the whole grant but leaves the other requests
    /// queued for a new approval. The platform must not restore the pointer
    /// or front app after this user-initiated revocation of a grant the
    /// user opened. One the Autonomy Mode opened restores: the user never
    /// gave them up (ADR 0025).
    pub fn user_input(&mut self) {
        self.approval = self.approval.saturating_add(1);
        self.end_grant(false);
        if let Some(end) = self.pending_end.as_mut() {
            end.restore = end.loaned && matches!(end.opened, Opened::Mode(_));
        }
        self.stop_active(Stop::User);
    }

    /// Stop in Auto or YOLO: the chord, the Input Bar's or the menu's. Ends
    /// any grant, and restores.
    pub fn stop(&mut self) {
        self.approval = self.approval.saturating_add(1);
        self.end_grant(true);
        if let Some(end) = self.pending_end.as_mut() {
            end.restore = end.loaned;
        }
        self.stop_active(Stop::User);
    }

    /// Not Now declines the waiting batch; it is not a timeout.
    pub fn decline(&mut self, approval: u64, now: u64) {
        self.decline_matching(approval, now, |_| true);
    }

    /// Like [`Queue::decline`], restricting mode-grant `ask_only` decline to
    /// requests visible on the approval card.
    pub fn decline_matching(
        &mut self,
        approval: u64,
        now: u64,
        visible: impl Fn(RequestId) -> bool,
    ) {
        if approval == self.approval && self.mode_grant().is_some() {
            // Beside a grant the mode opened, the card asks only for the
            // visible requests it doesn't cover.
            self.approval = self.approval.saturating_add(1);
            let requests = &mut self.requests;
            self.waiting.retain(|id| {
                let Some(r) = requests.get_mut(id) else {
                    return false;
                };
                if r.ask_only && visible(r.id) {
                    r.status = Status::Declined;
                    r.times.ended = Some(now);
                    false
                } else {
                    true
                }
            });
            return;
        }
        if approval != self.approval || self.grant.is_some() {
            return;
        }
        self.approval = self.approval.saturating_add(1);
        for id in self.waiting.drain(..) {
            if let Some(r) = self.requests.get_mut(&id) {
                r.status = Status::Declined;
                r.times.ended = Some(now);
            }
        }
    }

    /// The session declares itself done, for every display it has: a
    /// session with two displays is done with both (ADR 0016).
    pub fn done(&mut self, owner: &Owner, now: u64) {
        if let Some(grant) = self.grant.as_mut() {
            let mine: Vec<Owner> = grant
                .participants
                .iter()
                .filter(|p| p.same_session(owner))
                .cloned()
                .collect();
            grant.done.extend(mine);
        }
        self.tick(now);
    }

    pub fn takeover(&mut self, display: DisplayId, user: bool, now: u64) {
        if user {
            let had_visible = self.waiting().any(|r| {
                r.owner.display == display
                    && (self.grant.is_none() || (self.mode_grant().is_some() && r.ask_only))
            });
            self.takeovers.insert(display);
            if had_visible {
                self.approval = self.approval.saturating_add(1);
            }
            if self.active().is_some_and(|r| r.owner.display == display) {
                self.stop_active(Stop::Takeover);
            }
            // The user has the display: nothing is held for the agent.
            if self
                .held()
                .is_some_and(|hold| hold.owner.display == display)
            {
                self.end_hold();
            }
        } else {
            // Resuming after the idle deadline doesn't revive the grant.
            self.tick(now);
            self.takeovers.remove(&display);
        }
        self.refresh_idle(now);
        self.tick(now);
    }

    pub fn disconnect(&mut self, connection: u64, now: u64) {
        self.closed.insert(connection);
        self.owners
            .retain(|_, owner| owner.connection != connection);
        self.remove_owners(
            |owner| owner.connection == connection,
            Stop::Disconnected,
            now,
        );
    }

    pub fn end_display(&mut self, display: DisplayId, now: u64) {
        self.owners.remove(&display);
        self.remove_owners(|owner| owner.display == display, Stop::DisplayEnded, now);
        self.takeovers.remove(&display);
    }

    /// Returns true when this call ends the grant normally. The durable
    /// pending_end carries the restoration obligation even when another
    /// queue method called tick internally.
    pub fn tick(&mut self, now: u64) -> bool {
        // A pop-up a real click opened holds the grant, its cap at most
        // (ADR 0028). At the cap, and once the hold is over another way,
        // the grant ends whatever waits, so the user's front app is back
        // before anything else runs.
        let capped = self.active.is_none()
            && self
                .held()
                .is_some_and(|hold| hold.over || now >= hold.until_ms);
        if capped {
            self.end_grant(true);
            return true;
        }
        self.refresh_idle(now);
        let expired = self.grant.as_ref().is_some_and(|grant| {
            // A loan's own `done` ends nothing while the grant is held.
            grant.popup.is_none()
                && grant.idle_since_ms.is_some_and(|idle| {
                    // A grant the mode opened has no idle grace: reopening
                    // costs the user nothing.
                    matches!(grant.opened, Opened::Mode(_))
                        || now.saturating_sub(idle) >= IDLE_MS
                        || grant.participants.is_subset(&grant.done)
                })
        });
        if expired {
            self.end_grant(true);
        }
        expired
    }

    pub fn forget(&mut self, id: RequestId) -> bool {
        if !self.request(id).is_some_and(|r| r.status.terminal()) {
            return false;
        }
        self.requests.remove(&id);
        true
    }

    fn end_grant(&mut self, restore: bool) {
        if let Some(grant) = self.grant.take() {
            // Clear per-grant approval on any still-queued `ask_only` or
            // `each` requests so a lapsed Protected App approval can never
            // carry over when a later grant upgrades to `Opened::User`.
            for id in &self.waiting {
                if let Some(r) = self.requests.get_mut(id)
                    && r.status == Status::Queued
                    && (r.ask_only || r.each)
                {
                    r.approved = false;
                }
            }
            self.pending_end = Some(GrantEnd {
                id: grant.id,
                restore: restore && grant.loaned,
                loaned: grant.loaned,
                opened: grant.opened,
                armed: grant.armed,
            });
        }
    }

    /// The call that asked for it is waiting, and its display is not in
    /// a Takeover.
    pub fn runnable(&self, r: &Request) -> bool {
        r.status == Status::Queued && r.attached() && !self.takeovers.contains(&r.owner.display)
    }

    /// Runnable, and the open grant covers it: a grant the mode opened
    /// never runs a request for a Protected App, and one held for a pop-up
    /// runs only what its session asks next on that display. Another
    /// session's loan, or one on another display, would move the pointer
    /// and bring another app forward, and close the pop-up: it waits for
    /// the hold to end and the front to be put back (ADR 0028).
    fn covered(&self, r: &Request) -> bool {
        self.runnable(r)
            && self.kind_covered(r)
            && self.grant.as_ref().is_none_or(|g| {
                g.scoped_display
                    .is_none_or(|d| r.owner.display == d && g.admits(&r.owner))
            })
            && self
                .held()
                .is_none_or(|hold| !hold.over && hold.owner == r.owner)
    }

    /// The open grant covers this request: its owner takes part in the
    /// grant, an `each` request has the user's own Allow, and a grant the
    /// mode opened never covers a Protected App's request. What the card,
    /// the agent's state and the approved set all go by.
    pub fn grant_covers(&self, r: &Request) -> bool {
        self.grant.as_ref().is_some_and(|g| g.admits(&r.owner)) && self.kind_covered(r)
    }

    fn kind_covered(&self, r: &Request) -> bool {
        if self
            .grant
            .as_ref()
            .is_some_and(|g| g.scoped_display.is_some())
            && (r.each || r.ask_only)
        {
            return false;
        }
        (!r.each || r.approved) && (!r.ask_only || (r.approved && self.mode_grant().is_none()))
    }

    /// One more of the agent's calls waits for it.
    pub fn attach(&mut self, id: RequestId, now: u64) {
        if let Some(r) = self.requests.get_mut(&id)
            && r.status == Status::Queued
        {
            r.waiters += 1;
        }
        self.refresh_idle(now);
    }

    /// The running loan could not be carried out. `finish` then reports it
    /// stopped, not completed.
    pub fn fail(&mut self, id: RequestId) {
        if self.active == Some(id) {
            self.stop_active(Stop::Failed);
        }
    }

    /// One of the agent's calls stopped waiting; the request keeps its
    /// place, and is detached once the last waiting call leaves.
    pub fn detach(&mut self, id: RequestId, now: u64) {
        if let Some(r) = self.requests.get_mut(&id)
            && r.status == Status::Queued
        {
            r.waiters = r.waiters.saturating_sub(1);
        }
        self.refresh_idle(now);
    }

    fn refresh_idle(&mut self, now: u64) {
        let busy = self.active.is_some() || self.waiting().any(|r| self.covered(r));
        if let Some(grant) = self.grant.as_mut() {
            if busy {
                grant.idle_since_ms = None;
            } else {
                grant.idle_since_ms.get_or_insert(now);
            }
        }
    }

    fn stop_active(&mut self, why: Stop) {
        if let Some(id) = self.active
            && let Some(r) = self.requests.get_mut(&id)
            && (r.status == Status::Running
                || (why == Stop::User && matches!(r.status, Status::Stopping(_))))
        {
            r.status = Status::Stopping(why);
        }
    }

    fn remove_owners(&mut self, matches: impl Fn(&Owner) -> bool, why: Stop, now: u64) {
        if self.active().is_some_and(|r| matches(&r.owner)) {
            self.stop_active(why);
        }
        let waiting = self.waiting.len();
        let mut removed_ask_only = false;
        self.waiting.retain(|id| {
            let Some(r) = self.requests.get_mut(id) else {
                return false;
            };
            if matches(&r.owner) {
                removed_ask_only |= r.ask_only;
                r.status = Status::Stopped(why);
                r.times.ended = Some(now);
                false
            } else {
                true
            }
        });
        if (self.grant.is_none() && self.waiting.len() != waiting)
            || (self.mode_grant().is_some() && removed_ask_only)
        {
            self.approval = self.approval.saturating_add(1);
        }
        for r in self.requests.values_mut() {
            if r.front && matches(&r.owner) && matches!(r.status, Status::Queued | Status::Running)
            {
                r.status = Status::Stopped(why);
                r.times.ended = Some(now);
            }
        }
        if let Some(grant) = self.grant.as_mut() {
            grant.participants.retain(|owner| !matches(owner));
            grant.done.retain(|owner| !matches(owner));
        }
        if self.held().is_some_and(|hold| matches(&hold.owner)) {
            self.end_hold();
        }
        self.tick(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::popup_hold::{POPUP_HOLD_CAP_MS, POPUP_HOLD_MAX_MS};

    fn owner(session: &str, display: DisplayId) -> Owner {
        Owner {
            session: session.into(),
            connection: session.bytes().map(u64::from).sum(),
            display,
            generation: display.into(),
        }
    }

    fn queue() -> Queue {
        let mut q = Queue::default();
        for (session, display) in [("a", 1), ("b", 2), ("c", 3)] {
            assert_eq!(
                q.register(session.into(), owner(session, display).connection, display),
                Some(owner(session, display))
            );
        }
        q
    }

    fn restored(q: &mut Queue) {
        let end = q.pending_end().unwrap();
        assert!(q.acknowledge_end(end.id));
    }

    #[test]
    fn a_previewed_front_request_waits_beside_the_owners_approval_request() {
        let mut q = queue();
        let a = owner("a", 1);
        let asking = q
            .enqueue(a.clone(), "drag".into(), "Drag".into(), 0)
            .unwrap();
        let front = q
            .enqueue_front_beside(a.clone(), "click".into(), "Click in Dia".into(), 1)
            .unwrap();
        assert_eq!(q.waiting().map(|r| r.id).collect::<Vec<_>>(), vec![asking]);
        assert_eq!(q.fronts().map(|r| r.id).collect::<Vec<_>>(), vec![front]);
        // A real front request still replaces both.
        q.enqueue_front(a, "key".into(), "Keys in Dia".into(), 2)
            .unwrap();
        assert_eq!(q.waiting().count(), 0);
        assert_eq!(q.fronts().count(), 1);
    }

    #[test]
    fn a_retry_joins_its_front_request_until_it_is_read_replaced_or_withdrawn() {
        let mut q = queue();
        let a = owner("a", 1);
        let op = "elementAction {\"element\":4}";
        assert_eq!(q.retry_of(&a, op, true), None);
        let id = q
            .enqueue_front(a.clone(), op.into(), "Press in Dia".into(), 0)
            .unwrap();
        // Waiting, running, and done in the background: each retry joins it.
        assert_eq!(q.retry_of(&a, op, true), Some(id));
        assert!(q.start_front(id, 1));
        assert_eq!(q.retry_of(&a, op, true), Some(id));
        assert!(q.finish_front(id, true, 2));
        assert_eq!(q.retry_of(&a, op, true), Some(id));
        // Another call, another owner or a loan request isn't the retry.
        assert_eq!(q.retry_of(&a, "elementAction {\"element\":5}", true), None);
        assert_eq!(q.retry_of(&owner("b", 2), op, true), None);
        assert_eq!(q.retry_of(&a, op, false), None);
        // Once read, the same call again is a new action.
        q.forget(id);
        assert_eq!(q.retry_of(&a, op, true), None);
        let again = q
            .enqueue_front(a.clone(), op.into(), "Press in Dia".into(), 3)
            .unwrap();
        assert!(q.withdraw(again, &a, 4));
        assert_eq!(q.retry_of(&a, op, true), None);
    }

    #[test]
    fn a_front_request_runs_without_a_grant_and_never_asks() {
        let mut q = queue();
        let id = q
            .enqueue_front(owner("a", 1), "click".into(), "Click in Dia".into(), 0)
            .unwrap();
        // Not a loan: no card asks, and no grant starts it.
        assert_eq!(q.waiting().count(), 0);
        assert!(!q.ready());
        assert_eq!(q.start(1), None);
        assert_eq!(q.fronts().map(|r| r.id).collect::<Vec<_>>(), vec![id]);
        assert!(q.start_front(id, 2));
        assert!(!q.start_front(id, 2));
        // Its app came back to the front before it sent anything.
        assert!(q.requeue_front(id));
        assert_eq!(q.fronts().count(), 1);
        assert!(q.start_front(id, 2));
        assert!(q.finish_front(id, true, 3));
        assert_eq!(q.request(id).unwrap().status, Status::Completed);
        assert!(q.fronts().next().is_none());
    }

    #[test]
    fn a_front_request_waits_out_a_takeover_and_runs_once_detached() {
        let mut q = queue();
        let id = q
            .enqueue_front(owner("a", 1), "key".into(), "Return in Dia".into(), 0)
            .unwrap();
        q.takeover(1, true, 1);
        assert!(!q.start_front(id, 2));
        q.takeover(1, false, 3);
        q.detach(id, 4);
        // The same action again attaches it.
        let again = q
            .enqueue_front(owner("a", 1), "key".into(), "Return in Dia".into(), 6)
            .unwrap();
        assert_eq!(again, id);
        assert!(q.request(id).unwrap().attached());
        q.detach(id, 6);
        // Its background run may send it with no call waiting.
        assert!(q.start_front(id, 7));
        assert!(q.finish_front(id, false, 8));
        assert_eq!(q.request(id).unwrap().status, Status::Stopped(Stop::Failed));
    }

    #[test]
    fn a_front_request_that_ends_before_it_starts_stops_and_leaves_the_line() {
        let mut q = queue();
        let id = q
            .enqueue_front(owner("a", 1), "key".into(), "Return in Dia".into(), 0)
            .unwrap();
        q.detach(id, 1);
        // It lapsed, or its click's window changed, while still queued.
        assert!(!q.finish_front(id, true, 2));
        assert!(q.finish_front(id, false, 2));
        assert_eq!(q.request(id).unwrap().status, Status::Stopped(Stop::Failed));
        assert!(q.fronts().next().is_none());
        // Nothing sends it later.
        assert!(!q.start_front(id, 3));
    }

    #[test]
    fn a_newer_action_replaces_a_waiting_front_request() {
        let mut q = queue();
        let first = q
            .enqueue_front(owner("a", 1), "click 1".into(), "Click".into(), 0)
            .unwrap();
        let second = q
            .enqueue_front(owner("a", 1), "click 2".into(), "Click".into(), 1)
            .unwrap();
        // Replaced, it is forgotten: nothing reads it any more.
        assert!(q.request(first).is_none());
        // The same owner's action that went in another way replaces it too.
        q.replace_fronts(&owner("a", 1));
        assert!(q.request(second).is_none());
        let third = q
            .enqueue_front(owner("a", 1), "click 3".into(), "Click".into(), 2)
            .unwrap();
        // Another session's request stays.
        let other = q
            .enqueue_front(owner("b", 2), "click 1".into(), "Click".into(), 2)
            .unwrap();
        let drag = add(&mut q, "a", 1, "drag", 3);
        assert!(q.request(third).is_none());
        assert_eq!(q.request(other).unwrap().status, Status::Queued);
        assert_eq!(q.request(drag).unwrap().status, Status::Queued);
    }

    #[test]
    fn replaced_and_withdrawn_front_requests_never_fill_the_session() {
        let mut q = queue();
        let a = owner("a", 1);
        for n in 0..(MAX_SESSION_REQUESTS as u64 * 2) {
            let id = q
                .enqueue_front(a.clone(), format!("key {n}"), "Keys".into(), n)
                .unwrap();
            if n % 2 == 0 {
                assert!(q.withdraw(id, &a, n));
            }
        }
        assert!(q.requests().count() <= 2);
        // A drag still goes in.
        add(&mut q, "a", 1, "drag", 1000);
    }

    #[test]
    fn a_front_request_stops_with_its_display_and_can_be_withdrawn() {
        let mut q = queue();
        let a = q
            .enqueue_front(owner("a", 1), "click".into(), "Click".into(), 0)
            .unwrap();
        let b = q
            .enqueue_front(owner("b", 2), "click".into(), "Click".into(), 0)
            .unwrap();
        let approval = q.approval();
        assert!(q.withdraw(a, &owner("a", 1), 1));
        assert_eq!(
            q.request(a).unwrap().status,
            Status::Stopped(Stop::Withdrawn)
        );
        // No approval card was showing, so none is invalidated.
        assert_eq!(q.approval(), approval);
        q.end_display(2, 2);
        assert_eq!(
            q.request(b).unwrap().status,
            Status::Stopped(Stop::DisplayEnded)
        );
    }

    fn add(q: &mut Queue, session: &str, display: DisplayId, op: &str, now: u64) -> RequestId {
        q.enqueue(
            owner(session, display),
            op.into(),
            "Drag the divider".into(),
            now,
        )
        .unwrap()
    }

    #[test]
    fn sessions_share_one_fifo_and_new_arrivals_share_the_grant() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        let b = add(&mut q, "b", 2, "drag", 0);
        assert!(!q.may_send(a, &owner("a", 1)));
        assert_eq!(q.start(0), None);
        assert!(q.allow(q.approval(), 1));
        assert_eq!(q.start(2), Some(a));
        let c = add(&mut q, "c", 3, "drag", 3);
        assert_eq!(q.start(3), None);
        assert!(!q.may_send(a, &owner("b", 2)));
        assert!(q.finish(a, 4));
        assert_eq!(q.start(4), Some(b));
        assert!(!q.finish(a, 5));
        assert!(q.may_send(b, &owner("b", 2)));
        assert!(q.finish(b, 6));
        assert_eq!(q.start(6), Some(c));
    }

    #[test]
    fn each_request_keeps_when_it_was_asked_allowed_started_and_ended() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 100);
        q.takeover(2, true, 150);
        let b = add(&mut q, "b", 2, "drag", 200);
        assert!(q.allow(q.approval(), 1_500));
        // Arriving during the grant, it is covered at once.
        let c = add(&mut q, "c", 3, "drag", 1_600);
        assert_eq!(q.start(1_700), Some(a));
        assert!(q.finish(a, 2_100));
        let times = |id| q.request(id).unwrap().times;
        assert_eq!(
            times(a),
            Times {
                asked: 100,
                allowed: Some(1_500),
                started: Some(1_700),
                ended: Some(2_100),
            }
        );
        assert_eq!(times(a).approval_ms(), Some(1_400));
        assert_eq!(times(a).turn_ms(), Some(200));
        assert_eq!(times(a).run_ms(), Some(400));
        assert_eq!(times(a).elapsed_ms(9_000), 2_000);
        // In a Takeover at approval, the request wasn't allowed then.
        assert_eq!(times(b).allowed, None);
        assert_eq!(times(b).approval_ms(), None);
        assert_eq!(times(b).elapsed_ms(2_200), 2_000);
        assert_eq!(times(c).allowed, Some(1_600));
        assert_eq!((times(c).started, times(c).ended), (None, None));
        assert!(q.withdraw(b, &owner("b", 2), 2_300));
        let b_times = q.request(b).unwrap().times;
        assert_eq!(b_times.ended, Some(2_300));
        assert_eq!(b_times.elapsed_ms(9_000), 2_100);
    }

    #[test]
    fn every_way_a_request_ends_stops_its_clock() {
        let mut q = queue();
        let declined = add(&mut q, "a", 1, "A", 0);
        q.decline(q.approval(), 10);
        let replaced = add(&mut q, "b", 2, "B", 20);
        add(&mut q, "b", 2, "B2", 30);
        let gone = add(&mut q, "c", 3, "C", 40);
        q.disconnect(owner("c", 3).connection, 50);
        let ended = |id| q.request(id).unwrap().times.ended;
        assert_eq!(q.request(declined).unwrap().status, Status::Declined);
        assert_eq!(ended(declined), Some(10));
        assert_eq!(ended(replaced), Some(30));
        assert_eq!(q.request(gone).map(|r| r.times.ended), Some(Some(50)));
        for r in q.requests() {
            assert_eq!(r.status.terminal(), r.times.ended.is_some(), "{r:?}");
        }
    }

    #[test]
    fn idle_grant_waits_thirty_seconds_and_late_arrivals_need_approval() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        q.allow(q.approval(), 0);
        q.start(0);
        q.finish(a, 10);
        assert!(!q.tick(30_009));
        assert!(q.grant().is_some());
        let b = add(&mut q, "b", 2, "drag", 30_010);
        assert!(q.grant().is_none());
        assert_eq!(q.start(30_010), None);
        restored(&mut q);
        assert!(q.allow(q.approval(), 30_011));
        assert_eq!(q.start(30_011), Some(b));
    }

    #[test]
    fn arrival_before_deadline_keeps_the_same_grant() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        q.allow(q.approval(), 0);
        q.start(0);
        q.finish(a, 1);
        let b = add(&mut q, "b", 2, "drag", 20_000);
        assert_eq!(q.grant().unwrap().since_ms, 0);
        assert_eq!(q.start(40_000), Some(b));
    }

    #[test]
    fn user_revokes_and_cleanup_must_finish_before_any_new_loan() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        let b = add(&mut q, "b", 2, "drag", 0);
        q.allow(q.approval(), 0);
        q.start(0);
        q.user_input();
        assert!(!q.may_send(a, &owner("a", 1)));
        assert_eq!(q.request(a).unwrap().status, Status::Stopping(Stop::User));
        assert!(!q.allow(q.approval(), 1));
        assert_eq!(q.start(1), None);
        assert!(q.finish(a, 2));
        assert_eq!(q.request(a).unwrap().status, Status::Stopped(Stop::User));
        assert_eq!(q.start(2), None);
        restored(&mut q);
        assert!(q.allow(q.approval(), 3));
        assert_eq!(q.start(3), Some(b));
    }

    #[test]
    fn revocation_before_a_loan_needs_fresh_approval_after_cleanup() {
        let mut q = queue();
        let request = add(&mut q, "a", 1, "click", 0);
        let approval = q.approval();
        assert!(q.allow(approval, 0));
        // Observer failure takes this same revocation path, even before
        // the first loan has armed input monitoring.
        q.user_input();
        assert!(q.grant().is_none());
        assert!(q.pending_end().is_some());
        assert!(!q.allow(q.approval(), 1));
        restored(&mut q);
        assert_eq!(q.start(2), None);
        assert!(!q.allow(approval, 2));
        assert_eq!(q.request(request).unwrap().status, Status::Queued);
        assert!(q.allow(q.approval(), 3));
        assert_eq!(q.start(3), Some(request));
    }

    #[test]
    fn completion_by_one_session_does_not_end_anothers_grant() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        let b = add(&mut q, "b", 2, "drag", 0);
        q.allow(q.approval(), 0);
        q.start(0);
        q.finish(a, 1);
        q.done(&owner("a", 1), 2);
        assert!(q.grant().is_some());
        q.start(2);
        q.finish(b, 3);
        q.done(&owner("unrelated", 9), 4);
        assert!(q.grant().is_some());
        q.done(&owner("b", 2), 5);
        assert!(q.grant().is_none());
    }

    #[test]
    fn takeovers_wait_without_blocking_other_sessions() {
        let mut q = queue();
        q.takeover(1, true, 0);
        let a = add(&mut q, "a", 1, "drag", 0);
        assert!(!q.allow(q.approval(), 0));
        let b = add(&mut q, "b", 2, "drag", 0);
        assert!(q.allow(q.approval(), 0));
        assert_eq!(q.start(0), Some(b));
        q.finish(b, 1);
        q.takeover(1, false, 2);
        assert_eq!(q.start(2), Some(a));
        q.takeover(1, true, 3);
        assert!(!q.may_send(a, &owner("a", 1)));
        assert_eq!(
            q.request(a).unwrap().status,
            Status::Stopping(Stop::Takeover)
        );
    }

    #[test]
    fn disconnect_cancels_only_its_owner_and_fences_the_active_loan() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        let b = add(&mut q, "b", 2, "drag", 0);
        q.allow(q.approval(), 0);
        q.start(0);
        let a2 = add(&mut q, "a", 1, "drag2", 0);
        q.disconnect(owner("a", 1).connection, 1);
        assert_eq!(
            q.request(a2).unwrap().status,
            Status::Stopped(Stop::Disconnected)
        );
        assert_eq!(q.start(2), None);
        assert!(!q.may_send(a, &owner("a", 1)));
        q.finish(a, 3);
        assert_eq!(q.start(3), Some(b));
    }

    #[test]
    fn end_display_cancels_queued_work_and_ends_an_empty_grant() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        q.allow(q.approval(), 0);
        q.end_display(1, 1);
        assert_eq!(
            q.request(a).unwrap().status,
            Status::Stopped(Stop::DisplayEnded)
        );
        assert!(q.grant().is_none());
    }

    #[test]
    fn retries_keep_their_place_and_their_result() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        assert_eq!(add(&mut q, "a", 1, "drag", 60_000), a);
        assert_eq!(q.waiting().count(), 1);
        assert!(!q.forget(a));
        q.decline(q.approval(), 0);
        assert_eq!(add(&mut q, "a", 1, "drag", 60_001), a);
        assert_eq!(q.request(a).unwrap().status, Status::Declined);
        assert_eq!(q.waiting().count(), 0);
        assert!(q.forget(a));
    }

    #[test]
    fn a_replaced_or_withdrawn_token_is_requested_afresh_and_keeps_its_history() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "A", 0);
        let b = add(&mut q, "a", 1, "B", 1);
        let a2 = add(&mut q, "a", 1, "A", 2);
        assert_ne!(a2, a, "A->B->A must not return the replaced A");
        assert_eq!(
            q.request(a).unwrap().status,
            Status::Stopped(Stop::Replaced)
        );
        assert_eq!(
            q.request(b).unwrap().status,
            Status::Stopped(Stop::Replaced)
        );
        assert_eq!(q.waiting().map(|r| r.id).collect::<Vec<_>>(), vec![a2]);
        assert_eq!(
            add(&mut q, "a", 1, "A", 3),
            a2,
            "a retry finds the newest A"
        );
        assert!(q.withdraw(a2, &owner("a", 1), 4));
        let a3 = add(&mut q, "a", 1, "A", 5);
        assert_ne!(a3, a2);
        assert_eq!(
            q.request(a2).unwrap().status,
            Status::Stopped(Stop::Withdrawn)
        );
        assert_eq!(add(&mut q, "a", 1, "A", 6), a3);
        assert_eq!(q.waiting().map(|r| r.id).collect::<Vec<_>>(), vec![a3]);
    }

    #[test]
    fn declined_and_completed_tokens_stay_sticky_after_another_request() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "A", 0);
        q.decline(q.approval(), 0);
        add(&mut q, "a", 1, "B", 1);
        assert_eq!(add(&mut q, "a", 1, "A", 2), a);
        assert_eq!(q.request(a).unwrap().status, Status::Declined);
        q.decline(q.approval(), 0);
        let c = add(&mut q, "b", 2, "C", 3);
        assert!(q.allow(q.approval(), 3));
        assert_eq!(q.start(3), Some(c));
        assert!(q.finish(c, 4));
        add(&mut q, "b", 2, "D", 5);
        assert_eq!(add(&mut q, "b", 2, "C", 6), c);
        assert_eq!(q.request(c).unwrap().status, Status::Completed);
    }

    #[test]
    fn one_session_reaches_its_own_cap_without_filling_the_queue() {
        let mut q = queue();
        let mut last = 0;
        for n in 0..MAX_SESSION_REQUESTS {
            last = add(&mut q, "a", 1, &format!("drag{n}"), 0);
        }
        assert_eq!(
            q.enqueue(owner("a", 1), "more".into(), "Drag".into(), 0),
            Err(EnqueueError::SessionFull)
        );
        // Retrying a request it still has needs no new room.
        assert_eq!(
            add(
                &mut q,
                "a",
                1,
                &format!("drag{}", MAX_SESSION_REQUESTS - 1),
                0
            ),
            last
        );
        assert!(
            q.enqueue(owner("b", 2), "drag".into(), "Drag".into(), 0)
                .is_ok()
        );
        assert_eq!(
            q.request(1).unwrap().status,
            Status::Stopped(Stop::Replaced)
        );
        // Releasing its kept results makes room again.
        for id in 1..last {
            assert!(q.forget(id));
        }
        assert!(add(&mut q, "a", 1, "after", 1) > last);
    }

    #[test]
    fn a_session_with_two_displays_is_done_with_both_at_once() {
        let mut q = queue();
        assert_eq!(
            q.register("a".into(), owner("a", 4).connection, 4),
            Some(owner("a", 4))
        );
        let x = add(&mut q, "a", 1, "drag", 0);
        let y = add(&mut q, "a", 4, "click", 0);
        let z = add(&mut q, "b", 2, "drag", 0);
        assert!(q.allow(q.approval(), 1));
        for (id, now) in [(x, 2), (y, 4), (z, 6)] {
            assert_eq!(q.start(now), Some(id));
            assert!(q.finish(id, now + 1));
        }
        // Session a says done once, on display 1: that covers display 4.
        q.done(&owner("a", 1), 10);
        assert!(q.grant().is_some(), "b hasn't said done");
        q.done(&owner("b", 2), 11);
        assert!(q.grant().is_none() && q.pending_end().is_some());
    }

    #[test]
    fn done_takes_no_request_id_and_wait_and_withdraw_need_one() {
        // done forgets the session's results: a request id after it would
        // name a request that no longer exists.
        assert!(Action::parse("done", Some(3)).is_err());
        assert_eq!(Action::parse("done", None), Ok(Action::Done));
        assert_eq!(Action::parse("wait", Some(3)), Ok(Action::Wait(3)));
        assert!(Action::parse("wait", None).is_err());
        assert_eq!(Action::parse("withdraw", Some(3)), Ok(Action::Withdraw(3)));
        assert!(Action::parse("withdraw", None).is_err());
        assert_eq!(Action::parse("status", None), Ok(Action::Status(None)));
        assert_eq!(
            Action::parse("status", Some(3)),
            Ok(Action::Status(Some(3)))
        );
        assert_eq!(Action::parse("request", None), Ok(Action::Request));
        assert!(Action::parse("cancel", Some(3)).is_err());
    }

    #[test]
    fn active_operations_have_no_duration_limit() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        q.allow(q.approval(), 0);
        q.start(0);
        assert!(!q.tick(u64::MAX));
        assert!(q.may_send(a, &owner("a", 1)));
    }

    #[test]
    fn done_does_not_cover_a_later_operation_from_the_same_session() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        let b = add(&mut q, "b", 2, "drag", 0);
        q.allow(q.approval(), 0);
        q.start(0);
        q.finish(a, 1);
        q.done(&owner("a", 1), 2);
        let a2 = add(&mut q, "a", 1, "drag2", 3);
        q.start(4);
        q.finish(b, 5);
        q.done(&owner("b", 2), 6);
        assert_eq!(q.start(7), Some(a2));
        q.finish(a2, 8);
        assert!(q.grant().is_some());
        q.done(&owner("a", 1), 9);
        assert!(q.grant().is_none());
    }

    #[test]
    fn a_takeover_hand_back_after_the_deadline_needs_new_approval() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        q.allow(q.approval(), 0);
        q.takeover(1, true, 1);
        q.takeover(1, false, IDLE_MS + 1);
        assert!(q.grant().is_none());
        assert_eq!(q.start(IDLE_MS + 1), None);
        restored(&mut q);
        assert!(q.allow(q.approval(), IDLE_MS + 2));
        assert_eq!(q.start(IDLE_MS + 2), Some(a));
    }

    #[test]
    fn request_limit_does_not_prevent_polling_or_cancellation() {
        let mut q = queue();
        for (session, display) in [("d", 4), ("e", 5)] {
            assert!(
                q.register(session.into(), owner(session, display).connection, display)
                    .is_some()
            );
        }
        for (session, display) in [("a", 1), ("b", 2), ("c", 3), ("d", 4)] {
            for n in 0..MAX_SESSION_REQUESTS {
                add(&mut q, session, display, &format!("drag{n}"), 0);
            }
        }
        assert_eq!(q.requests().count(), MAX_REQUESTS);
        assert_eq!(
            q.enqueue(owner("e", 5), "drag".into(), "Drag".into(), 0),
            Err(EnqueueError::Full)
        );
        assert_eq!(
            q.enqueue(owner("a", 1), "more".into(), "Drag".into(), 0),
            Err(EnqueueError::SessionFull)
        );
        let newest = MAX_SESSION_REQUESTS as u64;
        assert_eq!(
            add(&mut q, "a", 1, &format!("drag{}", newest - 1), 0),
            newest
        );
        q.disconnect(owner("a", 1).connection, 1);
        assert_eq!(q.waiting().count(), 3);
        for id in 1..=newest {
            assert!(q.forget(id));
        }
        assert!(
            q.enqueue(owner("e", 5), "drag".into(), "Drag".into(), 2)
                .is_ok()
        );
    }

    #[test]
    fn interleaved_transitions_never_make_two_loans_or_revive_a_stopped_one() {
        let mut q = queue();
        let mut seed = 73_u64;
        for now in 0..20_000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let display = (seed % 2 + 1) as u32;
            let who = q.owners.get(&display).cloned().unwrap_or_else(|| {
                q.register(
                    if seed & 1 == 0 {
                        "a".into()
                    } else {
                        "b".into()
                    },
                    now + 10_000,
                    display,
                )
                .unwrap()
            });
            match (seed >> 32) % 10 {
                0 => {
                    let _ = q.enqueue(who.clone(), format!("op{}", seed % 16), "Drag".into(), now);
                }
                1 => {
                    q.allow(q.approval(), now);
                }
                2 => {
                    q.start(now);
                }
                3 => {
                    if let Some(r) = q.active() {
                        q.finish(r.id, now);
                    }
                }
                4 => q.user_input(),
                5 => q.done(&who, now),
                6 => q.takeover(who.display, seed & 4 != 0, now),
                7 => q.disconnect(who.connection, now),
                8 => {
                    if seed & 8 != 0 {
                        q.decline(q.approval(), 0);
                    } else if let Some(id) = q.requests.keys().next().copied() {
                        q.withdraw(id, &who, now);
                    }
                }
                _ => {
                    q.tick(now);
                    if let Some(end) = q.pending_end() {
                        q.acknowledge_end(end.id);
                    }
                }
            }
            let running: Vec<_> = q
                .requests
                .values()
                .filter(|r| matches!(r.status, Status::Running | Status::Stopping(_)))
                .collect();
            assert!(running.len() <= 1);
            assert_eq!(running.first().map(|r| r.id), q.active);
            for r in q.requests.values() {
                assert_eq!(q.waiting.contains(&r.id), r.status == Status::Queued);
                if q.may_send(r.id, &r.owner) {
                    assert_eq!(q.active, Some(r.id));
                    assert_eq!(r.status, Status::Running);
                    assert!(q.grant().is_some());
                }
            }
            let terminal: Vec<_> = q
                .requests
                .values()
                .filter(|r| r.status.terminal())
                .map(|r| r.id)
                .collect();
            for id in terminal {
                q.forget(id);
            }
        }
    }

    #[test]
    fn old_card_answers_cannot_reapprove_or_decline_after_revocation() {
        let mut q = queue();
        add(&mut q, "a", 1, "drag", 0);
        let card = q.approval();
        assert!(q.allow(card, 0));
        q.user_input();
        assert!(!q.allow(card, 1));
        q.decline(card, 0);
        assert_eq!(q.waiting().count(), 1);
        restored(&mut q);
        assert!(q.allow(q.approval(), 2));
    }

    #[test]
    fn a_delayed_allow_after_not_now_cannot_approve_new_work() {
        let mut q = queue();
        add(&mut q, "a", 1, "drag", 0);
        let card = q.approval();
        q.decline(card, 0);
        add(&mut q, "b", 2, "drag", 1);
        assert!(!q.allow(card, 2));
        assert!(q.allow(q.approval(), 2));
    }

    #[test]
    fn reconnecting_a_session_does_not_inherit_its_old_requests() {
        let mut q = queue();
        let before = owner("a", 1);
        let old = add(&mut q, "a", 1, "drag", 0);
        q.disconnect(before.connection, 1);
        let after = q.register("a".into(), before.connection + 100, 1).unwrap();
        let new = q
            .enqueue(after.clone(), "drag".into(), "Drag".into(), 2)
            .unwrap();
        assert_ne!(old, new);
        assert_eq!(
            q.request(old).unwrap().status,
            Status::Stopped(Stop::Disconnected)
        );
        assert_eq!(
            q.enqueue(before.clone(), "late".into(), "Drag".into(), 3),
            Err(EnqueueError::Closed)
        );
        q.allow(q.approval(), 3);
        assert_eq!(q.start(3), Some(new));
        assert!(!q.may_send(new, &before));
        assert!(q.may_send(new, &after));
    }

    #[test]
    fn restoration_is_durable_when_a_late_enqueue_expires_the_grant() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        q.allow(q.approval(), 0);
        q.start(0);
        q.finish(a, 1);
        add(&mut q, "b", 2, "drag", IDLE_MS + 1);
        assert!(!q.tick(IDLE_MS + 2));
        let end = q.pending_end().unwrap();
        assert!(end.restore);
        assert!(!q.allow(q.approval(), IDLE_MS + 2));
        assert!(!q.acknowledge_end(end.id + 1));
        assert_eq!(q.pending_end(), Some(end));
        assert!(q.acknowledge_end(end.id));
        assert!(q.allow(q.approval(), IDLE_MS + 3));
    }

    #[test]
    fn user_touch_overrides_a_pending_normal_restore_and_existing_cancellation() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        q.allow(q.approval(), 0);
        q.start(0);
        q.disconnect(owner("a", 1).connection, 1);
        assert_eq!(
            q.request(a).unwrap().status,
            Status::Stopping(Stop::Disconnected)
        );
        q.user_input();
        let end = q.pending_end().unwrap();
        assert!(!end.restore);
        assert_eq!(q.request(a).unwrap().status, Status::Stopping(Stop::User));
        assert!(!q.acknowledge_end(end.id));
        q.finish(a, 2);
        assert_eq!(q.request(a).unwrap().status, Status::Stopped(Stop::User));
        assert_eq!(q.pending_end(), Some(end));
        restored(&mut q);
        let b = add(&mut q, "b", 2, "drag", 3);
        q.allow(q.approval(), 3);
        q.start(3);
        q.finish(b, 4);
        q.done(&owner("b", 2), 5);
        assert!(q.pending_end().unwrap().restore);
        q.user_input();
        assert!(!q.pending_end().unwrap().restore);
    }

    #[test]
    fn a_reused_display_rejects_late_work_from_its_previous_lifetime() {
        let mut q = queue();
        let before = owner("a", 1);
        q.end_display(1, 0);
        assert_eq!(
            q.enqueue(before.clone(), "late".into(), "Drag".into(), 1),
            Err(EnqueueError::Closed)
        );
        let after = q
            .register(before.session.clone(), before.connection, 1)
            .unwrap();
        assert_ne!(before, after);
        assert_eq!(
            q.enqueue(before.clone(), "later".into(), "Drag".into(), 2),
            Err(EnqueueError::Closed)
        );
        assert!(
            q.enqueue(after.clone(), "new".into(), "Drag".into(), 2)
                .is_ok()
        );
        q.disconnect(after.connection, 3);
        assert!(
            q.register(after.session.clone(), after.connection, 1)
                .is_none()
        );
    }

    #[test]
    fn a_new_action_replaces_the_same_sessions_queued_one() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        let b = add(&mut q, "b", 2, "drag", 0);
        let a2 = add(&mut q, "a", 1, "drag2", 1);
        assert_eq!(
            q.request(a).unwrap().status,
            Status::Stopped(Stop::Replaced)
        );
        assert_eq!(q.waiting().map(|r| r.id).collect::<Vec<_>>(), vec![b, a2]);
    }

    #[test]
    fn a_detached_request_waits_without_running_or_keeping_the_grant_busy() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        let b = add(&mut q, "b", 2, "drag", 0);
        q.detach(a, 1);
        assert!(q.allow(q.approval(), 1));
        assert_eq!(q.start(1), Some(b));
        q.finish(b, 2);
        assert_eq!(q.start(3), None);
        assert!(q.tick(2 + IDLE_MS));
        restored(&mut q);
        assert_eq!(add(&mut q, "a", 1, "drag", 2 + IDLE_MS), a);
        assert!(q.allow(q.approval(), 3 + IDLE_MS));
        assert_eq!(q.start(3 + IDLE_MS), Some(a));
    }

    #[test]
    fn a_card_from_a_withdrawn_batch_cannot_approve_a_later_request() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        let card = q.approval();
        assert!(q.withdraw(a, &owner("a", 1), 1));
        add(&mut q, "b", 2, "drag", 2);
        assert!(!q.allow(card, 3));
        assert!(q.allow(q.approval(), 3));
    }

    #[test]
    fn a_card_from_an_ended_owner_cannot_approve_a_later_request() {
        for disconnected in [false, true] {
            let mut q = queue();
            add(&mut q, "a", 1, "drag", 0);
            let card = q.approval();
            if disconnected {
                q.disconnect(owner("a", 1).connection, 1);
            } else {
                q.end_display(1, 1);
            }
            add(&mut q, "b", 2, "drag", 2);
            assert!(!q.allow(card, 3));
        }
    }

    #[test]
    fn owner_and_requests_expose_registration_and_every_request() {
        let mut q = queue();
        assert_eq!(q.owner(1), Some(&owner("a", 1)));
        assert_eq!(q.owner(9), None);
        let a = add(&mut q, "a", 1, "drag", 0);
        let b = add(&mut q, "b", 2, "drag", 0);
        q.decline(q.approval(), 0);
        assert_eq!(q.requests().map(|r| r.id).collect::<Vec<_>>(), vec![a, b]);
        q.end_display(1, 1);
        assert_eq!(q.owner(1), None);
    }

    #[test]
    fn withdraw_rejects_another_owner_and_a_previous_lifetime() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        assert!(!q.withdraw(a, &owner("b", 2), 1));
        assert!(!q.withdraw(a + 100, &owner("a", 1), 1));
        q.end_display(1, 1);
        let after = q.register("a".into(), owner("a", 1).connection, 1).unwrap();
        let new = q
            .enqueue(after.clone(), "drag".into(), "Drag".into(), 2)
            .unwrap();
        assert!(!q.withdraw(new, &owner("a", 1), 3));
        assert_eq!(q.request(new).unwrap().status, Status::Queued);
        assert!(q.withdraw(new, &after, 3));
    }

    #[test]
    fn withdrawing_a_queued_request_stops_it_and_keeps_others_queued() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        let b = add(&mut q, "b", 2, "drag", 0);
        assert!(q.allow(q.approval(), 0));
        assert!(q.withdraw(a, &owner("a", 1), 1));
        assert_eq!(
            q.request(a).unwrap().status,
            Status::Stopped(Stop::Withdrawn)
        );
        assert!(!q.withdraw(a, &owner("a", 1), 1));
        assert_eq!(q.waiting().map(|r| r.id).collect::<Vec<_>>(), vec![b]);
        assert!(q.grant().is_some());
        assert_eq!(q.start(2), Some(b));
        assert!(q.forget(a));
    }

    #[test]
    fn withdrawing_a_running_request_keeps_the_cleanup_fence() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        let b = add(&mut q, "b", 2, "drag", 0);
        q.allow(q.approval(), 0);
        assert_eq!(q.start(0), Some(a));
        assert!(!q.withdraw(a, &owner("b", 2), 1));
        assert!(q.may_send(a, &owner("a", 1)));
        assert!(q.withdraw(a, &owner("a", 1), 1));
        assert_eq!(
            q.request(a).unwrap().status,
            Status::Stopping(Stop::Withdrawn)
        );
        assert!(!q.may_send(a, &owner("a", 1)));
        assert_eq!(q.active().map(|r| r.id), Some(a));
        assert_eq!(q.start(2), None);
        assert!(!q.forget(a));
        assert!(!q.withdraw(a, &owner("a", 1), 2));
        assert!(q.finish(a, 3));
        assert_eq!(
            q.request(a).unwrap().status,
            Status::Stopped(Stop::Withdrawn)
        );
        // b's share of the grant survives a's withdrawal.
        assert!(q.grant().is_some());
        assert_eq!(q.start(3), Some(b));
    }

    #[test]
    fn withdrawing_the_last_request_leaves_the_grant_to_idle_normally() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        let b = add(&mut q, "b", 2, "drag", 0);
        q.allow(q.approval(), 0);
        q.start(0);
        q.finish(a, 1);
        q.done(&owner("a", 1), 1);
        assert!(q.withdraw(b, &owner("b", 2), 2));
        assert!(q.grant().is_some());
        assert!(!q.tick(2 + IDLE_MS - 1));
        assert!(q.tick(2 + IDLE_MS));
        assert!(q.pending_end().unwrap().restore);
    }

    /// #342: an `input_queue wait` that timed out detached a request the
    /// call that asked for it still waited on.
    #[test]
    fn a_request_is_detached_only_when_its_last_waiting_call_leaves() {
        // The asking call times out first, then the wait.
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        q.attach(a, 1);
        q.detach(a, 2);
        assert!(q.request(a).unwrap().attached(), "the wait still waits");
        assert!(q.runnable(q.request(a).unwrap()));
        q.detach(a, 3);
        assert!(!q.request(a).unwrap().attached());
        assert!(!q.runnable(q.request(a).unwrap()));
        // The wait times out first, then the asking call.
        let mut q = queue();
        let b = add(&mut q, "b", 2, "drag", 0);
        q.attach(b, 1);
        q.detach(b, 2);
        assert!(
            q.request(b).unwrap().attached(),
            "the asking call still waits"
        );
        q.detach(b, 3);
        assert!(!q.request(b).unwrap().attached());
        // A detach past the last waiter changes nothing; a retry attaches
        // again.
        q.detach(b, 4);
        assert_eq!(q.request(b).unwrap().waiters, 0);
        assert_eq!(add(&mut q, "b", 2, "drag", 5), b);
        assert!(q.request(b).unwrap().attached());
    }

    #[test]
    fn an_attached_retry_at_the_idle_deadline_does_not_revive_the_grant() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        let b = add(&mut q, "b", 2, "drag", 0);
        q.allow(q.approval(), 0);
        q.start(0);
        q.detach(b, 0);
        q.finish(a, 1);
        assert_eq!(add(&mut q, "b", 2, "drag", 1 + IDLE_MS), b);
        assert!(q.grant().is_none());
        assert_eq!(q.start(1 + IDLE_MS), None);
        assert!(q.request(b).unwrap().attached());
        restored(&mut q);
        assert!(q.allow(q.approval(), 2 + IDLE_MS));
        assert_eq!(q.start(2 + IDLE_MS), Some(b));
    }

    #[test]
    fn an_attached_retry_before_the_deadline_keeps_the_grant() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        let b = add(&mut q, "b", 2, "drag", 0);
        q.allow(q.approval(), 0);
        q.start(0);
        q.detach(b, 0);
        q.finish(a, 1);
        assert_eq!(add(&mut q, "b", 2, "drag", IDLE_MS), b);
        assert!(q.grant().is_some());
        assert_eq!(q.start(IDLE_MS + 5), Some(b));
    }

    #[test]
    fn a_busy_grant_cannot_be_declined_by_a_stale_card() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        q.allow(q.approval(), 0);
        q.decline(q.approval(), 0);
        assert_eq!(q.start(1), Some(a));
    }

    #[test]
    fn a_failed_loan_is_stopped_not_completed_and_frees_the_slot() {
        let mut q = Queue::default();
        let a = q.register("a".into(), 1, 1).unwrap();
        let id = q
            .enqueue(a.clone(), "drag".into(), "Drag".into(), 0)
            .unwrap();
        q.detach(id, 0);
        assert!(q.allow(q.approval(), 0));
        assert_eq!(q.start(1), None, "a detached request does not run");
        q.attach(id, 1);
        assert_eq!(q.start(1), Some(id));
        q.fail(id);
        assert!(q.finish(id, 2));
        assert_eq!(q.request(id).unwrap().status, Status::Stopped(Stop::Failed));
        assert!(q.active().is_none());
    }

    fn protected(q: &mut Queue, session: &str, display: DisplayId, now: u64) -> RequestId {
        q.enqueue_for(
            owner(session, display),
            "click-bank".into(),
            "Click in the bank".into(),
            true,
            now,
        )
        .unwrap()
    }

    #[test]
    fn a_mode_opened_grant_admits_no_ask_only_request() {
        let mut q = queue();
        let bank = protected(&mut q, "a", 1, 0);
        // Only an ask_only request waits: the mode opens nothing.
        assert!(!q.open_by_mode(Mode::Auto, 0));
        let drag = add(&mut q, "b", 2, "drag", 0);
        assert!(q.open_by_mode(Mode::Auto, 1));
        assert_eq!(q.mode_grant(), Some(Mode::Auto));
        assert_eq!(q.request(drag).unwrap().times.allowed, Some(1));
        assert_eq!(q.request(bank).unwrap().times.allowed, None);
        assert_eq!(
            q.outside_grant().map(|r| r.id).collect::<Vec<_>>(),
            vec![bank]
        );
        assert_eq!(q.start(1), Some(drag));
        assert!(q.finish(drag, 2));
        // The bank click never ran in it, and kept no grant open.
        assert!(q.grant().is_none());
        assert_eq!(q.request(bank).unwrap().status, Status::Queued);
        // Ask never opens one.
        restored(&mut q);
        add(&mut q, "c", 3, "drag", 3);
        assert!(!q.open_by_mode(Mode::Ask, 3));
    }

    #[test]
    fn an_ask_only_request_arriving_in_a_mode_grant_is_not_admitted() {
        let mut q = queue();
        let drag = add(&mut q, "a", 1, "drag", 0);
        assert!(q.open_by_mode(Mode::Yolo, 0));
        let bank = protected(&mut q, "b", 2, 1);
        assert_eq!(q.request(bank).unwrap().times.allowed, None);
        assert!(!q.grant_covers(q.request(bank).unwrap()));
        assert_eq!(q.start(1), Some(drag));
        assert!(q.finish(drag, 2));
        assert_eq!(q.start(2), None);
        assert_eq!(q.request(bank).unwrap().status, Status::Queued);
    }

    fn prompt_click(q: &mut Queue, session: &str, display: DisplayId, now: u64) -> RequestId {
        q.enqueue_each(
            owner(session, display),
            "click-prompt".into(),
            "Click Allow in the macOS prompt".into(),
            now,
        )
        .unwrap()
    }

    #[test]
    fn only_an_allow_given_while_it_waits_covers_an_each_request() {
        // The mode never runs it.
        let mut q = queue();
        let drag = add(&mut q, "a", 1, "drag", 0);
        let prompt = prompt_click(&mut q, "b", 2, 0);
        assert!(q.open_by_mode(Mode::Yolo, 0));
        assert_eq!(q.start(0), Some(drag));
        assert!(q.finish(drag, 1));
        assert_eq!(q.start(1), None);
        assert!(!q.request(prompt).unwrap().approved);
        restored(&mut q);
        // The user's Allow on its card covers it, and says so.
        let plain = add(&mut q, "a", 1, "drag2", 2);
        assert!(q.allow(q.approval(), 2));
        assert!(q.request(prompt).unwrap().approved);
        assert_eq!(q.start(2), Some(prompt));
        // A later one arriving in the user's open grant is not covered by
        // it: it waits for its own Allow once that grant ends.
        let again = prompt_click(&mut q, "c", 3, 3);
        assert_eq!(q.request(again).unwrap().times.allowed, None);
        assert!(!q.grant_covers(q.request(again).unwrap()));
        assert!(q.grant_covers(q.request(plain).unwrap()));
        assert!(q.finish(prompt, 4));
        assert_eq!(q.start(4), Some(plain));
        assert!(q.finish(plain, 5));
        assert!(q.grant().is_none() || q.start(5).is_none());
        assert!(!q.request(again).unwrap().approved);
        q.tick(6 + IDLE_MS);
        if q.pending_end().is_some() {
            restored(&mut q);
        }
        assert!(q.grant().is_none());
        assert!(q.allow(q.approval(), 7 + IDLE_MS));
        assert!(q.request(again).unwrap().approved);
        assert_eq!(q.start(7 + IDLE_MS), Some(again));
    }

    #[test]
    fn allow_upgrades_a_mode_opened_grant() {
        let mut q = queue();
        let drag = add(&mut q, "a", 1, "drag", 0);
        let bank = protected(&mut q, "b", 2, 0);
        assert!(q.open_by_mode(Mode::Auto, 0));
        let card = q.approval();
        assert!(q.allow(card, 5));
        assert_eq!(q.mode_grant(), None);
        assert_eq!(q.grant().unwrap().opened, Opened::User);
        assert!(q.grant().unwrap().admits(&owner("b", 2)));
        assert_eq!(q.request(bank).unwrap().times.allowed, Some(5));
        assert_eq!(q.start(5), Some(drag));
        assert!(q.finish(drag, 6));
        assert_eq!(q.start(6), Some(bank));
        // A stale card can't approve twice.
        assert!(!q.allow(card, 7));
    }

    #[test]
    fn an_allowed_mode_grant_still_ends_its_armed_hold() {
        let mut q = queue();
        let drag = add(&mut q, "a", 1, "drag", 0);
        assert!(q.open_by_mode(Mode::Yolo, 0));
        assert!(q.allow(q.approval(), 1));
        assert!(q.grant().unwrap().armed);
        assert_eq!(q.start(1), Some(drag));
        assert!(q.finish(drag, 2));
        q.stop();
        let end = q.pending_end().expect("the grant ends");
        assert_eq!(end.opened, Opened::User);
        assert!(end.armed);
    }

    #[test]
    fn not_now_beside_a_mode_grant_declines_only_what_it_asked_for() {
        let mut q = queue();
        let drag = add(&mut q, "a", 1, "drag", 0);
        let bank = protected(&mut q, "b", 2, 0);
        assert!(q.open_by_mode(Mode::Auto, 0));
        q.decline(q.approval(), 1);
        assert_eq!(q.request(bank).unwrap().status, Status::Declined);
        assert_eq!(q.request(drag).unwrap().status, Status::Queued);
        assert_eq!(q.mode_grant(), Some(Mode::Auto));
    }

    #[test]
    fn a_mode_opened_grant_ends_with_the_queue_empty() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        assert!(q.open_by_mode(Mode::Auto, 0));
        assert_eq!(q.start(0), Some(a));
        assert!(q.grant().is_some());
        assert!(q.finish(a, 100));
        // No 30 s grace: it ends now, and restores.
        assert!(q.grant().is_none());
        let end = q.pending_end().unwrap();
        assert!(end.restore);
        assert_eq!(end.opened, Opened::Mode(Mode::Auto));
        // A detached request does not keep it open either.
        restored(&mut q);
        let b = add(&mut q, "b", 2, "drag", 200);
        assert!(q.open_by_mode(Mode::Yolo, 200));
        q.detach(b, 201);
        q.tick(201);
        assert!(q.grant().is_none());
    }

    #[test]
    fn an_auto_touch_restores_and_an_ask_touch_does_not() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        assert!(q.open_by_mode(Mode::Auto, 0));
        assert_eq!(q.start(0), Some(a));
        q.user_input();
        assert_eq!(q.request(a).unwrap().status, Status::Stopping(Stop::User));
        assert!(q.pending_end().unwrap().restore);
        assert!(q.finish(a, 1));
        restored(&mut q);

        let b = add(&mut q, "b", 2, "drag", 2);
        assert!(q.allow(q.approval(), 2));
        assert_eq!(q.start(2), Some(b));
        q.user_input();
        assert!(!q.pending_end().unwrap().restore);
    }

    #[test]
    fn a_grant_that_ends_before_any_loan_restores_nothing() {
        // The mode opened a grant, and its Red Glow didn't show: revoked
        // before a loan ran, nothing moved the pointer or front app (#342).
        for end in [Queue::user_input as fn(&mut Queue), Queue::stop] {
            let mut q = queue();
            let a = add(&mut q, "a", 1, "drag", 0);
            assert!(q.open_by_mode(Mode::Auto, 0));
            end(&mut q);
            let ended = q.pending_end().unwrap();
            assert!(!ended.restore && !ended.loaned && ended.armed);
            restored(&mut q);
            // The request waits for the next grant.
            assert_eq!(q.request(a).unwrap().status, Status::Queued);
        }
    }

    #[test]
    fn stop_ends_each_kind_and_restores() {
        for mode in [None, Some(Mode::Auto), Some(Mode::Yolo)] {
            let mut q = queue();
            let a = add(&mut q, "a", 1, "drag", 0);
            match mode {
                Some(mode) => assert!(q.open_by_mode(mode, 0)),
                None => assert!(q.allow(q.approval(), 0)),
            }
            assert_eq!(q.start(0), Some(a));
            q.stop();
            assert!(q.grant().is_none());
            assert!(q.pending_end().unwrap().restore, "{mode:?}");
            assert_eq!(q.request(a).unwrap().status, Status::Stopping(Stop::User));
            assert!(q.finish(a, 1));
            restored(&mut q);
            // The next one is not opened by the stop.
            add(&mut q, "b", 2, "drag", 2);
            assert!(q.grant().is_none());
        }
    }

    #[test]
    fn a_takeover_still_stops_the_loan_in_a_mode_opened_grant() {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        assert!(q.open_by_mode(Mode::Yolo, 0));
        assert_eq!(q.start(0), Some(a));
        q.takeover(1, true, 1);
        assert_eq!(
            q.request(a).unwrap().status,
            Status::Stopping(Stop::Takeover)
        );
        assert!(!q.may_send(a, &owner("a", 1)));
        // A request on a display in a Takeover never opens one.
        assert!(q.finish(a, 2));
        restored(&mut q);
        add(&mut q, "a", 1, "drag2", 3);
        assert!(!q.open_by_mode(Mode::Yolo, 3));
    }

    #[test]
    fn the_limits_hold_in_a_mode_opened_grant() {
        let mut q = queue();
        add(&mut q, "a", 1, "op-0", 0);
        assert!(q.open_by_mode(Mode::Yolo, 0));
        // One session's share; replacing keeps one queued, so the records
        // that count are kept results.
        let a = owner("a", 1);
        let refused = (1..MAX_SESSION_REQUESTS * 2)
            .map(|n| q.enqueue(a.clone(), format!("op-{n}"), "Drag".into(), 0))
            .find_map(Result::err);
        assert_eq!(refused, Some(EnqueueError::SessionFull));
        let held = q
            .requests()
            .filter(|r| r.owner.connection == a.connection)
            .count();
        assert_eq!(held, MAX_SESSION_REQUESTS);
        assert!(q.requests().count() <= MAX_REQUESTS);
    }

    /// A grant the mode opened, with one real click of session a running.
    fn clicking(mode: Mode) -> (Queue, RequestId) {
        let mut q = queue();
        let click = add(&mut q, "a", 1, "click", 0);
        assert!(q.open_by_mode(mode, 0));
        assert_eq!(q.start(0), Some(click));
        (q, click)
    }

    #[test]
    fn a_pop_up_holds_a_mode_opened_grant_after_its_click() {
        let (mut q, click) = clicking(Mode::Auto);
        assert!(q.hold_popup(click, 77, 20_100));
        assert!(q.finish(click, 100));
        // The click's own done, as every real click sends, ends nothing.
        q.done(&owner("a", 1), 100);
        assert!(q.grant().is_some());
        assert_eq!(q.pending_end(), None);
        let hold = q.popup_hold().unwrap();
        assert_eq!((hold.request, hold.window), (click, 77));
        assert_eq!(hold.owner, owner("a", 1));
        // Ticks leave it, until the cap.
        assert!(!q.tick(5_000));
        assert!(!q.tick(20_099));
        assert!(q.tick(20_100));
        assert!(q.grant().is_none());
        let end = q.pending_end().unwrap();
        assert!(end.restore && end.armed);
        assert_eq!(end.opened, Opened::Mode(Mode::Auto));
    }

    #[test]
    fn without_a_pop_up_the_grant_ends_with_the_click_as_before() {
        let (mut q, click) = clicking(Mode::Auto);
        assert!(q.finish(click, 100));
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
    }

    #[test]
    fn the_next_input_or_the_closed_pop_up_releases_the_hold() {
        let (mut q, click) = clicking(Mode::Yolo);
        assert!(q.hold_popup(click, 77, 20_100));
        assert!(q.finish(click, 100));
        // Another hold's release, as a stale one: nothing.
        assert!(!q.release_popup(click + 1, 200));
        assert!(q.grant().is_some());
        assert!(q.release_popup(click, 300));
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
        // Once released, a second release finds nothing.
        assert!(!q.release_popup(click, 400));
    }

    #[test]
    fn the_next_real_click_takes_the_hold_over() {
        let (mut q, click) = clicking(Mode::Auto);
        assert!(q.hold_popup(click, 77, 20_100));
        assert!(q.finish(click, 100));
        // The session's next real click runs in the same grant, with no
        // new approval and no restore in between.
        let more = add(&mut q, "a", 1, "click-more", 200);
        assert_eq!(q.start(200), Some(more));
        // The hold stays through it, until what it did is known.
        let hold = q.popup_hold().unwrap();
        assert_eq!((hold.request, hold.next), (click, Some(more)));
        assert_eq!(q.pending_end(), None);
        // The card closed as the click landed on its button: the hold is
        // over, and the grant goes on only until the click is.
        assert!(q.release_popup(click, 250));
        assert_eq!(q.popup_hold(), None);
        assert!(q.grant().is_some());
        // It opened the menu: held again, from now.
        assert!(q.hold_popup(more, 78, 20_300));
        assert!(q.finish(more, 300));
        assert!(q.grant().is_some());
        let hold = q.popup_hold().unwrap();
        assert_eq!((hold.request, hold.window, hold.next), (more, 78, None));
        // The first click's release, arriving late, ends nothing.
        assert!(!q.release_popup(click, 350));
        assert!(q.popup_hold().is_some());
        // It opened nothing: the grant ends with it.
        let last = add(&mut q, "a", 1, "click-item", 400);
        assert_eq!(q.start(400), Some(last));
        assert!(q.finish(last, 500));
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
    }

    #[test]
    fn the_users_touch_and_stop_end_a_held_grant() {
        let (mut q, click) = clicking(Mode::Auto);
        assert!(q.hold_popup(click, 77, 20_100));
        assert!(q.finish(click, 100));
        q.user_input();
        assert!(q.grant().is_none());
        // The mode's grant restores: the user never gave the front up.
        assert!(q.pending_end().unwrap().restore);

        let (mut q, click) = clicking(Mode::Yolo);
        assert!(q.hold_popup(click, 77, 20_100));
        assert!(q.finish(click, 100));
        q.stop();
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
    }

    #[test]
    fn only_a_running_click_in_a_mode_opened_grant_holds() {
        // A grant the user opened stays for its idle time anyway.
        let mut q = queue();
        let click = add(&mut q, "a", 1, "click", 0);
        assert!(q.allow(q.approval(), 0));
        assert_eq!(q.start(0), Some(click));
        assert!(!q.hold_popup(click, 77, 20_000));
        assert_eq!(q.popup_hold(), None);

        // Not the running request.
        let (mut q, click) = clicking(Mode::Auto);
        assert!(!q.hold_popup(click + 1, 77, 20_000));
        // The user touched during the click: the grant is gone.
        q.user_input();
        assert!(!q.hold_popup(click, 77, 20_000));
        assert!(q.finish(click, 100));
        assert!(q.grant().is_none());

        // After the loan is over it is too late.
        let (mut q, click) = clicking(Mode::Auto);
        assert!(q.finish(click, 100));
        assert!(!q.hold_popup(click, 77, 20_000));
    }

    #[test]
    fn a_takeover_a_closed_display_and_a_disconnect_end_the_hold() {
        let held = || {
            let (mut q, click) = clicking(Mode::Auto);
            assert!(q.hold_popup(click, 77, 20_100));
            assert!(q.finish(click, 100));
            assert!(q.grant().is_some());
            q
        };
        let mut q = held();
        q.takeover(1, true, 200);
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
        // Another display's Takeover leaves it.
        let mut q = held();
        q.takeover(2, true, 200);
        assert!(q.popup_hold().is_some());

        let mut q = held();
        q.end_display(1, 200);
        assert!(q.grant().is_none());
        let mut q = held();
        q.end_display(2, 200);
        assert!(q.popup_hold().is_some());

        let mut q = held();
        q.disconnect(owner("a", 1).connection, 200);
        assert!(q.grant().is_none());
    }

    /// A grant held for the pop-up session a's real click opened on
    /// display 1, until 20_100.
    fn held() -> (Queue, RequestId) {
        let (mut q, click) = clicking(Mode::Auto);
        assert!(q.hold_popup(click, 77, 20_100));
        assert!(q.finish(click, 100));
        q.done(&owner("a", 1), 100);
        assert!(q.popup_hold().is_some());
        (q, click)
    }

    #[test]
    fn another_sessions_loan_waits_for_the_hold_to_end() {
        let (mut q, click) = held();
        let drag = add(&mut q, "b", 2, "drag", 200);
        // Not in this grant: it would bring another app forward and close
        // the pop-up.
        assert!(!q.ready());
        assert_eq!(q.start(200), None);
        assert_eq!(q.popup_hold().map(|hold| hold.request), Some(click));
        assert_eq!(q.request(drag).unwrap().status, Status::Queued);
        // The next input ran: the grant ends and restores first.
        assert!(q.release_popup(click, 300));
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
        assert_eq!(q.start(300), None);
        // Then the mode opens a new grant for what waited.
        restored(&mut q);
        assert!(q.open_by_mode(Mode::Auto, 400));
        assert_eq!(q.start(400), Some(drag));
    }

    #[test]
    fn the_same_sessions_other_display_waits_too() {
        let (mut q, _) = held();
        assert_eq!(
            q.register("a".into(), owner("a", 4).connection, 4),
            Some(owner("a", 4))
        );
        let other = add(&mut q, "a", 4, "click", 200);
        assert_eq!(q.start(200), None);
        assert!(q.popup_hold().is_some());
        assert_eq!(q.request(other).unwrap().status, Status::Queued);
    }

    #[test]
    fn the_hold_ends_at_its_cap_whatever_waits() {
        let (mut q, _) = held();
        let drag = add(&mut q, "b", 2, "drag", 200);
        assert!(!q.tick(20_099));
        assert!(q.grant().is_some());
        // Work waits, so the grant is not idle: the cap ends it all the same.
        assert!(q.tick(20_100));
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
        assert_eq!(q.request(drag).unwrap().status, Status::Queued);
        // Nothing starts before the front is back.
        assert_eq!(q.start(20_100), None);
        restored(&mut q);
        assert!(q.open_by_mode(Mode::Auto, 20_200));
        assert_eq!(q.start(20_200), Some(drag));
    }

    #[test]
    fn a_start_at_the_cap_ends_the_grant_rather_than_running_another_loan() {
        let (mut q, _) = held();
        let drag = add(&mut q, "b", 2, "drag", 200);
        // The first look after the cap is the one for the next loan.
        assert_eq!(q.start(20_100), None);
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
        assert_eq!(q.request(drag).unwrap().status, Status::Queued);
    }

    #[test]
    fn the_holding_sessions_next_loan_runs_before_another_sessions() {
        let (mut q, _) = held();
        // Asked first, by another session.
        let drag = add(&mut q, "b", 2, "drag", 200);
        let more = add(&mut q, "a", 1, "click-more", 300);
        assert!(q.ready());
        assert_eq!(q.start(300), Some(more));
        assert!(q.popup_hold().is_some());
        // It ran and opened nothing: the hold is over, and the grant ends
        // with it. The other session's loan never runs in this grant: the
        // user's front app comes back first.
        assert!(q.finish(more, 400));
        assert_eq!(q.popup_hold(), None);
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
        assert_eq!(q.start(400), None);
        assert_eq!(q.request(drag).unwrap().status, Status::Queued);
        restored(&mut q);
        assert!(q.open_by_mode(Mode::Auto, 500));
        assert_eq!(q.start(500), Some(drag));
    }

    #[test]
    fn a_next_loan_that_sent_nothing_leaves_the_hold_on() {
        let (mut q, click) = held();
        let drag = add(&mut q, "b", 2, "drag", 200);
        let more = add(&mut q, "a", 1, "click-more", 300);
        assert_eq!(q.start(300), Some(more));
        // Refused before its press, as when what is under the point
        // changed: it chose nothing, and the pop-up is still open.
        q.fail(more);
        assert!(q.finish_unsent(more, 400));
        assert_eq!(
            q.request(more).unwrap().status,
            Status::Stopped(Stop::Failed)
        );
        let hold = q.popup_hold().unwrap();
        assert_eq!((hold.request, hold.window, hold.next), (click, 77, None));
        assert!(q.grant().is_some());
        assert_eq!(q.pending_end(), None);
        // Still held: the other session's loan waits on.
        assert_eq!(q.start(400), None);
        assert_eq!(q.request(drag).unwrap().status, Status::Queued);
        // The same click again, once its call has read the refusal, runs
        // under the same hold, and ends it.
        assert!(q.forget(more));
        let again = add(&mut q, "a", 1, "click-more", 500);
        assert_eq!(q.start(500), Some(again));
        assert!(q.finish(again, 600));
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
        assert_eq!(q.start(600), None);
    }

    #[test]
    fn a_hold_left_on_by_an_unsent_loan_still_ends_at_its_cap_and_when_released() {
        let unsent = || {
            let (mut q, click) = held();
            let drag = add(&mut q, "b", 2, "drag", 200);
            let more = add(&mut q, "a", 1, "click-more", 300);
            assert_eq!(q.start(300), Some(more));
            q.fail(more);
            assert!(q.finish_unsent(more, 400));
            (q, click, drag)
        };
        let (mut q, _, drag) = unsent();
        assert!(!q.tick(20_099));
        assert!(q.tick(20_100));
        assert!(q.pending_end().unwrap().restore);
        assert_eq!(q.request(drag).unwrap().status, Status::Queued);
        // The pop-up closed.
        let (mut q, click, _) = unsent();
        assert!(q.release_popup(click, 500));
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
        // The user's touch.
        let (mut q, _, _) = unsent();
        q.user_input();
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
    }

    #[test]
    fn a_hold_that_ends_while_a_loan_runs_ends_the_grant_before_another_sessions_loan() {
        // Each time session b's drag waits, and must not run in this grant.
        let after = |q: &mut Queue, drag: RequestId| {
            assert!(q.grant().is_none());
            assert!(q.pending_end().unwrap().restore);
            assert_eq!(q.request(drag).unwrap().status, Status::Queued);
            assert_eq!(q.start(1_000), None);
        };
        // The pop-up closed while the click that opened it still ran.
        let (mut q, click) = clicking(Mode::Auto);
        let drag = add(&mut q, "b", 2, "drag", 10);
        assert!(q.hold_popup(click, 77, 20_100));
        assert!(q.release_popup(click, 50));
        assert!(q.grant().is_some());
        assert!(!q.ready());
        assert!(q.finish(click, 100));
        after(&mut q, drag);

        // The pop-up closed while the session's next loan ran, which
        // opened none of its own.
        let (mut q, click) = held();
        let drag = add(&mut q, "b", 2, "drag", 200);
        let more = add(&mut q, "a", 1, "click-more", 300);
        assert_eq!(q.start(300), Some(more));
        assert!(q.release_popup(click, 350));
        // A second release finds no hold.
        assert!(!q.release_popup(click, 360));
        assert!(q.finish(more, 400));
        after(&mut q, drag);

        // The same, and the loan was refused: the hold was over already.
        let (mut q, click) = held();
        let drag = add(&mut q, "b", 2, "drag", 200);
        let more = add(&mut q, "a", 1, "click-more", 300);
        assert_eq!(q.start(300), Some(more));
        assert!(q.release_popup(click, 350));
        q.fail(more);
        assert!(q.finish_unsent(more, 400));
        after(&mut q, drag);

        // A Takeover of the held display while its next loan runs.
        let (mut q, _) = held();
        let drag = add(&mut q, "b", 2, "drag", 200);
        let more = add(&mut q, "a", 1, "click-more", 300);
        assert_eq!(q.start(300), Some(more));
        q.takeover(1, true, 350);
        assert_eq!(q.popup_hold(), None);
        assert!(q.grant().is_some());
        // No new hold for a click the Takeover stopped.
        assert!(!q.hold_popup(more, 78, 20_400));
        assert!(q.finish(more, 400));
        after(&mut q, drag);

        // Its display ended while the click that opened the pop-up ran.
        let (mut q, click) = clicking(Mode::Auto);
        let drag = add(&mut q, "b", 2, "drag", 10);
        assert!(q.hold_popup(click, 77, 20_100));
        q.end_display(1, 50);
        assert!(q.finish(click, 100));
        after(&mut q, drag);
    }

    #[test]
    fn an_input_that_took_no_loan_ends_the_hold_only_if_it_sent_something() {
        let (mut q, click) = held();
        let drag = add(&mut q, "b", 2, "drag", 200);
        // Refused, as a click aimed at a pop-up that moved: the hold stays.
        assert!(!q.next_input(click, Next::Other, Input::Nothing, true, 300));
        assert_eq!(q.popup_hold().map(|hold| hold.request), Some(click));
        assert_eq!(q.start(300), None);
        // Another hold's input, as a stale one: nothing.
        assert!(!q.next_input(click + 1, Next::Other, Input::Sent, true, 350));
        assert!(q.popup_hold().is_some());
        // It ran: the grant ends, and restores before the drag.
        assert!(q.next_input(click, Next::Other, Input::Sent, true, 400));
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
        assert_eq!(q.start(400), None);
        assert_eq!(q.request(drag).unwrap().status, Status::Queued);
    }

    #[test]
    fn typing_into_a_search_box_keeps_the_hold_until_a_result_is_chosen() {
        // The real click opened the search box's pop-up at 100.
        let (mut q, click) = held();
        // Another session waits: nothing of it runs while the agent types.
        let drag = add(&mut q, "b", 2, "drag", 150);
        // Select All, then the query: the app stays in front, so its
        // results can show.
        assert!(!q.next_input(click, Next::Typing, Input::Sent, true, 200));
        assert!(!q.next_input(click, Next::Typing, Input::Sent, false, 300));
        assert_eq!(q.popup_hold().map(|hold| hold.request), Some(click));
        assert_eq!(q.start(300), None);
        assert_eq!(q.request(drag).unwrap().status, Status::Queued);
        // The cap counts from the last typing.
        assert_eq!(q.popup_hold().unwrap().until_ms, 300 + POPUP_HOLD_CAP_MS);
        assert!(!q.tick(20_100));
        assert!(q.popup_hold().is_some());
        // Down to a result, with its results still open: the hold stays.
        assert!(!q.next_input(click, Next::MovesOn, Input::Sent, true, 400));
        assert!(q.popup_hold().is_some());
        // Return chose it and the results closed: the grant ends and
        // restores before the other session's drag.
        assert!(q.next_input(click, Next::MovesOn, Input::Sent, false, 500));
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
        assert_eq!(q.start(500), None);
        assert_eq!(q.request(drag).unwrap().status, Status::Queued);
    }

    #[test]
    fn a_click_after_typing_ends_the_hold() {
        let (mut q, click) = held();
        assert!(!q.next_input(click, Next::Typing, Input::Sent, true, 200));
        // The choice in the results.
        assert!(q.next_input(click, Next::Other, Input::Sent, true, 300));
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
    }

    #[test]
    fn typing_never_holds_past_the_absolute_bound() {
        let (mut q, click) = held();
        // The click began the hold at 100; typing every 15 s.
        let mut now = 100;
        while now + 15_000 < 100 + POPUP_HOLD_MAX_MS {
            now += 15_000;
            assert!(!q.next_input(click, Next::Typing, Input::Sent, true, now));
            assert!(!q.tick(now));
        }
        assert_eq!(q.popup_hold().unwrap().until_ms, 100 + POPUP_HOLD_MAX_MS);
        assert!(!q.tick(100 + POPUP_HOLD_MAX_MS - 1));
        assert!(q.tick(100 + POPUP_HOLD_MAX_MS));
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
    }

    #[test]
    fn the_users_touch_still_ends_a_hold_the_agent_typed_into() {
        let (mut q, click) = held();
        assert!(!q.next_input(click, Next::Typing, Input::Sent, true, 200));
        q.user_input();
        assert!(q.grant().is_none());
        assert_eq!(q.popup_hold(), None);
    }

    #[test]
    fn after_typing_the_hold_follows_the_apps_new_results_pop_up() {
        let (mut q, click) = held();
        // Nothing typed yet: the pop-up closed, and the hold ends, even with
        // another pop-up of the app open.
        let (mut untyped, first) = held();
        assert!(untyped.popup_gone(first, Some(78), 200));
        assert!(untyped.grant().is_none());
        // The query redrew the results in window 78.
        assert!(!q.next_input(click, Next::Typing, Input::Sent, true, 200));
        assert!(!q.popup_gone(click, Some(78), 300));
        assert_eq!(q.popup_hold().map(|hold| hold.window), Some(78));
        // A stale hold's look: nothing.
        assert!(!q.popup_gone(click + 1, None, 350));
        assert!(q.popup_hold().is_some());
        // No pop-up of the app left: the hold ends.
        assert!(q.popup_gone(click, None, 400));
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
    }

    #[test]
    fn a_hold_its_display_or_session_ends_takes_the_grant_with_it() {
        // Another session waits each time: it gets a new grant, after the
        // front is back.
        let waiting = || {
            let (mut q, _) = held();
            let drag = add(&mut q, "b", 2, "drag", 200);
            (q, drag)
        };
        let (mut q, drag) = waiting();
        q.takeover(1, true, 300);
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
        assert_eq!(q.start(300), None);
        assert_eq!(q.request(drag).unwrap().status, Status::Queued);

        let (mut q, _) = waiting();
        q.end_display(1, 300);
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);

        let (mut q, _) = waiting();
        q.disconnect(owner("a", 1).connection, 300);
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
    }

    #[test]
    fn allow_makes_a_held_grant_the_users_and_ends_the_hold() {
        let (mut q, click) = held();
        let drag = add(&mut q, "b", 2, "drag", 200);
        assert!(q.allow(q.approval(), 300));
        assert_eq!(q.popup_hold(), None);
        assert!(!q.release_popup(click, 350));
        // The user's grant runs what it admits.
        assert_eq!(q.start(400), Some(drag));
    }

    #[test]
    fn a_release_while_the_click_still_runs_ends_the_grant_with_the_click() {
        let (mut q, click) = clicking(Mode::Auto);
        assert!(q.hold_popup(click, 77, 20_100));
        assert!(q.release_popup(click, 50));
        assert!(q.grant().is_some());
        assert_eq!(q.pending_end(), None);
        assert!(q.finish(click, 100));
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
    }

    #[test]
    fn rebind_owner_switches_connection_for_same_session_and_rejects_other_or_closed() {
        let mut q = Queue::default();
        let o1 = q.register("sess-a".into(), 10, 1).unwrap();
        let req = q
            .enqueue(o1.clone(), "direct-click".into(), "Click".into(), 100)
            .unwrap();
        // Another session cannot steal the display.
        assert_eq!(q.rebind_owner("sess-b", 20, 1, 150), None);
        // Same session rebinding to a new open connection succeeds and stops
        // the previous connection's waiting request.
        let o2 = q.rebind_owner("sess-a", 20, 1, 200).unwrap();
        assert_eq!(o2.connection, 20);
        assert_eq!(o2.session, "sess-a");
        assert_ne!(o2.generation, o1.generation);
        assert_eq!(q.owner(1), Some(&o2));
        assert_eq!(
            q.request(req).unwrap().status,
            Status::Stopped(Stop::Disconnected)
        );
        // Closed connection is refused.
        q.disconnect(30, 250);
        assert_eq!(q.rebind_owner("sess-a", 30, 1, 260), None);
    }

    #[test]
    fn retrying_with_a_protected_or_each_request_upgrades_flags_and_clears_allowance() {
        let mut q = queue();
        let a = owner("a", 1);
        let id = q
            .enqueue(a.clone(), "drag".into(), "Wait for mouse".into(), 0)
            .unwrap();
        q.detach(id, 0);
        let card = q.approval();
        assert!(!q.request(id).unwrap().ask_only);
        assert!(!q.request(id).unwrap().each);

        // User approves the unprotected request, then the grant idles out
        // leaving it queued with `approved = true`.
        assert!(q.allow(card, 1));
        assert!(q.request(id).unwrap().approved);
        assert!(!q.tick(1));
        assert!(q.tick(1 + IDLE_MS));
        restored(&mut q);

        // Retrying the same operation with a protected `each` request must
        // upgrade `ask_only` + `each`, revoke the earlier approval/allowance,
        // bump the approval token, and refresh the shown reason.
        let before_upgrade_card = q.approval();
        let retry = q
            .enqueue_each(
                a.clone(),
                "drag".into(),
                "Drag into Keychain".into(),
                50_000,
            )
            .unwrap();
        assert_eq!(retry, id);
        let r = q.request(id).unwrap();
        assert!(r.ask_only);
        assert!(r.each);
        assert!(!r.approved);
        assert_eq!(r.times.allowed, None);
        assert_eq!(r.reason, "Drag into Keychain");
        assert_ne!(q.approval(), before_upgrade_card);
        assert!(!q.open_by_mode(Mode::Auto, 50_001));
        assert!(!q.open_by_mode(Mode::Yolo, 50_002));
    }

    #[test]
    fn a_protected_each_request_does_not_piggyback_on_an_open_user_grant() {
        let mut q = queue();
        let a = owner("a", 1);
        let b = owner("b", 2);
        let plain = q
            .enqueue(a.clone(), "drag-a".into(), "Drag A".into(), 0)
            .unwrap();
        assert!(q.allow(q.approval(), 1));
        assert_eq!(q.start(1), Some(plain));
        assert!(q.finish(plain, 2));

        // While the user's grant is still open, a protected `each` request
        // must not be admitted or started without its own Allow.
        let bank = q
            .enqueue_each(b.clone(), "drag-b".into(), "Drag into Bank".into(), 3)
            .unwrap();
        assert!(!q.grant_covers(q.request(bank).unwrap()));
        assert_eq!(q.start(3), None);
        assert!(!q.request(bank).unwrap().approved);

        // Once the user grant ends, a fresh Allow admits and runs it.
        assert!(q.tick(3 + IDLE_MS));
        restored(&mut q);
        assert!(q.allow(q.approval(), 40_000));
        assert!(q.request(bank).unwrap().approved);
        assert_eq!(q.start(40_000), Some(bank));
    }

    #[test]
    fn inserting_or_replacing_protected_request_invalidates_stale_approval_token() {
        let mut q = queue();
        let a = owner("a", 1);
        let b = owner("b", 2);
        let _plain = q.enqueue(a, "drag-a".into(), "Drag A".into(), 0).unwrap();
        let stale_card = q.approval();

        // A Protected App request arrives while the UI is awaiting `save()`:
        // `stale_card` MUST be rejected instead of silently approving `bank`.
        let bank = q
            .enqueue_each(b.clone(), "drag-b".into(), "Drag into Bank".into(), 1)
            .unwrap();
        assert_ne!(q.approval(), stale_card);
        assert!(!q.allow(stale_card, 2));
        assert!(!q.request(bank).unwrap().approved);

        // Replacing a waiting Protected App request with a new one also bumps
        // the approval token so the previous card cannot approve the replacement.
        let card_for_bank = q.approval();
        let bank2 = q
            .enqueue_each(b, "drag-b2".into(), "Different drag into Bank".into(), 3)
            .unwrap();
        assert_ne!(q.approval(), card_for_bank);
        assert!(!q.allow(card_for_bank, 4));
        assert!(!q.request(bank2).unwrap().approved);
    }

    #[test]
    fn allow_hands_approves_plain_wait_without_approving_protected_request() {
        let mut q = queue();
        let a = owner("a", 1);
        let b = owner("b", 2);
        let plain = q.enqueue(a, "drag-a".into(), "Drag A".into(), 0).unwrap();
        let bank = q
            .enqueue_each(b, "drag-b".into(), "Drag into Bank".into(), 1)
            .unwrap();

        let approval = q.approval();
        assert!(q.allow_hands(1, approval, 2));
        assert!(q.request(plain).unwrap().approved);
        assert!(!q.request(bank).unwrap().approved);
        assert!(q.grant_covers(q.request(plain).unwrap()));
        assert!(!q.grant_covers(q.request(bank).unwrap()));
        assert_eq!(q.start(2), Some(plain));
        assert!(q.finish(plain, 3));
        assert_eq!(q.start(3), None);
    }

    #[test]
    fn allow_hands_on_display_1_never_starts_older_display_2_or_lapsed_protected_request() {
        let mut q = queue();
        let a = owner("a", 1);
        let b = owner("b", 2);
        // Display 2 has an older Protected App request whose earlier grant
        // expired while detached (leaving `approved = true`).
        let old_bank = q
            .enqueue_each(b.clone(), "bank".into(), "Bank click".into(), 0)
            .unwrap();
        q.detach(old_bank, 0);
        assert!(q.allow(q.approval(), 1));
        assert!(q.request(old_bank).unwrap().approved);
        assert!(!q.tick(1));
        assert!(q.tick(1 + IDLE_MS));
        restored(&mut q);
        q.attach(old_bank, 2 + IDLE_MS);

        // Display 1 submits a newer plain request and the user clicks
        // "Let the agent continue" on display 1.
        let plain = q
            .enqueue(a, "drag-a".into(), "Drag A".into(), 3 + IDLE_MS)
            .unwrap();
        let approval = q.approval();
        assert!(q.allow_hands(1, approval, 4 + IDLE_MS));
        // A brand-new plain request submitted on display 2 while display 1's
        // scoped hands grant is open must NOT enter `participants` or get
        // `allowedAt`.
        let new_d2 = q
            .enqueue(b.clone(), "drag-b".into(), "Drag B".into(), 4 + IDLE_MS)
            .unwrap();
        assert_eq!(q.request(new_d2).unwrap().times.allowed, None);
        assert!(!q.grant_covers(q.request(new_d2).unwrap()));
        assert!(!q.grant_covers(q.request(old_bank).unwrap()));
        assert_eq!(
            q.start(4 + IDLE_MS),
            Some(plain),
            "scoped allow_hands(1) must start display 1, never display 2's older request"
        );
        assert!(q.finish(plain, 5 + IDLE_MS));
        assert_eq!(q.start(5 + IDLE_MS), None);
        assert_eq!(q.request(new_d2).unwrap().times.allowed, None);
    }

    #[test]
    fn mode_grant_allow_only_approves_ask_only_requests_shown_on_card() {
        let mut q = queue();
        let drag = add(&mut q, "a", 1, "drag", 0);
        let bank = protected(&mut q, "b", 2, 0);
        // A detached plain request on display 3 is NOT admitted by `open_by_mode`
        // and NOT shown on the mode-grant card (which lists only `ask_only`).
        let hidden = add(&mut q, "c", 3, "hidden", 0);
        q.detach(hidden, 0);
        assert!(q.open_by_mode(Mode::Auto, 0));

        let card = q.approval();
        assert!(q.allow(card, 2));
        assert!(q.request(bank).unwrap().approved);
        assert!(!q.request(hidden).unwrap().approved);
        assert_eq!(q.request(hidden).unwrap().times.allowed, None);
        assert_eq!(q.start(2), Some(drag));
    }

    #[test]
    fn withdrawing_last_protected_request_during_mode_grant_invalidates_delayed_allow() {
        let (mut q, click) = held();
        let bank = protected(&mut q, "b", 2, 200);
        let card = q.approval();
        // Withdrawing the last visible protected request beside a mode grant
        // must advance the approval revision so a delayed Allow cannot convert
        // the grant to `Opened::User` or drop its pop-up hold.
        assert!(q.withdraw(bank, &owner("b", 2), 250));
        assert_ne!(q.approval(), card);
        assert!(!q.allow(card, 300));
        assert!(!q.allow_matching(card, 300, |_| true));
        // Even with the current revision, `allow_matching` with zero matching
        // visible `ask_only` requests leaves the mode grant and pop-up hold intact.
        assert!(!q.allow_matching(q.approval(), 300, |_| true));
        assert_eq!(q.mode_grant(), Some(Mode::Auto));
        assert_eq!(q.popup_hold().map(|h| h.request), Some(click));

        // Same invariant when a protected request is hidden by `visible` (lapsed)
        // or its display enters Takeover.
        let bank2 = protected(&mut q, "b", 2, 310);
        let card2 = q.approval();
        assert!(!q.allow_matching(card2, 320, |id| id != bank2));
        assert_eq!(q.mode_grant(), Some(Mode::Auto));
        assert_eq!(q.popup_hold().map(|h| h.request), Some(click));

        q.takeover(2, true, 330);
        assert_ne!(q.approval(), card2);
        assert!(!q.allow(card2, 340));
        assert!(!q.allow_matching(q.approval(), 340, |_| true));
        assert_eq!(q.mode_grant(), Some(Mode::Auto));
        assert_eq!(q.popup_hold().map(|h| h.request), Some(click));
    }

    #[test]
    fn shared_queue_entries_intent_and_defer_after_peer() {
        let mut q = queue();
        let r1 = add(&mut q, "a", 1, "dock click", 1_000);
        let r2 = add(&mut q, "b", 2, "outlook drag", 2_000);
        assert!(q.set_intent(r1, &owner("a", 1), Some("1 Dock click"), Some(5)));
        assert!(q.set_intent(r2, &owner("b", 2), Some("30 s in Outlook"), Some(30)));

        let peer = |o: &Owner| format!("Peer-{}", o.display);
        let before = q.entries(5_000, peer);
        assert_eq!(before.len(), 2);
        assert_eq!(before[0].peer, "Peer-1");
        assert_eq!(before[0].purpose.as_deref(), Some("1 Dock click"));
        assert_eq!(before[0].s, 4);
        assert_eq!(before[0].expect_s, Some(5));
        assert_eq!(before[0].state, "waiting");
        assert_eq!(before[0].to_json()["s"], 4);
        assert_eq!(before[0].to_json()["expectS"], 5);

        // Session A defers behind Peer-2.
        let card_before = q.approval();
        assert!(q.defer_after(r1, &owner("a", 1), "Peer-2".into(), |o| o.display == 2));
        assert_ne!(q.approval(), card_before);
        let after = q.entries(6_000, peer);
        assert_eq!(after[0].peer, "Peer-2");
        assert_eq!(after[1].peer, "Peer-1");
        assert_eq!(after[1].state, "deferred");

        // Allow + start executes Peer-2 first, then deferred Peer-1.
        assert!(q.allow(q.approval(), 6_000));
        assert_eq!(q.start(6_000), Some(r2));
        let running = q.entries(7_000, peer);
        assert_eq!(running[0].peer, "Peer-2");
        assert_eq!(running[0].state, "running");
        assert_eq!(running[1].peer, "Peer-1");
        assert_eq!(running[1].state, "deferred");

        // Front-blocked requests (which bypass the grant FIFO) also appear in
        // the shared queue summary as `waiting_for_app`.
        let front_id = q
            .enqueue_front(
                owner("c", 3),
                "op-front".into(),
                "click front".into(),
                7_000,
            )
            .unwrap();
        assert!(q.set_intent(front_id, &owner("c", 3), Some("front click"), Some(5)));
        let with_front = q.entries(9_000, peer);
        let front_entry = with_front
            .iter()
            .find(|e| e.peer == "Peer-3")
            .expect("front-blocked entry present");
        assert_eq!(front_entry.state, "waiting_for_app");
        assert_eq!(front_entry.purpose.as_deref(), Some("front click"));
        assert_eq!(front_entry.s, 2);
        assert_eq!(front_entry.expect_s, Some(5));

        // Once the front request starts, it remains visible as `running`.
        assert!(q.start_front(front_id, 10_000));
        let front_running = q.entries(11_000, peer);
        let running_entry = front_running
            .iter()
            .find(|e| e.peer == "Peer-3")
            .expect("running front entry present");
        assert_eq!(running_entry.state, "running");
        assert_eq!(running_entry.purpose.as_deref(), Some("front click"));
        assert_eq!(running_entry.expect_s, Some(5));

        // Requeueing returns it to `waiting_for_app`; finishing removes it.
        q.requeue_front(front_id);
        let requeued = q.entries(12_000, peer);
        assert_eq!(
            requeued
                .iter()
                .find(|e| e.peer == "Peer-3")
                .map(|e| e.state),
            Some("waiting_for_app")
        );
        assert!(q.start_front(front_id, 13_000));
        q.finish_front(front_id, true, 14_000);
        assert!(!q.entries(14_000, peer).iter().any(|e| e.peer == "Peer-3"));
    }
}
