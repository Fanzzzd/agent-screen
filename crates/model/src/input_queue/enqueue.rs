use super::{
    EnqueueError, Grant, GrantEnd, MAX_REQUESTS, MAX_SESSION_REQUESTS, Opened, Owner, Queue,
    QueueEntry, Request, RequestId, Seat, Status, Stop, Times, Waiters,
};
use crate::model::DisplayId;
#[cfg(not(test))]
use crate::prelude::*;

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
        if self.active.is_some() || self.pending_end.is_none_or(|end| end.id != id) {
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
    /// agent withdrew it. A retry after `input_pending` then waits on it, or
    /// reads what came of it, and never sends the action a second time.
    pub fn retry_of(&self, owner: &Owner, operation: &str, front: bool) -> Option<RequestId> {
        self.requests
            .values()
            .rev()
            .find(|r| &r.owner == owner && r.operation == operation && r.front == front)
            .filter(|r| {
                !r.read && !matches!(r.status, Status::Stopped(Stop::Replaced | Stop::Withdrawn))
            })
            .map(|r| r.id)
    }

    pub fn owner(&self, display: DisplayId) -> Option<&Owner> {
        self.owners.get(&display)
    }

    /// The owning session cancels its own request. A queued one stops at
    /// once; a running one keeps its loan until the platform releases held
    /// input and calls finish. A running front request stops the same way:
    /// its run lets go of it before it sends (`front_may_send`), or, once
    /// its input went out, completes. Other sessions' grant share is
    /// untouched.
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
                r.end_unrun(Status::Stopped(Stop::Withdrawn), now);
                if r.front {
                    return true;
                }
                self.waiting.retain(|queued| *queued != id);
                if self.grant.is_none() || (self.mode_grant().is_some() && was_ask_only) {
                    self.approval = self.approval.saturating_add(1);
                }
            }
            Status::Running if r.front || self.active == Some(id) => {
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
        // (`self.active`), so include them alongside `self.active` as `running`,
        // a withdrawn one until its run lets go.
        let mut front_running: Vec<&Request> = self
            .requests
            .values()
            .filter(|r| r.front && matches!(r.status, Status::Running | Status::Stopping(_)))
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
        // because they run through the background route once the user's window
        // blurs,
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

    /// As `enqueue_for`, for a request only the user's own Allow on its card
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

    /// A retry returns the newest request with the same token, including a
    /// declined or completed result, so a decline is never silently
    /// reapproved. The one exception: a token whose newest request the same
    /// session replaced or withdrew starts a fresh request. When `ask_only` is
    /// true (Protected Apps), a grant the mode opened does not admit it.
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
    /// `start_front` runs it once the app is no longer in front, while a
    /// call waits for it. A newer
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

    fn retry(&mut self, id: RequestId, reason: String, ask_only: bool, each: bool, now: u64) {
        // Expire first: a retry at or after the idle deadline must not
        // make the old grant busy again.
        self.tick(now);
        let mode_grant = self.mode_grant().is_some();
        if let Some(r) = self.requests.get_mut(&id) {
            // The caller asks for its place with `seat`.
            if r.counts_waiter() {
                r.waiters.join();
            }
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
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal queue insertion takes explicit request metadata and clock"
    )]
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "independent request flags, named at each call site"
    )]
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
            self.retry(id, reason, ask_only, each, now);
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
                r.end_unrun(Status::Stopped(Stop::Replaced), now);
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
                    waiters: Waiters::submitter(),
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
                    sent: None,
                    read: false,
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
                waiters: Waiters::submitter(),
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
                sent: None,
                read: false,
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

    pub fn forget(&mut self, id: RequestId) -> bool {
        if !self.request(id).is_some_and(|r| r.status.terminal()) {
            return false;
        }
        self.requests.remove(&id);
        true
    }

    /// One more of the agent's calls waits for it. A front request counts
    /// its waiters whatever its state: another call may join while one
    /// sends it, and each reads how it ended.
    pub fn attach(&mut self, id: RequestId, now: u64) -> Option<Seat> {
        let seat = self
            .requests
            .get_mut(&id)
            .filter(|r| r.counts_waiter())
            .map(|r| r.waiters.join());
        self.refresh_idle(now);
        seat
    }

    /// The place of the call that just submitted `id`.
    pub fn seat(&self, id: RequestId) -> Option<Seat> {
        self.request(id).map(|r| r.waiters.latest())
    }

    /// Whether a Takeover started or ended since the call of `seat` came to
    /// wait for `id`, so it must not start it.
    pub fn outdated(&self, id: RequestId, seat: &Seat) -> bool {
        self.request(id)
            .is_some_and(|r| r.waiters.is_outdated(seat))
    }

    /// One of the agent's calls stopped waiting; the request keeps its
    /// place, and is detached once the last waiting call leaves.
    pub fn detach(&mut self, id: RequestId, seat: Seat, now: u64) {
        if let Some(r) = self.requests.get_mut(&id) {
            r.waiters.leave(seat);
            if !r.front && !r.attached() && r.status == Status::Running {
                let owner = r.owner.clone();
                self.withdraw(id, &owner, now);
            }
        }
        self.refresh_idle(now);
    }
}
