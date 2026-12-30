use super::{HeldElement, HeldPopup, InputQueue, Plan};
use crate::autonomy::ModeWait;
use crate::glow::place;
use crate::input_queue::{GrantEnd, Owner, RequestId, Status, Stop};
use crate::model::DisplayId;
use crate::popup_hold::{self, Transient};
#[cfg(not(test))]
use crate::prelude::*;
use core::sync::atomic::Ordering;

impl InputQueue {
    /// The loan `id` of `owner` ran, and its call read how it ended. The
    /// result goes, so the same press made again is a new request, not
    /// this one's answer. The session declares itself done unless it has
    /// more waiting, so its grant ends and the pointer and front app go
    /// back without the 30 seconds' wait.
    pub fn loan_done(&mut self, owner: &Owner, id: RequestId) {
        if self.queue.request(id).is_some_and(|r| {
            &r.owner == owner && matches!(r.status, Status::Completed | Status::Stopped(_))
        }) {
            self.queue.forget(id);
        }
        // Done once nothing of the session's waits or runs, on any of its
        // displays.
        if !self.queue.waiting().any(|r| r.owner.same_session(owner))
            && !self
                .queue
                .active()
                .is_some_and(|r| r.owner.same_session(owner))
        {
            let now = self.now();
            self.queue.done(owner, now);
        }
        self.tick();
    }

    /// The next loan to run, if the grant allows one now.
    pub fn start_loan(&mut self) -> Option<(RequestId, Plan)> {
        if self.queue.pending_end().is_some() || self.geometry.changing() {
            return None;
        }
        let now = self.now();
        // Allow can replace a mode grant while a right click waits.
        let can_hold = self.grant_can_hold_popup();
        let Some(id) = self.queue.start_if(now, |id| {
            if !can_hold && self.plans.get(&id).is_some_and(Plan::needs_popup_hold) {
                self.failures
                    .insert(id, crate::real_click::NO_MENU_CLICK.into());
                return false;
            }
            true
        }) else {
            self.tick();
            return None;
        };
        // In a held grant this is its session's next input, and may close
        // the pop-up.
        if let Some(held) = self.held.as_mut() {
            held.acted = true;
        }
        let plan = self.plans.get(&id).cloned();
        self.follow_grant();
        if let (Some(plan), Some(request)) = (&plan, self.queue.request(id)) {
            self.ran
                .push((id, request.owner.display, plan.clone().without_element()));
        }
        if plan.is_none() {
            // Not reachable: a request without a plan is never attached.
            self.queue.fail(id);
            self.queue.finish_unsent(id, now);
        }
        self.tick();
        plan.map(|plan| (id, plan))
    }

    /// The executor let go of everything the loan held. `failure` says why
    /// it could not carry the loan out, if it couldn't, and `sent` whether
    /// it sent anything: a loan refused before its press sent nothing, and
    /// leaves a pop-up hold it ran under on (`Queue::finish_unsent`).
    pub fn finish_loan(&mut self, id: RequestId, failure: Option<String>, sent: bool) {
        if let Some(why) = failure {
            self.queue.fail(id);
            // AIM_GONE tells the caller that nothing was sent. A pop-up
            // can also disappear between clicks of a double-click.
            let why = if sent && why == crate::open_menu::AIM_GONE {
                crate::open_menu::AIM_GONE_AFTER_PRESS.into()
            } else {
                why
            };
            self.failures.entry(id).or_insert(why);
        }
        let lost = self
            .failures
            .get(&id)
            .is_some_and(|why| place::is_lost(why));
        let now = self.now();
        if sent {
            self.queue.finish(id, now);
        } else {
            self.queue.finish_unsent(id, now);
        }
        if self
            .queue
            .request(id)
            .is_some_and(|r| self.queue.owner(r.owner.display) != Some(&r.owner))
        {
            // End/disconnect retained the active record only until release.
            self.queue.forget(id);
        }
        if lost {
            self.glow_lost();
        }
        self.finish_unattended_loan(id);
        self.tick();
    }

    /// Capture the submission's popup before the last reader retires its loan.
    pub fn read_submission(&mut self, id: RequestId) -> Option<(Transient, bool)> {
        let popup = self.popup_of(id);
        self.finish_unattended_loan(id);
        popup
    }

    pub(super) fn finish_unattended_loan(&mut self, id: RequestId) {
        let Some(r) = self
            .queue
            .request(id)
            .filter(|r| r.status.terminal() && !r.attached())
        else {
            return;
        };
        let started = r.times.started.is_some();
        let refused = !started && r.status == Status::Stopped(Stop::Failed);
        match self.plans.get(&id) {
            Some(Plan::Click(_) | Plan::MenuItem(_) | Plan::Direct(_)) if started || refused => {
                let owner = r.owner.clone();
                self.loan_done(&owner, id);
            }
            // The same drag made again is a new request, as nothing of this
            // one was sent.
            Some(Plan::Drag(_)) if refused => {
                self.queue.forget(id);
            }
            _ => {}
        }
    }

    /// The running real click `id` opened `popup` of app `pid`: in a grant
    /// the Autonomy Mode opened, the grant is held open for it once the
    /// loan is over (`popup_hold::after_click`, ADR 0028). Call it before
    /// `finish_loan`. Whether the grant is held.
    pub fn popup_opened(&mut self, id: RequestId, pid: i32, popup: Transient) -> bool {
        let now = self.now();
        let held = self
            .queue
            .grant()
            .map(|grant| grant.opened)
            .is_some_and(|by| match popup_hold::after_click(Some(&popup), by, now) {
                popup_hold::After::Hold { until } => self.queue.hold_popup(id, popup.window, until),
                popup_hold::After::Restore => false,
            });
        self.opened.insert(id, (popup, held));
        if held {
            self.held = Some(HeldPopup {
                request: id,
                pid,
                window: popup.window,
                acted: false,
            });
        }
        held
    }

    /// The session sent an input to the display whose pop-up real click
    /// `request` opened: from now on the pop-up may have closed by it.
    fn popup_acted(&mut self, request: RequestId) {
        if let Some(held) = self.held.as_mut().filter(|held| held.request == request) {
            held.acted = true;
        }
    }

    /// The pop-up the grant was held for, once: read as the grant ends,
    /// before the user's front app is put back.
    pub fn take_held(&mut self) -> Option<HeldPopup> {
        self.held.take()
    }

    /// The pop-up real click `id` opened, and whether it held the grant.
    pub fn popup_of(&self, id: RequestId) -> Option<(Transient, bool)> {
        self.opened.get(&id).copied()
    }

    /// The session's next input on the display whose pop-up real click
    /// `request` opened is over, one that took no loan: it was `next`, it
    /// sent something or nothing (`sent`), and a pop-up of the held app
    /// was open after it or not (`open_after`). The pop-up may have closed
    /// by it, and the hold ends or goes on by it (`Queue::next_input`).
    /// Whether the hold ended.
    pub fn next_input(
        &mut self,
        request: RequestId,
        next: popup_hold::Next,
        sent: bool,
        open_after: bool,
    ) -> bool {
        self.popup_acted(request);
        let input = if sent {
            popup_hold::Input::Sent
        } else {
            popup_hold::Input::Nothing
        };
        let now = self.now();
        let ended = self.queue.next_input(request, next, input, open_after, now);
        self.tick();
        ended
    }

    /// The pop-up the hold of real click `request` is for left the screen,
    /// and `successor` is a pop-up its app opened since the click, if any
    /// (`Queue::popup_gone`). Whether the hold ended.
    pub fn popup_gone(&mut self, request: RequestId, successor: Option<u32>) -> bool {
        let now = self.now();
        let ended = self.queue.popup_gone(request, successor, now);
        if !ended
            && let Some(window) = self
                .queue
                .popup_hold()
                .filter(|hold| hold.request == request)
                .map(|hold| hold.window)
            && let Some(held) = self.held.as_mut().filter(|held| held.request == request)
        {
            held.window = window;
        }
        self.tick();
        ended
    }

    /// A grant that ended and waits for the executor's cleanup, once no
    /// loan runs. Call `ended` after restoring.
    pub fn ending(&self) -> Option<GrantEnd> {
        self.queue
            .pending_end()
            .filter(|_| self.queue.active().is_none())
    }

    pub fn ended(&mut self, end: GrantEnd) {
        self.queue.acknowledge_end(end.id);
        // The next grant starts with no pop-up of the last one's.
        self.held = None;
        self.tick();
    }

    pub fn approve(&mut self, approval: u64) -> bool {
        let approved = &self.approved;
        let changed = self
            .queue
            .allow_matching(approval, self.now(), |id| !approved.contains(&id));
        self.tick();
        changed
    }

    /// "Let the agent continue" on `display`'s "Waiting for your mouse" line:
    /// opens a user grant only for `display`'s non-protected waiting requests.
    pub fn approve_hands(&mut self, display: DisplayId, approval: u64) -> bool {
        let changed = self.queue.allow_hands(display, approval, self.now());
        self.tick();
        changed
    }

    /// Ask rules out a hold for every waiting click, even before a grant
    /// opens. In Auto or YOLO a manual Allow rules it out only for the
    /// requests it admits. Neither case can wait for dispatch: a later
    /// mode grant must not revive the click.
    fn stop_clicks_without_popup_hold(&mut self) -> bool {
        let ask = !(self.gate.mode)().acts();
        if !ask && (self.queue.grant().is_none() || self.queue.mode_grant().is_some()) {
            return false;
        }
        self.queue.refuse_waiting(self.now(), |id, admitted| {
            if (ask || admitted) && self.plans.get(&id).is_some_and(Plan::needs_popup_hold) {
                self.failures
                    .insert(id, crate::real_click::NO_MENU_CLICK.into());
                return true;
            }
            false
        })
    }

    pub fn decline(&mut self, approval: u64) {
        let approved = &self.approved;
        self.queue
            .decline_matching(approval, self.now(), |id| !approved.contains(&id));
        self.tick();
    }

    pub fn revoke(&mut self) {
        self.queue.user_input();
        self.approved.clear();
        self.tick();
    }

    /// Stop the open grant and restore the user's pointer and front app.
    pub fn stop(&mut self) {
        self.queue.stop();
        self.approved.clear();
        self.tick();
    }

    /// The Red Glow no longer covers what the open grant started under, or
    /// nothing proves that it does. The grant ends as with `stop`, whoever
    /// opened it, and with it every request that could run without the user
    /// saying so again: one that waited must not act on whatever is on
    /// screen once the glow is back. A request still on its card stays.
    pub fn glow_lost(&mut self) {
        if let Some(id) = self.queue.active().map(|r| r.id) {
            self.failures
                .entry(id)
                .or_insert_with(|| place::NOT_SHOWN.into());
        }
        let dropped: Vec<RequestId> = self
            .queue
            .waiting()
            .filter(|r| self.queue.grant_covers(r) || self.runs_by_mode(r.id))
            .map(|r| r.id)
            .collect();
        self.queue
            .refuse_waiting(self.now(), |id, _| dropped.contains(&id));
        for id in dropped {
            self.failures.insert(id, place::DROPPED.into());
        }
        self.stop();
    }

    /// The session is done with real input, on every display it has.
    pub fn done(&mut self, owner: &Owner) {
        let pending: Vec<_> = self
            .queue
            .waiting()
            .filter(|r| r.owner.same_session(owner))
            .map(|r| (r.id, r.owner.clone()))
            .collect();
        for (id, request_owner) in pending {
            self.queue.withdraw(id, &request_owner, self.now());
        }
        // Done with a pop-up it held the front for, too.
        if let Some(request) = self
            .queue
            .popup_hold()
            .filter(|hold| hold.owner.same_session(owner))
            .map(|hold| hold.request)
        {
            self.queue.release_popup(request, self.now());
        }
        self.queue.done(owner, self.now());
        self.forget_terminal(|request_owner| request_owner.same_session(owner));
        self.tick();
    }

    /// `window` went from `display` to another Agent Session, on the
    /// user's word or by Window Turn (ADR 0017, ADR 0030): that display's requests aimed at it stop, a queued one
    /// at once and a running one once its loan lets go. Returns how many.
    pub fn window_given(&mut self, display: DisplayId, window: u32) -> usize {
        let aimed: Vec<(RequestId, Owner)> = self
            .queue
            .waiting()
            .chain(self.queue.active())
            .filter(|r| r.owner.display == display)
            .filter(|r| self.plans.get(&r.id).is_some_and(|p| p.touches(window)))
            .map(|r| (r.id, r.owner.clone()))
            .collect();
        let now = self.now();
        let mut stopped = 0;
        for (id, owner) in aimed {
            if self.queue.withdraw(id, &owner, now) {
                self.failures
                    .insert(id, "this window went to another agent session".into());
                stopped += 1;
            }
        }
        self.tick();
        stopped
    }

    pub fn takeover(&mut self, display: DisplayId, user: bool) {
        self.queue.takeover(display, user, self.now());
        self.tick();
    }

    /// Returns whether the presentation needs a refresh. While a grant is
    /// open the once-a-second shell tick updates elapsed time too.
    pub fn tick(&mut self) -> bool {
        let was = self.queue.grant().map(|grant| grant.id);
        let stopped = self.stop_clicks_without_popup_hold();
        let admitted: Vec<_> = self
            .queue
            .waiting()
            .filter(|r| self.queue.grant_covers(r))
            .map(|r| r.id)
            .collect();
        self.approved.extend(admitted);
        self.queue.tick(self.now());
        self.geometry.set_held(self.holds_geometry());
        let queue = &self.queue;
        self.approved.retain(|id| {
            queue
                .request(*id)
                .is_some_and(|r| r.status == Status::Queued)
        });
        let requests = &self.queue;
        self.plans.retain(|id, _| requests.request(*id).is_some());
        self.fronts.retain(|id, _| requests.request(*id).is_some());
        for ended in requests.requests().filter(|r| r.status.terminal()) {
            let plan = self.plans.get_mut(&ended.id).and_then(Plan::held);
            let front = self.fronts.get_mut(&ended.id);
            for held in plan
                .into_iter()
                .chain(front.and_then(|f| f.element.as_mut()))
            {
                *held = HeldElement::default();
            }
        }
        self.outcomes
            .retain(|id, _| requests.request(*id).is_some());
        self.previews.retain(|id| {
            requests
                .request(*id)
                .is_some_and(|r| r.status == Status::Queued)
        });
        self.failures
            .retain(|id, _| requests.request(*id).is_some());
        self.opened.retain(|id, _| requests.request(*id).is_some());
        self.changed
            .retain(|owner, _| requests.owner(owner.display) == Some(owner));
        self.walls.retain(|id, _| requests.request(*id).is_some());
        self.waits.retain(|id, _| requests.request(*id).is_some());
        // Every change to the queue ends here, so what the queue noted
        // just now gets the wall clock's time now.
        let now = (self.gate.wall_ms)();
        for r in requests.requests() {
            let walls = self.walls.entry(r.id).or_default();
            let stamp = |wall: &mut Option<u64>, noted: Option<u64>| {
                if noted.is_none() {
                    *wall = None;
                } else if wall.is_none() {
                    *wall = Some(now);
                }
            };
            stamp(&mut walls.asked, Some(r.times.asked));
            stamp(&mut walls.allowed, r.times.allowed);
            stamp(&mut walls.started, r.times.started);
            stamp(&mut walls.ended, r.times.ended);
        }
        let ok = self.queue.active().is_some_and(|r| {
            self.queue.may_send(r.id, &r.owner)
                && (!self.plans.get(&r.id).is_some_and(Plan::needs_popup_hold)
                    || self.grant_can_hold_popup())
        });
        self.loan_ok.store(ok, Ordering::Relaxed);
        let queue = &self.queue;
        self.front_stops.retain(|id, stop| {
            let goes = queue.front_may_send(*id);
            if !goes {
                stop.store(true, Ordering::Release);
            }
            goes
        });
        self.follow_grant();
        stopped || was.is_some() || self.queue.grant().is_some()
    }

    /// Recheck on each grant change, even after the executor took the loan.
    fn grant_can_hold_popup(&self) -> bool {
        self.queue.mode_grant().is_some() && (self.gate.mode)().acts()
    }

    /// A new grant, or none, starts with no loans run.
    fn follow_grant(&mut self) {
        let grant = self.queue.grant().map(|grant| grant.id);
        if grant != self.ran_grant {
            if self.ran_grant.is_some() && grant.is_none() {
                self.ended_only_direct = !self.ran.is_empty()
                    && self
                        .ran
                        .iter()
                        .all(|(_, _, p)| matches!(p, Plan::Direct(_)));
            } else if grant.is_some() {
                self.ended_only_direct = false;
            }
            self.ran.clear();
            self.ran_grant = grant;
        }
    }

    /// Whether the grant that just ended ran only direct User Display loans,
    /// read once when ending a mode-opened grant so focus stays where the
    /// agent clicked on the user's screen (ADR 0032).
    pub fn take_ended_only_direct(&mut self) -> bool {
        core::mem::take(&mut self.ended_only_direct)
    }

    /// The loans this grant started, oldest first: the last one may still
    /// be running.
    pub fn ran(&self) -> &[(RequestId, DisplayId, Plan)] {
        &self.ran
    }

    /// Whether any request waits for the mode.
    pub fn mode_wanted(&self) -> bool {
        self.queue
            .waiting()
            .any(|r| self.mode_waits(r.id) && r.attached())
    }

    /// The mode opens a grant: no card, no Allow.
    pub fn open_by_mode(&mut self, mode: crate::autonomy::Mode) -> bool {
        let opened = self.queue.open_by_mode(mode, self.now());
        self.set_mode_wait(None);
        self.tick();
        opened
    }

    /// What the mode's last look found, for any request.
    pub fn mode_wait(&self) -> Option<ModeWait> {
        self.waiting_on
    }

    /// A look found `wait` for the requests a call waits for now. One no
    /// call waits for keeps what its last call met. One that
    /// `Blocker::ends_wait` outdates the calls that wait for the mode: only
    /// a new call runs their requests, however soon it clears.
    pub fn set_mode_wait(&mut self, wait: Option<ModeWait>) {
        self.waiting_on = wait;
        let attached: Vec<RequestId> = self
            .queue
            .requests()
            .filter(|r| r.status == Status::Queued && r.attached())
            .map(|r| r.id)
            .collect();
        for id in attached {
            match wait {
                Some(wait) => self.waits.insert(id, wait),
                None => self.waits.remove(&id),
            };
            if self.wait_over(id) {
                self.queue.outdate(id);
            }
        }
    }
}
