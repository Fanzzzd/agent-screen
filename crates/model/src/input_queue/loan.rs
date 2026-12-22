use super::{Owner, PopupHold, Queue, Request, RequestId, Status, Stop};
use crate::popup_hold::{self, Held, Input, Next};

impl Queue {
    /// Fail waiting requests before dispatch. The predicate knows whether
    /// the current grant admits the owner, including a display-scoped Allow.
    pub(super) fn refuse_waiting(
        &mut self,
        now: u64,
        mut refuse: impl FnMut(RequestId, bool) -> bool,
    ) -> bool {
        let count = self.waiting.len();
        self.waiting.retain(|id| {
            let Some(r) = self.requests.get_mut(id) else {
                return false;
            };
            let admitted = self.grant.as_ref().is_some_and(|g| g.admits(&r.owner));
            if refuse(*id, admitted) {
                r.end_unrun(Status::Stopped(Stop::Failed), now);
                return false;
            }
            true
        });
        self.waiting.len() != count
    }

    /// FIFO among eligible requests. A Takeover cannot block other sessions.
    pub fn start(&mut self, now: u64) -> Option<RequestId> {
        self.start_if(now, |_| true)
    }

    /// Refuse an ineligible plan before recording a loan. A grant that
    /// never moved the pointer must not restore it when it ends.
    pub(super) fn start_if(
        &mut self,
        now: u64,
        eligible: impl FnOnce(RequestId) -> bool,
    ) -> Option<RequestId> {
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
        if !eligible(id) {
            r.end_unrun(Status::Stopped(Stop::Failed), now);
            self.refresh_idle(now);
            self.tick(now);
            return None;
        }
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

    /// The front request `id` ran to its end (`completed`) or could not.
    /// `sent` says whether any of its input went out, None when its run
    /// can't tell. One still queued can only fail, with nothing sent: its
    /// run ended first, as when it lapsed or the window under its click
    /// changed. One stopped while it ran, as when its owner left, stays
    /// stopped for that reason, and its run still says what it sent.
    pub fn finish_front(
        &mut self,
        id: RequestId,
        completed: bool,
        sent: Option<bool>,
        now: u64,
    ) -> bool {
        let Some(r) = self.requests.get_mut(&id) else {
            return false;
        };
        if !r.front {
            return false;
        }
        let ends = match r.status {
            Status::Running => true,
            Status::Queued => !completed,
            Status::Stopped(_) if r.sent.is_none() => {
                r.sent = sent;
                return sent.is_some();
            }
            _ => false,
        };
        if !ends {
            return false;
        }
        r.sent = if r.status == Status::Queued {
            Some(false)
        } else {
            sent
        };
        r.status = if completed {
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
    pub(super) fn drop_fronts(&mut self, owner: &Owner) {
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
        r.sent = Some(input == Input::Sent);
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

    /// The running loan could not be carried out. `finish` then reports it
    /// stopped, not completed.
    pub fn fail(&mut self, id: RequestId) {
        if self.active == Some(id) {
            self.stop_active(Stop::Failed);
        }
    }
}
