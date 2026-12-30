use super::{
    Display, DisplayId, Displays, GivenBack, Home, Origin, Record, RecordSerialsMap,
    SessionDisplaysMap, SpaceEligibleMap, UnheldMap, WindowId, WindowTarget,
};
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeMap;

impl<H> Displays<H> {
    /// Bind a shared `recorded_owners` map that `Displays` updates automatically
    /// on every record or display lifecycle mutation (L3).
    pub fn bind_recorded_owners(
        &mut self,
        sink: alloc::sync::Arc<crate::host::RwLock<BTreeMap<WindowId, DisplayId>>>,
    ) {
        self.owners_sink = Some(sink);
        self.publish_recorded_owners();
    }

    /// Bind a shared map of windows eligible for Space regather, updated
    /// synchronously on every record, leave, Takeover, or lifecycle mutation.
    pub fn bind_space_eligible(
        &mut self,
        sink: alloc::sync::Arc<crate::host::RwLock<SpaceEligibleMap>>,
    ) {
        self.space_eligible_sink = Some(sink);
        self.publish_recorded_owners();
    }

    /// Bind a shared map of active `(display, window)` record serials and
    /// handover markers, updated synchronously on every ownership mutation (#413).
    pub fn bind_record_serials(
        &mut self,
        sink: alloc::sync::Arc<crate::host::RwLock<RecordSerialsMap>>,
    ) {
        self.record_serials_sink = Some(sink);
        self.publish_recorded_owners();
    }

    /// Bind a shared map of unheld lifetimes, updated with every display
    /// lifecycle mutation.
    pub fn bind_unheld(&mut self, sink: alloc::sync::Arc<crate::host::RwLock<UnheldMap>>) {
        self.unheld_sink = Some(sink);
        self.publish_recorded_owners();
    }

    /// Bind a shared map of `session_displays`, updated with every display
    /// lifecycle mutation (#702).
    pub fn bind_session_displays(
        &mut self,
        sink: alloc::sync::Arc<crate::host::RwLock<SessionDisplaysMap>>,
    ) {
        self.session_displays_sink = Some(sink);
        self.publish_recorded_owners();
    }

    /// Live Agent Displays no Agent Session holds (`Display::is_unheld`),
    /// other than the Transit Display, which has its own rules (ADR 0031).
    /// `place_window` offers their windows as the user's (ADR 0017).
    pub fn unheld_ids(&self) -> Vec<DisplayId> {
        self.unheld().map(|d| d.id).collect()
    }

    fn unheld(&self) -> impl Iterator<Item = &Display<H>> {
        self.list
            .iter()
            .filter(|d| d.is_unheld() && self.transit.display != Some(d.id))
    }

    pub(crate) fn publish_recorded_owners(&self) {
        if let Some(sink) = &self.owners_sink
            && let Ok(mut guard) = sink.write()
        {
            *guard = self.recorded_owners();
        }
        if let Some(sink) = &self.space_eligible_sink
            && let Ok(mut guard) = sink.write()
        {
            *guard = self.space_eligible();
        }
        if let Some(sink) = &self.record_serials_sink
            && let Ok(mut guard) = sink.write()
        {
            *guard = self.recorded_serials();
        }
        if let Some(sink) = &self.unheld_sink
            && let Ok(mut guard) = sink.write()
        {
            *guard = self.unheld().map(|d| (d.id, d.lifetime)).collect();
        }
        if let Some(sink) = &self.session_displays_sink
            && let Ok(mut guard) = sink.write()
        {
            *guard = self.session_displays();
        }
    }

    /// `Display::claim` on display `id`. The record's serial.
    pub fn claim_on(
        &mut self,
        id: DisplayId,
        target: WindowTarget,
        origin: Origin,
        home: Option<Home>,
    ) -> Option<u64> {
        let d = self.get_mut(id)?;
        d.claim(target, origin, home);
        let serial = d.record_serial(target.window_id);
        self.publish_recorded_owners();
        serial
    }

    /// Display `id` showed `target`'s closed window again: what records it
    /// moves here, a Handover with its way home. Showing it says nothing
    /// about whose it is, so only what proved it on this very display still
    /// does (`Record::proven`). The claim's serial, and the records as they
    /// were.
    pub fn claim_reopened(
        &mut self,
        id: DisplayId,
        target: WindowTarget,
        origin: Origin,
    ) -> (Option<u64>, Vec<(DisplayId, Record)>) {
        let window = target.window_id;
        let records: Vec<(DisplayId, Record)> = self
            .list
            .iter()
            .filter_map(|d| Some((d.id, d.records.get(&window)?.clone())))
            .collect();
        let (origin, home) = records
            .iter()
            .find(|(_, r)| r.origin == Origin::HandedOver)
            .or_else(|| records.first())
            .map_or((origin, None), |(_, r)| (r.origin, r.home.clone()));
        let serial = self.claim_on(id, target, origin, home);
        for &(from, _) in records.iter().filter(|(from, _)| *from != id) {
            self.forget_on(from, window);
        }
        (serial, records)
    }

    /// Put `record` back on display `id` exactly as it was, with its Origin,
    /// home, disposition and `left`, when a claim that took it over failed.
    /// Nothing changes when `id` already records the window again.
    pub fn restore_record(&mut self, id: DisplayId, record: Record) -> bool {
        let window = record.target.window_id;
        let Some(d) = self.get_mut(id) else {
            return false;
        };
        if d.records.contains_key(&window) {
            return false;
        }
        d.records.insert(window, record);
        d.bump_record_serial(window);
        self.publish_recorded_owners();
        true
    }

    /// The origin for a window of app `pid` that Agent Screen adopts or
    /// settles onto `id`. A further window of an app the user handed over
    /// belongs to the user too, so it goes back instead of closing; an app
    /// the agent launched keeps `Launched`.
    pub fn adopted_origin(&self, id: DisplayId, pid: i32) -> Origin {
        let Some(d) = self.get(id) else {
            return Origin::Launched;
        };
        if d.started.contains(&pid) {
            return Origin::Launched;
        }
        let of_app = || d.records.values().filter(|r| r.target.pid == pid);
        if of_app().any(|r| r.origin == Origin::HandedOver)
            && of_app().all(|r| r.origin != Origin::Launched)
        {
            Origin::HandedOver
        } else {
            Origin::Launched
        }
    }

    /// A regather saw `window`, recorded on `id`, leave on its own (`left`)
    /// or come home again.
    pub fn mark_left_on(&mut self, id: DisplayId, window: WindowId, left: bool) {
        if let Some(record) = self.get_mut(id).and_then(|d| d.records.get_mut(&window)) {
            record.left = left;
            self.publish_recorded_owners();
        }
    }

    /// Display `id` lets `window` go: it closed, or left on its own. Its
    /// Window Turn there goes with it (ADR 0030).
    pub fn forget_on(&mut self, id: DisplayId, window: WindowId) {
        if let Some(d) = self.get_mut(id) {
            d.forget(window);
            self.turns.forget_held(id, window);
            self.publish_recorded_owners();
        }
    }

    pub fn give_back_failed_on(&mut self, id: DisplayId, given: GivenBack) -> bool {
        let transit = given.transit.clone();
        let restored = self.get_mut(id).is_some_and(|d| d.give_back_failed(given));
        if restored {
            // Still on the Transit Display: it waits there again.
            if let Some(waiting) = transit.filter(|_| self.transit.display == Some(id)) {
                self.transit.arrive(id, waiting);
            }
            self.publish_recorded_owners();
        }
        restored
    }

    /// Display `id` lets `window` go only if its record serial still matches
    /// `expected` (when provided) and no newer Hand Over is in flight (#413).
    pub fn forget_on_if(&mut self, id: DisplayId, window: WindowId, expected: Option<u64>) {
        let matches = self.get(id).is_some_and(|d| {
            !d.handing_over.contains_key(&window)
                && expected.is_none_or(|s| d.record_serial(window) == Some(s))
        });
        if matches {
            self.forget_on(id, window);
        }
    }

    /// Whether `window` was taken back on `id` or any display (live or Review)
    /// of its session (#413).
    pub(crate) fn returned_in_session(&self, id: DisplayId, window: WindowId) -> bool {
        let Some(d) = self.get(id) else {
            return false;
        };
        if d.returned.contains(&window) {
            return true;
        }
        d.owner_session().is_some_and(|key| {
            self.list.iter().any(|o| {
                o.id != id && o.owner_session() == Some(key) && o.returned.contains(&window)
            })
        })
    }

    /// A placement of `window` on `id` failed: put its record back as it was
    /// before (`record`), keeping any `left` mark set by a regather while the
    /// placement ran, and refusing to overwrite a record whose serial changed
    /// or that has a Hand Over in flight (#413).
    pub fn restore_record_on_if(
        &mut self,
        id: DisplayId,
        window: WindowId,
        expected: Option<u64>,
        record: Option<Record>,
    ) {
        let returned = self.returned_in_session(id, window);
        if let Some(d) = self.get_mut(id) {
            if d.handing_over.contains_key(&window)
                || expected.is_some_and(|s| d.record_serial(window) != Some(s))
            {
                return;
            }
            match record {
                // The user took it back meanwhile: it stays theirs (#413).
                Some(_) if returned => d.forget(window),
                Some(mut record) => {
                    record.left |= d.records.get(&window).is_some_and(|r| r.left);
                    d.records.insert(window, record);
                    d.bump_record_serial(window);
                }
                None => d.forget(window),
            }
            self.publish_recorded_owners();
        }
    }

    /// The display with an active Placement, Handover, Launch or Found record
    /// for `window` (not returned to the user and not given to another
    /// session), preferring a live display over a Review Display (#204).
    pub fn recorded_display_of(&self, window: WindowId) -> Option<DisplayId> {
        let active = |d: &Display<H>| {
            d.records.contains_key(&window)
                && !d.returned.contains(&window)
                && !d.given.contains(&window)
        };
        self.list
            .iter()
            .find(|d| d.is_live() && active(d))
            .or_else(|| self.list.iter().find(|d| active(d)))
            .map(|d| d.id)
    }

    /// Snapshot of active recorded window owners (`window_id -> DisplayId`) so
    /// off-thread window queries and repark shifts honor Placement and Handover
    /// records while displays reconfigure (#204). Shares the exact tie-break of
    /// [`Displays::recorded_display_of`]: first live display, then the first
    /// other one.
    pub fn recorded_owners(&self) -> BTreeMap<WindowId, DisplayId> {
        // Live displays first, then every other one: Review Displays and the
        // ones the user made from Peek, which have no session and are
        // neither live nor ended (#289).
        let mut out = BTreeMap::new();
        let live = self.list.iter().filter(|d| d.is_live());
        let rest = self.list.iter().filter(|d| !d.is_live());
        for d in live.chain(rest) {
            for &w in d.records.keys() {
                if !d.returned.contains(&w) && !d.given.contains(&w) {
                    out.entry(w).or_insert(d.id);
                }
            }
        }
        out
    }

    /// Canonical owners for windows eligible to be moved back to their Agent
    /// Display's Space: resolves duplicate records via [`Self::recorded_owners`],
    /// keeps only live session-owned virtual displays not in Takeover, and
    /// skips records marked as having left on their own.
    pub fn space_eligible(&self) -> SpaceEligibleMap {
        let mut out = BTreeMap::new();
        for (window, id) in self.recorded_owners() {
            let Some(d) = self.get(id) else {
                continue;
            };
            if !d.is_virtual() || !d.is_live() || d.takeover {
                continue;
            }
            if let Some(record) = d.records.get(&window)
                && !record.left
            {
                out.insert(window, (id, record.target.pid));
            }
        }
        out
    }

    /// Active per-display record serials and handover markers for every window
    /// currently held (not returned or given away) (#413).
    pub fn recorded_serials(&self) -> RecordSerialsMap {
        let mut out = BTreeMap::new();
        for d in &self.list {
            for &w in d.records.keys() {
                if !d.returned.contains(&w)
                    && !d.given.contains(&w)
                    && let Some(serial) = d.record_serial(w)
                {
                    out.insert((d.id, w), (d.lifetime, serial, d.handing_over_serial(w)));
                }
            }
        }
        out
    }

    /// Agent Screen saw the session open `targets` on display `id`, in a
    /// launch or by the catch of an app the display started: that proves their records, or records them, unless
    /// the user has one of them or another display does.
    pub fn prove_opened(&mut self, id: DisplayId, targets: &[WindowTarget]) {
        for &target in targets {
            let window = target.window_id;
            let elsewhere = self
                .list
                .iter()
                .any(|d| d.id != id && d.records.contains_key(&window));
            if elsewhere || self.returned_in_session(id, window) {
                continue;
            }
            let Some(d) = self.get_mut(id) else {
                return;
            };
            if d.released.contains(&target.pid)
                || d.user_made.contains(&window)
                || d.given.contains(&window)
            {
                continue;
            }
            match d.records.get_mut(&window) {
                None => d.claim_proven(target, Origin::Launched, None),
                Some(record) if record.target == target && !record.proven => {
                    record.proven = true;
                    d.bump_record_serial(window);
                }
                Some(_) => {}
            }
        }
        self.publish_recorded_owners();
    }

    /// The user made `windows` in apps display `id` started. Whatever proved
    /// one the session's was wrong, on any display of the session, and what
    /// rested on its record ends. One the user handed over stays so.
    pub fn mark_user_made(&mut self, id: DisplayId, windows: impl IntoIterator<Item = WindowId>) {
        let Some(d) = self.get_mut(id) else {
            return;
        };
        let owner = d.owner_session().map(str::to_owned);
        let windows: Vec<WindowId> = windows.into_iter().collect();
        d.user_made.extend(&windows);
        let mut changed = false;
        for d in &mut self.list {
            if d.id != id && (owner.is_none() || d.owner_session() != owner.as_deref()) {
                continue;
            }
            for &window in &windows {
                if let Some(record) = d.records.get_mut(&window)
                    && record.proven
                    && record.origin != Origin::HandedOver
                {
                    record.proven = false;
                    d.bump_record_serial(window);
                    changed = true;
                }
            }
        }
        if changed {
            self.publish_recorded_owners();
        }
    }

    /// Reconcile windows macOS restored onto a newly created display `id`
    /// (such as after an app restart or serial reuse). Windows of apps adopted
    /// into `d.started` are recorded as `Origin::Launched` on `id`; windows no
    /// display owns are returned so the caller can move them back to the user's
    /// screen instead of hiding them on `id`.
    pub fn reconcile_new_display_windows(
        &mut self,
        id: DisplayId,
        on_display: &[WindowTarget],
    ) -> Vec<WindowTarget> {
        let recorded = self.recorded_owners();
        let Some(d) = self.get_mut(id) else {
            return Vec::new();
        };
        let mut unowned = Vec::new();
        for &target in on_display {
            if recorded.contains_key(&target.window_id) {
                continue;
            }
            if d.started.contains(&target.pid)
                && !d.returned.contains(&target.window_id)
                && !d.user_made.contains(&target.window_id)
            {
                d.claim(target, Origin::Launched, None);
            } else {
                unowned.push(target);
            }
        }
        self.publish_recorded_owners();
        unowned
    }
}
