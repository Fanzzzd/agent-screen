//! What the next run of the app needs of this one's displays, when it takes
//! them over: an update restarts the app, and the displays stay.

use super::{Display, DisplayId, Displays, EndReason, Owner, Record, WindowId};
#[cfg(not(test))]
use crate::prelude::*;
use crate::transit::InTransit;
use crate::window_turn::Slot;
use alloc::collections::{BTreeMap, BTreeSet};
use serde::{Deserialize, Serialize};

/// The virtual displays, for `Displays::restore`. Open requests, the Agent
/// Pointer and Window Access stay behind: a call that waited fails with the
/// restart, and its agent asks again.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Kept {
    pub displays: Vec<KeptDisplay>,
    turns: BTreeMap<WindowId, Slot>,
    transit: Option<DisplayId>,
    in_transit: Vec<InTransit>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeptDisplay {
    pub id: DisplayId,
    /// A Handover's home can name it, so it stays the same.
    lifetime: u64,
    pub name: String,
    pub size: (f64, f64),
    pub owner: Option<Owner>,
    purpose: Option<String>,
    expect_secs: Option<u64>,
    ended: Option<EndReason>,
    takeover: bool,
    records: Vec<Record>,
    pub started: BTreeSet<i32>,
    returned: BTreeSet<WindowId>,
    returned_records: Vec<Record>,
    user_made: BTreeSet<WindowId>,
    released: BTreeSet<i32>,
    given: BTreeSet<WindowId>,
}

/// The connection of a kept display until its session calls again: no real
/// one has it.
const NO_CONNECTION: u64 = 0;

impl<H> Displays<H> {
    pub fn kept(&self) -> Kept {
        let (transit, in_transit) = self.transit.kept();
        Kept {
            displays: self
                .virtual_displays()
                .map(|d| KeptDisplay {
                    id: d.id,
                    lifetime: d.lifetime,
                    name: d.name.clone(),
                    size: (d.width, d.height),
                    owner: d.owner.clone(),
                    purpose: d.purpose.clone(),
                    expect_secs: d.expect_secs,
                    ended: d.ended,
                    takeover: d.takeover,
                    records: d.records.values().cloned().collect(),
                    started: d.started.clone(),
                    returned: d.returned.clone(),
                    returned_records: d.returned_records.values().cloned().collect(),
                    user_made: d.user_made.clone(),
                    released: d.released.clone(),
                    given: d.given.clone(),
                })
                .collect(),
            turns: self.turns.slots().map(|(&w, s)| (w, s.clone())).collect(),
            transit,
            in_transit,
        }
    }

    /// Take over the last run's displays, each with the handle `handle` has
    /// for it; one without is left out. A session's displays are its own
    /// again on its next call, and until then wait for its client
    /// (`Display::awaits_client`).
    pub fn restore(
        &mut self,
        kept: Kept,
        mut handle: impl FnMut(DisplayId) -> Option<H>,
        now_ms: u64,
    ) {
        for display in kept.displays {
            if let Some(handle) = handle(display.id) {
                self.restore_one(display, handle);
            }
        }
        self.connection_disconnected(NO_CONNECTION, now_ms);
        self.turn_resume(kept.turns, now_ms);
        if let Some(id) = kept.transit.filter(|&id| self.get(id).is_some()) {
            self.transit.restore(id, kept.in_transit, now_ms);
        }
        self.publish_recorded_owners();
    }

    fn restore_one(&mut self, kept: KeptDisplay, handle: H) {
        let title = kept.owner.as_ref().map(|o| o.title.clone());
        let owner = kept.owner.map(|owner| Owner {
            connection: NO_CONNECTION,
            ..owner
        });
        let key = owner.as_ref().map(|o| o.session_key.clone());
        let mut display = self.new_virtual(kept.id, kept.name, kept.size, owner, handle);
        self.next_lifetime = self.next_lifetime.max(kept.lifetime);
        display.lifetime = kept.lifetime;
        if let (Some(owner), Some(title)) = (&mut display.owner, title) {
            owner.title = title;
        }
        display.awaits_client = key.is_some() && kept.ended.is_none();
        display.purpose = kept.purpose;
        display.expect_secs = kept.expect_secs;
        display.takeover = kept.takeover;
        for record in &kept.records {
            display.bump_record_serial(record.target.window_id);
        }
        display.records = by_window(kept.records);
        display.started = kept.started;
        display.returned = kept.returned;
        display.returned_records = by_window(kept.returned_records);
        display.user_made = kept.user_made;
        display.released = kept.released;
        display.given = kept.given;
        if let Some(reason) = kept.ended {
            display.ended = Some(reason);
            self.endings
                .record(display.id, display.kind, reason, key.clone());
            self.endings.record_lifetime(display.lifetime, reason);
            if let Some(key) = key {
                self.sessions.leave(&key, display.id);
            }
        }
        self.list.push(display);
    }

    /// The displays that wait for a client whose process `runs` no longer
    /// has are disconnected as of now: `expire_disconnected` ends them once
    /// their grace period is over. True when there was one.
    pub fn stop_awaiting(
        &mut self,
        now_ms: u64,
        mut runs: impl FnMut(&Display<H>) -> bool,
    ) -> bool {
        let mut stopped = false;
        for d in self.list.iter_mut().filter(|d| d.awaits_client) {
            if !runs(d) {
                d.awaits_client = false;
                d.disconnected_at_ms = Some(now_ms);
                stopped = true;
            }
        }
        stopped
    }
}

fn by_window(records: Vec<Record>) -> BTreeMap<WindowId, Record> {
    records
        .into_iter()
        .map(|r| (r.target.window_id, r))
        .collect()
}
