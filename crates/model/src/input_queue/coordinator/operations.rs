use super::status::peer_label;
use super::{
    Front, FrontMethod, InputQueue, OPERATION_CHARS, Outcome, Plan, REASON_CHARS, WAITING_LINE_MS,
    compact_front_operation, compact_front_operation_owned,
};
use crate::front_hold;
use crate::input_queue::{EnqueueError, Owner, Request, RequestId, Seat, Status, Stop};
use crate::model::{DisplayId, Displays, Owner as DisplayOwner};
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeSet;
use alloc::sync::Arc;
use core::sync::atomic::AtomicBool;
use serde_json::{Value, json};

fn trim_owned(mut text: String) -> String {
    text.truncate(text.trim_end().len());
    let lead = text.len() - text.trim_start().len();
    text.drain(..lead);
    text
}

/// Whether a front request's run may be sending it now.
fn sending(r: &Request) -> bool {
    matches!(r.status, Status::Running | Status::Stopping(_))
}

impl InputQueue {
    pub fn now(&self) -> u64 {
        (self.gate.mono_ms)().saturating_sub(self.epoch_ms)
    }

    /// Called by display adoption, not by a tool that happens to name a
    /// display. A physical display reused as a spare gets a new owner token.
    pub fn register(&mut self, display: DisplayId, owner: &DisplayOwner) {
        let _ = self
            .queue
            .register(owner.session_key.clone(), owner.connection, display);
    }

    /// Rebind a live display's queue owner when the same session re-attaches
    /// from another connection (e.g. a second MCP connection calling
    /// `use_display` on its already-attached User Display).
    pub fn rebind_owner(&mut self, display: DisplayId, owner: &DisplayOwner) -> bool {
        let now = self.now();
        let ok = self
            .queue
            .rebind_owner(&owner.session_key, owner.connection, display, now)
            .is_some();
        if ok {
            self.forget_terminal(|o| o.display == display && o.connection != owner.connection);
        }
        self.tick();
        ok
    }

    /// Drain the stash tokens of elements whose requests were retired
    /// so the macOS loan module can drop their `AXUIElement` references.
    pub fn drain_retired_element_tokens(&mut self) -> Vec<u64> {
        core::mem::take(&mut self.retired_element_tokens)
    }

    /// The front request a retry of `operation` by `owner` joins
    /// (`Queue::retry_of`), using the same collision-free key as `submit_front`.
    pub fn retry_front(&self, owner: &Owner, operation: &str) -> Option<RequestId> {
        let operation = compact_front_operation(operation);
        self.queue.retry_of(owner, &operation, true)
    }

    pub fn owner(&self, display: DisplayId, connection: u64) -> Result<Owner, String> {
        self.queue
            .owner(display)
            .filter(|owner| owner.connection == connection)
            .cloned()
            .ok_or_else(|| "this connection does not own the queue's display lifetime".into())
    }

    /// The request that `operation` of `owner` names, for the same call made
    /// again (`Queue::retry_of`): the call waits on it, or reads how it
    /// ended, without asking for anything new.
    pub fn join(&mut self, owner: &Owner, operation: &str) -> Option<RequestId> {
        let id = self.queue.retry_of(owner, operation, false)?;
        self.attach(id);
        Some(id)
    }

    pub fn submit(
        &mut self,
        owner: Owner,
        operation: String,
        reason: String,
        plan: Option<Plan>,
    ) -> Result<RequestId, String> {
        let reason = trim_owned(reason);
        if reason.is_empty() || reason.chars().count() > REASON_CHARS {
            return Err(format!(
                "reason must contain 1 to {REASON_CHARS} characters"
            ));
        }
        if operation.trim().is_empty() || operation.chars().count() > OPERATION_CHARS {
            return Err(format!(
                "operation must contain 1 to {OPERATION_CHARS} characters"
            ));
        }
        let now = self.now();
        // Real input targeting a Protected App or a Direct User Display action
        // needing explicit Allow runs only on the user's own Allow for that
        // specific request (`each = true`, `ask_only = true`): never under a
        // mode grant and never piggybacking on an earlier user grant
        // (ADR 0025, ADR 0032).
        let protected = plan
            .as_ref()
            .is_some_and(|p| p.involves_pid(self.gate.protected));
        // Allow never holds the app in front. Don't ask the user to
        // approve a right click that cannot leave its menu open.
        if plan.as_ref().is_some_and(Plan::needs_popup_hold)
            && (protected
                || !(self.gate.mode)().acts()
                || (self.queue.grant().is_some() && self.queue.mode_grant().is_none()))
        {
            return Err(crate::real_click::NO_MENU_CLICK.into());
        }
        let each = protected || matches!(&plan, Some(Plan::Direct(d)) if d.needs_allow);
        let upgraded_to_each = each
            && self
                .queue
                .retry_of(&owner, &operation, false)
                .and_then(|rid| self.queue.request(rid))
                .is_some_and(|r| !r.each);
        let enqueued = if each {
            self.queue.enqueue_each(owner, operation, reason, now)
        } else {
            self.queue.enqueue_for(owner, operation, reason, false, now)
        };
        let id = enqueued.map_err(|why| {
            match why {
                EnqueueError::Full => "the input queue is full; use input_queue done when your session no longer needs its requests, or wait for other sessions to clear theirs",
                EnqueueError::SessionFull => "this connection holds 64 input requests across its displays, including finished ones it has not cleared; use input_queue done on each display once it has read their results, then request again",
                EnqueueError::Invalid => "operation and reason are required",
                EnqueueError::Closed => "the queue's display lifetime has ended",
            }.to_string()
        })?;
        // The caller waits for a request it can run. One without a plan
        // only asks, and must not hold a grant.
        match plan {
            Some(mut plan) => match self.plans.entry(id) {
                alloc::collections::btree_map::Entry::Vacant(e) => {
                    e.insert(plan);
                }
                alloc::collections::btree_map::Entry::Occupied(_) => {
                    self.retired_element_tokens.extend(plan.take_element());
                }
            },
            None => {
                if !self.plans.contains_key(&id)
                    && let Some(seat) = self.queue.seat(id)
                {
                    self.queue.detach(id, seat, now);
                }
            }
        }
        if upgraded_to_each {
            self.approved.remove(&id);
        }
        self.tick();
        Ok(id)
    }

    /// Queue `front`, an action only the user's front app blocks. The
    /// caller runs it with `start_front` and `finish_front`.
    pub fn submit_front(
        &mut self,
        owner: Owner,
        operation: String,
        reason: String,
        mut front: Front,
    ) -> Result<RequestId, String> {
        let mut reason = trim_owned(reason);
        if let Some((end, _)) = reason.char_indices().nth(REASON_CHARS) {
            reason.truncate(end);
        }
        let operation = compact_front_operation_owned(operation);
        let now = self.now();
        let id = self
            .queue
            .enqueue_front(owner, operation, reason, now)
            .map_err(|why| {
                match why {
                    EnqueueError::Full => "the input queue is full; use input_queue done when your session no longer needs its requests",
                    EnqueueError::SessionFull => "this connection holds 64 input requests across its displays, including finished ones it has not cleared; use input_queue done on each display once it has read their results",
                    EnqueueError::Invalid => "operation and reason are required",
                    EnqueueError::Closed => "the queue's display lifetime has ended",
                }
                .to_string()
            })?;
        match self.fronts.entry(id) {
            alloc::collections::btree_map::Entry::Vacant(e) => {
                e.insert(front);
            }
            alloc::collections::btree_map::Entry::Occupied(_) => {
                self.retired_element_tokens.extend(front.element.take());
            }
        }
        self.tick();
        Ok(id)
    }

    /// The app display `display`'s front requests wait on: the app a front
    /// hold takes the front from. None when none waits there, or only one
    /// no call waits for, which a hold can't run.
    pub fn waits_on(&self, display: DisplayId) -> Option<i32> {
        front_hold::waits_on(
            display,
            self.runnable_fronts()
                .filter_map(|r| Some((r.owner.display, self.fronts.get(&r.id)?.pid))),
        )
    }

    /// The oldest waiting front request's display and the app it waits
    /// on, for a front hold the mode starts: oldest first, one at a time.
    /// Only one a call waits for: the mode sends nothing after the agent's
    /// call answered (#698).
    pub fn first_front(&self) -> Option<(DisplayId, i32)> {
        self.runnable_fronts().find_map(|r| {
            let pid = self.fronts.get(&r.id)?.pid;
            (pid > 0).then_some((r.owner.display, pid))
        })
    }

    /// The front requests that may start now, as far as the queue goes: a
    /// call waits for each, outside a Takeover.
    fn runnable_fronts(&self) -> impl Iterator<Item = &Request> {
        self.queue.fronts().filter(|r| self.queue.runnable(r))
    }

    /// Display `display`'s front requests on app `app` that may still start
    /// or are running.
    pub fn pending_on(&self, display: DisplayId, app: i32) -> usize {
        self.held_requests(display, app, |r| self.queue.runnable(r) || sending(r))
    }

    /// Display `display`'s front requests on app `app` running now. A
    /// withdrawn one counts until its run lets go of it: the front must
    /// not go back while it may still send.
    pub fn running_on(&self, display: DisplayId, app: i32) -> usize {
        self.held_requests(display, app, sending)
    }

    fn held_requests(
        &self,
        display: DisplayId,
        app: i32,
        counts: impl Fn(&Request) -> bool,
    ) -> usize {
        self.queue
            .requests()
            .filter(|r| r.front && r.owner.display == display && counts(r))
            .filter(|r| self.fronts.get(&r.id).is_some_and(|f| f.pid == app))
            .count()
    }

    /// A front hold of display `display`'s actions on app `app` starts;
    /// false while another goes on.
    pub fn start_hold(&mut self, display: DisplayId, app: i32) -> bool {
        let now = self.now();
        if !front_hold::can_start(self.hold.as_ref(), now) {
            return false;
        }
        self.hold = Some(front_hold::Hold::new(display, app, now));
        true
    }

    /// The hold ends: its actions not yet started wait again.
    pub fn end_hold(&mut self) {
        if let Some(hold) = &mut self.hold {
            hold.ending = true;
        }
    }

    pub fn clear_hold(&mut self) {
        self.hold = None;
    }

    pub fn hold(&self) -> Option<front_hold::Hold> {
        self.hold
    }

    /// Whether a front request of display `display` on app `app` may start
    /// now (`front_hold::may_start`).
    pub fn may_start(&self, display: DisplayId, app: i32) -> bool {
        front_hold::may_start(self.hold.as_ref(), display, app)
    }

    /// What front request `id` does.
    pub fn front(&self, id: RequestId) -> Option<&Front> {
        self.fronts.get(&id)
    }

    /// Front request `id` runs now.
    pub fn start_front(&mut self, id: RequestId) -> bool {
        let now = self.now();
        let started = self.queue.start_front(id, now);
        self.tick();
        started
    }

    /// A call that waits for front request `id` (`seat`) starts it, after a
    /// look at the screen that took a while. One whose time is up by now
    /// (`expired`) leaves instead, so nothing starts past the deadline the
    /// agent gave. One that may not decide on it (`may_decide`) keeps its
    /// seat, and hears why at its next look. The flag turns true, for good, once the
    /// run may send no more: the agent withdrew the request, the user took
    /// the display over, even for a moment, or its display or session
    /// ended. The run reads it on its input thread before each event.
    pub fn claim_front(
        &mut self,
        id: RequestId,
        expired: bool,
        seat: &mut Option<Seat>,
    ) -> Option<Arc<AtomicBool>> {
        if !self.may_decide(id, seat.as_ref()) {
            return None;
        }
        if expired {
            self.leave(id, seat);
            return None;
        }
        if !self.start_front(id) {
            return None;
        }
        let stop = Arc::<AtomicBool>::default();
        self.front_stops.insert(id, stop.clone());
        Some(stop)
    }

    /// Front request `id` started and sent nothing, as when its app came
    /// back to the front first: it waits again, or, withdrawn meanwhile, it
    /// is over.
    pub fn requeue_front(&mut self, id: RequestId) {
        let now = self.now();
        self.queue.requeue_front(id, now);
        self.tick();
    }

    /// A finished request whose call read its result.
    pub fn forget(&mut self, id: RequestId) {
        self.queue.forget(id);
        self.tick();
    }

    /// What front request `id`'s run came to, for each call that waits
    /// for it.
    pub fn keep_outcome(&mut self, id: RequestId, outcome: Outcome) {
        self.outcomes.insert(id, outcome);
    }

    /// A call that waits for front request `id` (`seat`) reads what
    /// came of it, and leaves. The request goes with its last waiter; a
    /// withdrawn one stays until the agent's next action, so its status
    /// still says so.
    pub fn read_front(&mut self, id: RequestId, seat: &mut Option<Seat>) -> Option<Outcome> {
        let outcome = self.outcomes.get(&id).cloned();
        self.queue.read_front(id);
        self.leave(id, seat);
        if self
            .queue
            .request(id)
            .is_some_and(|r| r.waiters.count() == 0 && r.status != Status::Stopped(Stop::Withdrawn))
        {
            self.forget(id);
        }
        outcome
    }

    /// How long ago front request `id` was asked, in ms.
    pub fn age(&self, id: RequestId) -> Option<u64> {
        let asked = self.queue.request(id)?.times.asked;
        Some(self.now().saturating_sub(asked))
    }

    /// Front request `id` ran, or `failure` says why it could not. `sent`
    /// is what its run knows of the input that went out: text can stop
    /// with some of it typed.
    pub fn finish_front(&mut self, id: RequestId, failure: Option<String>, sent: Option<bool>) {
        let now = self.now();
        let completed = failure.is_none();
        if let Some(why) = failure {
            self.failures.insert(id, why);
        }
        self.queue.finish_front(id, completed, sent, now);
        self.tick();
    }

    /// Test hook (`debugFrontWait`): show the waiting line after `ms`, 0
    /// for `WAITING_LINE_MS`.
    pub fn set_line_ms_for_tests(&mut self, ms: u64) {
        self.line_ms = if ms == 0 { WAITING_LINE_MS } else { ms };
    }

    /// The app a front request of `display` has waited on for at least
    /// `WAITING_LINE_MS`, for the display's card: a quiet line, with no
    /// notification. It goes once no call waits for the request, as "Let
    /// the agent continue" would run nothing, or the agent's next action
    /// replaces it.
    pub fn waiting_line(&self, display: DisplayId) -> Option<String> {
        let now = self.now();
        self.queue
            .fronts()
            .filter(|r| {
                r.owner.display == display
                    && (self.previews.contains(&r.id)
                        || (self.queue.runnable(r)
                            && now.saturating_sub(r.times.asked) >= self.line_ms))
            })
            .find_map(|r| Some(self.fronts.get(&r.id)?.app.clone()))
    }

    /// `debugShow waiting-line`: a front request of `owner` that has
    /// waited `WAITING_LINE_MS` on `app`, with no call waiting for it, so
    /// it never runs.
    pub fn preview_waiting(&mut self, owner: Owner, app: String) -> Result<RequestId, String> {
        let now = self.now();
        let id = self
            .queue
            .enqueue_front_beside(
                owner,
                "preview-waiting".into(),
                "Preview the waiting line".into(),
                now,
            )
            .map_err(|why| format!("{why:?}"))?;
        self.previews.insert(id);
        self.fronts.insert(
            id,
            Front {
                method: FrontMethod::Click,
                params: json!({}),
                pid: 0,
                app,
                look: None,
                element: None,
            },
        );
        if let Some(seat) = self.queue.seat(id) {
            self.detach(id, seat);
        }
        Ok(id)
    }

    /// How many displays show a waiting line now.
    pub fn waiting_count(&self) -> usize {
        let displays: BTreeSet<DisplayId> = self.queue.fronts().map(|r| r.owner.display).collect();
        displays
            .into_iter()
            .filter(|d| self.waiting_line(*d).is_some())
            .count()
    }

    /// Whether the waiting lines changed since the last call: the cards
    /// redraw then.
    pub fn waiting_changed(&mut self) -> bool {
        let now = self.waiting_count();
        let changed = now != self.waiting_shown;
        self.waiting_shown = now;
        changed
    }

    /// `owner`'s action went in another way: its waiting front requests no
    /// longer apply.
    pub fn replace_fronts(&mut self, owner: &Owner) {
        if self.queue.requests().any(|r| r.front && &r.owner == owner) {
            self.queue.replace_fronts(owner);
            self.tick();
        }
    }

    /// A real click `operation` of `owner` was refused because what was
    /// under its point changed: how many times in a row that click has
    /// been. Another click starts over; `None`, for a click that ended any
    /// other way, forgets it.
    pub fn content_changed(&mut self, owner: &Owner, operation: Option<&str>) -> u32 {
        let Some(operation) = operation else {
            self.changed.remove(owner);
            return 0;
        };
        let entry = self
            .changed
            .entry(owner.clone())
            .or_insert_with(|| (operation.to_string(), 0));
        if entry.0 != operation {
            *entry = (operation.to_string(), 0);
        }
        entry.1 += 1;
        entry.1
    }

    /// What a request does, if it can run.
    pub fn plan(&self, id: RequestId) -> Option<&Plan> {
        self.plans.get(&id)
    }

    /// The agent's call waits for `id` again, if it can run. Its place among
    /// the request's waiters, when it now counts as one: the request has a
    /// queued or running loan, or a front request whose every call reads
    /// how it ended.
    pub fn attach(&mut self, id: RequestId) -> Option<Seat> {
        if !self.fronts.contains_key(&id) && !self.plans.contains_key(&id) {
            return None;
        }
        let now = self.now();
        let seat = self.queue.attach(id, now);
        self.tick();
        seat
    }

    /// The place of the call that just submitted request `id`, when the
    /// request counts it as a waiter on a queued or running loan or a front request.
    pub fn submitter_seat(&self, id: RequestId) -> Option<Seat> {
        let r = self.queue.request(id).filter(|r| r.attached())?;
        let waits = self.fronts.contains_key(&id)
            || (matches!(r.status, Status::Queued | Status::Running)
                && self.plans.contains_key(&id));
        waits.then(|| self.queue.seat(id)).flatten()
    }

    /// Whether front request `id` waits, and the call of `seat` may start or
    /// end it: not one from before a Takeover, also while a newer call
    /// waits.
    pub fn may_decide(&self, id: RequestId, seat: Option<&Seat>) -> bool {
        self.queue
            .request(id)
            .is_some_and(|r| r.front && r.status == Status::Queued)
            && seat.is_some_and(|s| !self.queue.outdated(id, s))
    }

    /// Whether front request `id` waits, and the call of `seat` may not
    /// start it: it came before a Takeover of the display, and leaves.
    pub fn outdated(&self, id: RequestId, seat: Option<&Seat>) -> bool {
        self.queue
            .request(id)
            .is_some_and(|r| r.front && r.status == Status::Queued)
            && seat.is_some_and(|s| self.queue.outdated(id, s))
    }

    /// One look by a call waiting on `id`: whether it keeps waiting. It
    /// waits while the request does, until `expired`, and past it while a
    /// started loan releases its inputs. A call that leaves, however it
    /// leaves, first gives up its place among the waiters (`seat`), so its
    /// request can't run after the call answered (#342).
    pub fn wait_look(
        &mut self,
        id: Option<RequestId>,
        waits: bool,
        seat: &mut Option<Seat>,
        expired: bool,
        paused: bool,
    ) -> bool {
        let waiting =
            waits && id.is_some_and(|r| self.awaits(r, paused) && !self.outdated(r, seat.as_ref()));
        let running = id.is_some_and(|r| {
            self.queue
                .request(r)
                .is_some_and(|r| matches!(r.status, Status::Running | Status::Stopping(_)))
        });
        let keep = waiting && (running || !expired);
        if !keep && let Some(r) = id {
            self.leave(r, seat);
        }
        keep
    }

    /// Return the last observer's answer before retiring a one-shot loan.
    pub fn read_wait_result<H>(
        &mut self,
        displays: &Displays<H>,
        owner: &Owner,
        id: RequestId,
        paused: bool,
    ) -> Value {
        let state = self.status_with_queue(displays, owner, Some(id), paused);
        if self.request_for(owner, id).is_ok() {
            self.finish_unattended_loan(id);
        }
        state
    }

    /// The agent's call gave up waiting; the request keeps its place.
    pub fn detach(&mut self, id: RequestId, seat: Seat) {
        let now = self.now();
        self.queue.detach(id, seat, now);
        self.tick();
    }

    /// Release a cancelled call's seat before the next loan can start.
    pub fn cancel_wait(&mut self, id: RequestId, seat: Seat) {
        self.detach(id, seat);
        self.finish_unattended_loan(id);
    }

    fn leave(&mut self, id: RequestId, seat: &mut Option<Seat>) {
        if let Some(seat) = seat.take() {
            self.detach(id, seat);
        }
    }

    pub fn request_for(&self, owner: &Owner, id: RequestId) -> Result<(), String> {
        self.queue
            .request(id)
            .filter(|request| &request.owner == owner)
            .map(|_| ())
            .ok_or_else(|| "no input request with that id belongs to this display lifetime".into())
    }

    pub fn withdraw(&mut self, owner: &Owner, id: RequestId) -> Result<bool, String> {
        self.request_for(owner, id)?;
        let changed = self.queue.withdraw(id, owner, self.now());
        self.tick();
        Ok(changed)
    }

    /// Attach or update structured negotiation intent (`purpose` <= 40 chars,
    /// `expect_secs`) on an existing request owned by `owner` (#412).
    pub fn set_intent(
        &mut self,
        owner: &Owner,
        id: RequestId,
        purpose: Option<&str>,
        expect_secs: Option<u64>,
    ) -> bool {
        self.queue.set_intent(id, owner, purpose, expect_secs)
    }

    /// Move a queued request owned by `owner` behind all currently queued
    /// requests whose display's peer label equals `after` (#412).
    pub fn defer_after<H>(
        &mut self,
        displays: &Displays<H>,
        owner: &Owner,
        id: RequestId,
        after: &str,
    ) -> Result<(), String> {
        self.request_for(owner, id)?;
        let after_clean = after.trim();
        if after_clean.is_empty() {
            return Err("after peer label is required".into());
        }
        let moved = self
            .queue
            .defer_after(id, owner, after_clean.to_string(), |other| {
                peer_label(displays, other) == after_clean
            });
        if !moved {
            return Err(format!(
                "no queued request found for peer \"{after_clean}\" to defer behind"
            ));
        }
        self.tick();
        Ok(())
    }

    pub fn end_display(&mut self, display: DisplayId) {
        self.queue.end_display(display, self.now());
        self.forget_terminal(|owner| owner.display == display);
        self.tick();
    }

    pub fn disconnect(&mut self, connection: u64) {
        self.queue.disconnect(connection, self.now());
        self.forget_terminal(|owner| owner.connection == connection);
        self.tick();
    }

    /// Forget what `matches`' requests came to, except a front request a
    /// call has yet to read.
    pub(super) fn forget_terminal(&mut self, matches: impl Fn(&Owner) -> bool) {
        let terminal: Vec<_> = self
            .queue
            .requests()
            .filter(|r| r.status.terminal() && matches(&r.owner) && !r.unread())
            .map(|r| r.id)
            .collect();
        for id in terminal {
            self.queue.forget(id);
        }
    }

    /// Whether a call waiting on `id` should keep waiting: for the user's
    /// answer, or, once allowed, for its turn and its run. A request that
    /// only asked for approval has its answer once allowed.
    pub fn awaits(&self, id: RequestId, paused: bool) -> bool {
        let Some(r) = self.queue.request(id) else {
            return false;
        };
        match r.status {
            Status::Queued if paused => false,
            Status::Queued if r.front => r.attached(),
            Status::Queued if self.queue.grant().is_some() => self.plans.contains_key(&id),
            Status::Queued => self.asks(id) || self.mode_waits(id),
            Status::Running | Status::Stopping(_) => true,
            _ => false,
        }
    }
}
