use super::{
    Grant, GrantEnd, IDLE_MS, Opened, Owner, PopupHold, Queue, Request, RequestId, Status, Stop,
};
use crate::autonomy::Mode;
use crate::model::DisplayId;
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeSet;

impl Queue {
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

    /// The grant's hold as it is, one that is over included: until the
    /// grant has ended, nothing of another session starts in it.
    pub(super) fn held(&self) -> Option<&PopupHold> {
        self.grant.as_ref()?.popup.as_ref()
    }

    /// The hold is over. The grant ends with it in the next `tick`, or
    /// once the loan that still runs is over, and until then nothing new
    /// starts in it (`covered`).
    pub(super) fn end_hold(&mut self) {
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
    /// `pending_end` carries the restoration obligation even when another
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
    pub(super) fn covered(&self, r: &Request) -> bool {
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

    pub(super) fn refresh_idle(&mut self, now: u64) {
        let busy = self.active.is_some() || self.waiting().any(|r| self.covered(r));
        if let Some(grant) = self.grant.as_mut() {
            if busy {
                grant.idle_since_ms = None;
            } else {
                grant.idle_since_ms.get_or_insert(now);
            }
        }
    }

    pub(super) fn stop_active(&mut self, why: Stop) {
        if let Some(id) = self.active
            && let Some(r) = self.requests.get_mut(&id)
            && (r.status == Status::Running
                || (why == Stop::User && matches!(r.status, Status::Stopping(_))))
        {
            r.status = Status::Stopping(why);
        }
    }

    pub(super) fn remove_owners(&mut self, matches: impl Fn(&Owner) -> bool, why: Stop, now: u64) {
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
