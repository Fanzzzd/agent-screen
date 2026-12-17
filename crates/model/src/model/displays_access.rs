use super::{AgentPointer, DisplayId, Displays, WindowTarget};
use crate::access::{Access, Authority, Refusal};
#[cfg(not(test))]
use crate::prelude::*;

impl<H> Displays<H> {
    /// The Window Access of the session using display `id`, which covers
    /// all its displays. None for a Review Display or one the user made.
    pub fn access(&self, id: DisplayId) -> Option<&Access> {
        let key = self.get(id)?.session()?;
        self.sessions.get(key).map(|s| &s.access)
    }

    pub fn access_mut(&mut self, id: DisplayId) -> Option<&mut Access> {
        let key = self.get(id)?.session()?.to_string();
        self.sessions.get_mut(&key).map(|s| &mut s.access)
    }

    /// Whether another session's display, or a display no session uses,
    /// holds this window: in its records, or as a window of an app its
    /// session started that the user didn't make, take back or give to
    /// another session (ADR 0017). Window
    /// Access never reaches such a window. The session's own other
    /// displays don't count: moving a window between them is a Placement
    /// (ADR 0016).
    /// The Transit Display doesn't count: a window there is the user's
    /// (ADR 0031).
    pub fn owned_elsewhere(&self, id: DisplayId, target: WindowTarget) -> bool {
        self.list
            .iter()
            .filter(|d| d.id != id && !self.same_session(id, d.id))
            .filter(|d| self.transit.display != Some(d.id))
            // A display no session holds keeps no window from an agent: its
            // windows are the user's (ADR 0017).
            .filter(|d| !d.is_unheld())
            .any(|d| d.holds(target))
    }

    /// Whether `authority` lets one of the user's windows go onto display
    /// `id` now. Checked again when the window is claimed, so a revoke, a
    /// Takeover or the display ending in between wins.
    pub fn may_hand_over(
        &self,
        id: DisplayId,
        target: WindowTarget,
        authority: &Authority,
    ) -> Result<(), Refusal> {
        let d = self.get(id).ok_or(Refusal::Ended)?;
        if self
            .list
            .iter()
            .any(|d| d.handing_over.contains_key(&target.window_id))
        {
            return Err(Refusal::Busy);
        }
        if *authority == Authority::User {
            return Ok(());
        }
        if !d.is_live() {
            return Err(Refusal::Ended);
        }
        if d.takeover {
            return Err(Refusal::Takeover);
        }
        if self.owned_elsewhere(id, target) {
            return Err(Refusal::Elsewhere);
        }
        if *authority == Authority::Recover
            && self
                .access(id)
                .is_some_and(|a| a.excluded.contains(&target.window_id))
        {
            return Err(Refusal::Excluded);
        }
        if let Authority::Grant { bundle_id } = authority {
            let access = self.access(id).ok_or(Refusal::Ended)?;
            if access.excluded.contains(&target.window_id) {
                return Err(Refusal::Excluded);
            }
            if !access.covers(bundle_id.as_deref()) {
                return Err(Refusal::NotGranted);
            }
        }
        Ok(())
    }

    /// Of the user's windows of an app, front to back with their bundle
    /// ids, the one the session's grant may take now.
    pub fn grantable(
        &self,
        id: DisplayId,
        candidates: &[(WindowTarget, Option<String>)],
        subject: impl Fn(super::WindowId, Option<&str>) -> crate::autonomy::Subject,
        unrestricted: bool,
    ) -> Option<usize> {
        candidates.iter().position(|(target, bundle_id)| {
            let authority = Authority::Grant {
                bundle_id: bundle_id.clone(),
            };
            self.may_hand_over(id, *target, &authority).is_ok()
                && authority
                    .check_grant(target.window_id, &subject, unrestricted)
                    .is_ok()
        })
    }

    pub fn point(&mut self, id: DisplayId, x: f64, y: f64, click: bool) {
        if let Some(d) = self.get_mut(id) {
            let seq = d.pointer.map_or(0, |p| p.seq) + 1;
            d.pointer = Some(AgentPointer { x, y, click, seq });
        }
    }
}
