use super::{DisplayId, Displays, EndReason, Origin, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;
use crate::transit::{Dest, InTransit, ReturnCause, dest};

/// A complete batch of returning Handovers before the physical window probe.
#[derive(PartialEq, Eq)]
pub struct TransitCandidate {
    id: DisplayId,
    lifetime: u64,
    records: u64,
    moves: u64,
    targets: Vec<WindowTarget>,
}

impl<H> Displays<H> {
    /// Only an ended session's entire display can become the Transit Display.
    /// Targets follow the record order of `handovers_at_end`.
    pub fn transit_candidate(
        &self,
        id: DisplayId,
        targets: &[WindowTarget],
    ) -> Option<TransitCandidate> {
        let d = self.get(id)?;
        if !self.transit.enabled
            || !self.transit.vacant()
            || !d.is_virtual()
            || d.owner.is_none()
            || !d.ended.is_some_and(EndReason::returns_handovers)
            || d.keyboard_borrowed()
            || d.takeover
            || !d.started.is_empty()
            || !d.handing_over.is_empty()
            || !d.returned.is_empty()
            || !d.given.is_empty()
            || self.turn_waits_on(id)
            || targets.is_empty()
            || d.records.len() != targets.len()
        {
            return None;
        }
        for (record, &target) in d.records.values().zip(targets) {
            let w = target.window_id;
            if record.target != target
                || record.origin != Origin::HandedOver
                || record.left
                || dest(
                    true,
                    ReturnCause::SessionStopped,
                    record.home.as_ref(),
                    true,
                ) != Dest::Transit
                || self
                    .list
                    .iter()
                    .any(|other| other.id != id && other.records.contains_key(&w))
                || self.turns.slot(w).is_some_and(|s| {
                    s.holder != id
                        || s.pid != target.pid
                        || s.moving
                        || s.away.is_some()
                        || !s.waiters.is_empty()
                })
            {
                return None;
            }
        }
        Some(TransitCandidate {
            id,
            lifetime: d.lifetime,
            records: d.next_record_serial,
            moves: self.turns.move_epoch(id),
            targets: targets.to_vec(),
        })
    }

    /// Recheck after probing the display by geometry alone. On success the
    /// handle and claims stay in place, with a new, sessionless lifetime.
    /// A refusal leaves all records untouched for ordinary return.
    pub fn park_in_transit(
        &mut self,
        candidate: &TransitCandidate,
        physical: &[WindowTarget],
        since_ms: u64,
    ) -> bool {
        let id = candidate.id;
        if physical.len() != candidate.targets.len()
            || !candidate.targets.iter().all(|t| physical.contains(t))
            || self.transit_candidate(id, &candidate.targets).as_ref() != Some(candidate)
        {
            return false;
        }
        let Some(index) = self.list.iter().position(|d| d.id == id) else {
            return false;
        };
        for &target in &candidate.targets {
            self.release_from_session(id, target);
        }
        self.turns.display_removed(id);
        let old = self.list.remove(index);
        let from_label = old.label();
        let size = (old.width, old.height);
        let mut display = self.new_virtual(id, old.name, size, None, old.handle);
        for record in old.records.into_values() {
            display.claim(record.target, Origin::HandedOver, record.home.clone());
            self.transit.arrive(
                id,
                InTransit {
                    target: record.target,
                    home: record.home,
                    from_label: from_label.clone(),
                    since_ms,
                },
            );
        }
        self.list.push(display);
        self.publish_recorded_owners();
        true
    }
}
