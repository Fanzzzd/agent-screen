use super::{
    DisplayId, Displays, EndReason, GivenBack, Home, Origin, Ticket, WindowId, WindowTarget,
};
use crate::access::{Authority, Refusal};
#[cfg(not(test))]
use crate::prelude::*;
use crate::request::NamedWindow;
use crate::stranding::HomePosition;

impl<H> Displays<H> {
    /// The Handovers of ended display `id` to send home now, when its end
    /// reason returns them. The caller gives each back, as the user's Take
    /// Back would, right before moving it, so the others stay recorded
    /// until their turn. The agent's own windows stay for review. A
    /// Handover that then can't leave goes back through
    /// `give_back_failed`, and the dismissal plan returns it later.
    pub fn handovers_at_end(&self, id: DisplayId) -> Vec<WindowTarget> {
        self.get(id)
            .filter(|d| d.ended.is_some_and(EndReason::returns_handovers))
            .map(crate::model::Display::handovers)
            .unwrap_or_default()
    }

    /// Claim one of the user's windows as a Handover, if `authority` still
    /// allows it, in one step with the check, so a Take Back while it
    /// moves knows its home. The ticket remembers what the claim changed:
    /// `abandon_hand_over` puts it back if the move doesn't happen, and
    /// `commit_hand_over` finishes it once the window is there.
    pub fn hand_over(
        &mut self,
        id: DisplayId,
        target: WindowTarget,
        authority: &Authority,
        home: Option<Home>,
    ) -> Result<Ticket, Refusal> {
        self.may_hand_over(id, target, authority)?;
        // From the Transit Display: the home it had before (ADR 0031).
        let home = self.transit.home_of(target.window_id).cloned().or(home);
        let revokes = self.access(id).map_or(0, |a| a.revokes);
        let d = self.get_mut(id).ok_or(Refusal::Ended)?;
        let before = d.records.get(&target.window_id).cloned();
        let was_returned = d.returned.contains(&target.window_id);
        if authority.consented() {
            d.claim_proven(target, Origin::HandedOver, home);
        } else {
            d.claim(target, Origin::HandedOver, home);
        }
        d.handover_serial += 1;
        let serial = d.handover_serial;
        d.handing_over.insert(target.window_id, serial);
        self.publish_recorded_owners();
        Ok(Ticket {
            serial,
            target,
            authority: authority.clone(),
            revokes,
            before,
            was_returned,
        })
    }

    /// Whether the record is still the one this ticket made: a Take Back
    /// or another hand-over since replaced it.
    fn still_ours(&self, id: DisplayId, ticket: &Ticket) -> bool {
        self.get(id).is_some_and(|d| {
            d.handing_over.get(&ticket.target.window_id) == Some(&ticket.serial)
                && d.records
                    .get(&ticket.target.window_id)
                    .is_some_and(|r| r.target == ticket.target)
                && !self.returned_now(id, ticket)
        })
    }

    fn returned_now(&self, id: DisplayId, ticket: &Ticket) -> bool {
        self.get(id)
            .is_some_and(|d| d.returned.contains(&ticket.target.window_id))
    }

    /// Right before the window moves: whether the hand-over still stands.
    /// A Takeover, the display ending, the user taking the window back or,
    /// for a grant, a revoke since the claim all stop it; the caller then
    /// calls `abandon_hand_over`. Changes nothing.
    pub fn confirm_hand_over(
        &self,
        id: DisplayId,
        target: WindowTarget,
        ticket: &Ticket,
    ) -> Result<(), Refusal> {
        let d = self.get(id).ok_or(Refusal::Ended)?;
        if ticket.authority == Authority::User {
            return Ok(());
        }
        if !d.is_live() {
            return Err(Refusal::Ended);
        }
        if d.takeover {
            return Err(Refusal::Takeover);
        }
        if target != ticket.target || !self.still_ours(id, ticket) {
            return Err(Refusal::Excluded);
        }
        if let Authority::Grant { bundle_id } = &ticket.authority
            && self
                .access(id)
                .is_none_or(|a| a.revokes != ticket.revokes || !a.covers(bundle_id.as_deref()))
        {
            return Err(Refusal::NotGranted);
        }
        Ok(())
    }

    /// The window is on the display: the user's own Hand Over, or their
    /// word for it, brings it back under Window Access. `gave` names the
    /// window when the user gave it with Give, from the Viewer or the Help
    /// Card: that Handover also answers the display's open Help Request
    /// (ADR 0015). A Window Request's Hand Over, a drag or a window opened
    /// from a launcher (ADR 0007) passes None. False when a Take Back or
    /// another hand-over came first; that one stands.
    pub fn commit_hand_over(
        &mut self,
        id: DisplayId,
        ticket: &Ticket,
        gave: Option<NamedWindow>,
    ) -> bool {
        if !self.still_ours(id, ticket) {
            return false;
        }
        if let Some(d) = self.get_mut(id) {
            d.handing_over.remove(&ticket.target.window_id);
        }
        if matches!(ticket.authority, Authority::User | Authority::Once) {
            if let Some(access) = self.access_mut(id) {
                access.excluded.remove(&ticket.target.window_id);
            }
            // The user explicitly handed the window over again: clear stale
            // take-back marks on the session's other displays (live and Review)
            // too (#413).
            if let Some(key) = self
                .get(id)
                .and_then(|d| d.owner_session())
                .map(str::to_owned)
            {
                for d in &mut self.list {
                    if d.id != id && d.owner_session() == Some(key.as_str()) {
                        d.returned.remove(&ticket.target.window_id);
                        d.returned_records.remove(&ticket.target.window_id);
                    }
                }
            }
        }
        if let Some(window) = gave.filter(|_| ticket.authority == Authority::User) {
            self.user_gave(id, window);
        }
        // Off any display no session holds for good: a record it had there
        // would follow it when the user dismisses that display (ADR 0017).
        let window = ticket.target.window_id;
        for d in &mut self.list {
            if d.id != id && d.is_unheld() && self.transit.display != Some(d.id) {
                d.forget(window);
            }
        }
        // Off the Transit Display for good (ADR 0031).
        if self.transit.leave(window).is_some()
            && let Some(t) = self.transit.display
            && t != id
            && let Some(d) = self.get_mut(t)
        {
            d.forget(window);
        }
        self.publish_recorded_owners();
        true
    }

    /// The window left the Dock. Its recovery frame belongs to the layout
    /// seen during recovery, which may differ from the one at claim time.
    pub fn note_docked(&mut self, id: DisplayId, ticket: &Ticket, position: HomePosition) {
        if !self.still_ours(id, ticket) {
            return;
        }
        if let Some(r) = self
            .get_mut(id)
            .and_then(|d| d.records.get_mut(&ticket.target.window_id))
        {
            r.home = Some(position.home(None, true));
        }
    }

    /// The handed-over window came from macOS Space `space`, not the
    /// display's (#413): it goes back there with its frame.
    pub fn note_space(&mut self, id: DisplayId, ticket: &Ticket, space: u64) {
        if !self.still_ours(id, ticket) {
            return;
        }
        if let Some(home) = self
            .get_mut(id)
            .and_then(|d| d.records.get_mut(&ticket.target.window_id))
            .and_then(|r| r.home.as_mut())
        {
            home.space = Some(space);
        }
    }

    /// The window didn't move: put back what the claim changed, unless a
    /// Take Back or another hand-over has replaced it since.
    pub fn abandon_hand_over(&mut self, id: DisplayId, ticket: &Ticket) {
        if !self.still_ours(id, ticket) {
            return;
        }
        let Some(d) = self.get_mut(id) else { return };
        let window = ticket.target.window_id;
        d.handing_over.remove(&window);
        match ticket.before.clone() {
            Some(record) => {
                d.records.insert(window, record);
                d.bump_record_serial(window);
            }
            None => d.forget(window),
        }
        if ticket.was_returned {
            d.returned.insert(window);
        }
        self.publish_recorded_owners();
    }

    /// Give a Handover back to the user on their word, as Take Back does.
    /// Only a window the user handed over: never one the agent opened or
    /// placed. Returns what the give-back changed, with the record's home.
    pub fn return_handover(
        &mut self,
        id: DisplayId,
        window: WindowId,
    ) -> Result<GivenBack, String> {
        let d = self
            .get_mut(id)
            .ok_or_else(|| "the display has ended".to_string())?;
        let record = d
            .records
            .get(&window)
            .filter(|r| r.origin == Origin::HandedOver)
            .cloned()
            .ok_or_else(|| {
                format!(
                    "window {window} isn't a Handover on this display; only windows the user handed over go back this way"
                )
            })?;
        self.give_back(id, record.target)
            .ok_or_else(|| "the display has ended".to_string())
    }

    /// The user takes a window back from display `id`, as Take Back does:
    /// it leaves the records for good, and its app becomes the user's on
    /// every display of the session. No Window Access of the session covers
    /// the window again until the user says so for it.
    /// A Review Display counts too: its session's grant and live displays
    /// still hear of it while the session goes on (ADR 0016).
    pub fn give_back(&mut self, id: DisplayId, target: WindowTarget) -> Option<GivenBack> {
        self.release_from_session(id, target);
        let mut out = self.get_mut(id)?.give_back(target);
        // The user's again: no session takes a turn at it or gets it back
        // (ADR 0030).
        self.turns.forget(target.window_id);
        if self.transit.display == Some(id) {
            out.transit = self.transit.leave(target.window_id);
        }
        self.publish_recorded_owners();
        Some(out)
    }

    pub(super) fn release_from_session(&mut self, id: DisplayId, target: WindowTarget) {
        if let Some(key) = self
            .get(id)
            .and_then(|d| d.owner_session())
            .map(str::to_owned)
        {
            let live = self.of_session(&key);
            if !live.is_empty()
                && let Some(session) = self.sessions.get_mut(&key)
            {
                session.access.excluded.insert(target.window_id);
            }
            for other in live {
                if other != id
                    && let Some(d) = self.get_mut(other)
                    && d.started.remove(&target.pid)
                {
                    d.released.insert(target.pid);
                }
            }
        }
    }
}
