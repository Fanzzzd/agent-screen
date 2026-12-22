use super::Core;
use crate::model::{Display, DisplayId, Displays, Origin, WindowId, WindowTarget};
use agent_screen_model::end_transaction::{EndDisplayTransaction, EndTransactions, ReviewWindow};
use rustc_hash::{FxHashMap, FxHashSet};

pub(crate) type EndWaiters =
    FxHashMap<(DisplayId, u64), Vec<futures::channel::oneshot::Sender<()>>>;

/// Pre-end legacy window payload captured before `Displays::end` so
/// `end_display`'s compatibility `windows` array preserves `title`, `kind`,
/// scaled bounds, `offDisplay`, and `offScreen` metadata for review windows
/// and confirmed-returned handovers.
#[derive(Clone, Debug)]
pub(crate) struct CompatWindowEntry {
    pub(crate) window_id: WindowId,
    pub(crate) is_handover: bool,
    pub(crate) json: serde_json::Value,
}

/// Pre-end window metadata captured by `end_display` before `Displays::end`
/// transfers `d.started` onto a sibling live display.
#[derive(Clone, Debug, Default)]
pub(crate) struct EndSeed {
    pub(crate) review_windows: Vec<ReviewWindow>,
    pub(crate) handover_apps: FxHashMap<WindowId, String>,
    pub(crate) compat_windows: Vec<CompatWindowEntry>,
}

/// Pure helper constructing the initial [`EndDisplayTransaction`] for an ended
/// display from model state and optional pre-probed window metadata.
///
/// Also returns any Handover window IDs seeded from `in_flight_returns` (active
/// Take Back moves whose records already moved into `d.returned_records`) so
/// the caller registers them in `concurrent_end_return_waits`.
pub(crate) fn build_end_transaction<H>(
    displays: &Displays<H>,
    id: DisplayId,
    moving: &[WindowId],
    in_flight_returns: &[WindowId],
    seed: Option<EndSeed>,
) -> Option<(EndDisplayTransaction, Vec<WindowId>)> {
    let d = displays.get(id)?;
    let reason = d.ended?;
    let session_key = d.owner.as_ref().map(|o| o.session_key.clone());
    let returns = reason.returns_handovers();
    let (review_windows, handover_apps) = match seed {
        Some(seed) => (seed.review_windows, seed.handover_apps),
        None => (
            review_windows_from_records(d, returns),
            FxHashMap::default(),
        ),
    };

    let mut handovers: Vec<(WindowTarget, Option<String>, bool)> = Vec::new();
    let mut seen: FxHashSet<WindowId> = FxHashSet::default();
    let mut seeded_concurrent = Vec::new();
    if returns {
        for target in displays.handovers_at_end(id) {
            let wid = target.window_id;
            seen.insert(wid);
            let app = handover_apps.get(&wid).cloned().or_else(|| {
                displays
                    .turns
                    .slot(wid)
                    .map(|s| s.app.clone())
                    .filter(|a| !a.is_empty())
            });
            handovers.push((target, app, moving.contains(&wid)));
        }
        // A Handover whose Take Back is already in flight had its record moved
        // from `d.records` to `d.returned_records` before `end_display` ran.
        // Keep it in `Returning` and wait for its completion callback so
        // `end_display` never reports premature `returned` or allows sweeping.
        for &wid in in_flight_returns {
            if seen.contains(&wid) {
                continue;
            }
            let Some(record) = d
                .returned_records
                .get(&wid)
                .filter(|r| r.origin == Origin::HandedOver)
            else {
                continue;
            };
            seen.insert(wid);
            let app = handover_apps.get(&wid).cloned().or_else(|| {
                displays
                    .turns
                    .slot(wid)
                    .map(|s| s.app.clone())
                    .filter(|a| !a.is_empty())
            });
            handovers.push((record.target, app, false));
            seeded_concurrent.push(wid);
        }
        // A Handover whose record was temporarily moved off `id` by an
        // in-flight Window Turn transfer still belongs to this transaction as
        // deferred until the transfer commits or rolls back.
        for &wid in moving {
            if seen.contains(&wid) {
                continue;
            }
            let Some(slot) = displays.turns.slot(wid) else {
                continue;
            };
            let moving_from_here = slot.moving && slot.holder == id;
            let was_handover = handover_apps.contains_key(&wid)
                || (moving_from_here && slot.moving_origin == Some(Origin::HandedOver))
                || slot
                    .away
                    .as_ref()
                    .and_then(|a| a.record.as_ref())
                    .is_some_and(|r| r.origin == Origin::HandedOver);
            if was_handover {
                seen.insert(wid);
                let app = handover_apps
                    .get(&wid)
                    .cloned()
                    .or_else(|| (!slot.app.is_empty()).then(|| slot.app.clone()));
                handovers.push((
                    WindowTarget {
                        pid: slot.pid,
                        window_id: wid,
                    },
                    app,
                    true,
                ));
            }
        }
    }

    Some((
        EndDisplayTransaction::new(
            id,
            d.lifetime,
            reason,
            session_key,
            review_windows,
            handovers,
        ),
        seeded_concurrent,
    ))
}

fn review_windows_from_records<H>(d: &Display<H>, returns: bool) -> Vec<ReviewWindow> {
    d.records
        .values()
        .filter(|r| !returns || r.origin != Origin::HandedOver)
        .map(|r| ReviewWindow {
            window_id: r.target.window_id,
            app: None,
            origin: r.origin.as_str().into(),
            disposition: r.disposition,
            off_screen: None,
        })
        .collect()
}

/// Pure reconciliation outcome for a tracked handover that is no longer
/// eligible for `give_back` on `(id, lifetime)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum IneligibleResolution {
    WaitConcurrentReturn,
    HandedOff,
    Transit(DisplayId),
    Returned,
    Failed(&'static str),
}

/// Pure decision classifying why a handover on `(id, lifetime)` is no longer
/// eligible for `give_back` so the transaction never strands it in `Returning`.
pub(crate) fn classify_ineligible_handover<H>(
    displays: &Displays<H>,
    id: DisplayId,
    lifetime: u64,
    window: WindowId,
    concurrent_return_in_flight: bool,
) -> IneligibleResolution {
    if let Some(d) = displays.get(id).filter(|d| d.lifetime == lifetime) {
        if concurrent_return_in_flight {
            return IneligibleResolution::WaitConcurrentReturn;
        }
        if d.given.contains(&window)
            || displays
                .recorded_display_of(window)
                .is_some_and(|other| other != id && displays.transit.display != Some(other))
        {
            return IneligibleResolution::HandedOff;
        }
        if displays.transit.holds(window)
            && let Some(t) = displays.transit.display
        {
            return IneligibleResolution::Transit(t);
        }
        if d.returned.contains(&window) || !d.records.contains_key(&window) {
            return IneligibleResolution::Returned;
        }
        return IneligibleResolution::Failed("window is no longer eligible for automatic return");
    }
    if displays.transit.holds(window)
        && let Some(t) = displays.transit.display
    {
        return IneligibleResolution::Transit(t);
    }
    IneligibleResolution::Failed("display was removed before window return completed")
}

pub(crate) fn prune_closed_waiters_in(waiters: &mut EndWaiters, id: DisplayId, lifetime: u64) {
    if let Some(list) = waiters.get_mut(&(id, lifetime)) {
        list.retain(|tx| !tx.is_canceled());
        if list.is_empty() {
            waiters.remove(&(id, lifetime));
        }
    }
}

pub(crate) fn register_end_transaction_waiter_in(
    end_transactions: &EndTransactions,
    waiters: &mut EndWaiters,
    id: DisplayId,
    lifetime: u64,
) -> Option<futures::channel::oneshot::Receiver<()>> {
    if !end_transactions.is_returning(id, lifetime) {
        prune_closed_waiters_in(waiters, id, lifetime);
        return None;
    }
    let list = waiters.entry((id, lifetime)).or_default();
    list.retain(|tx| !tx.is_canceled());
    let (tx, rx) = futures::channel::oneshot::channel();
    list.push(tx);
    Some(rx)
}

pub(crate) fn wake_if_settled_in(
    end_transactions: &EndTransactions,
    waiters: &mut EndWaiters,
    id: DisplayId,
    lifetime: u64,
) -> usize {
    if end_transactions.is_returning(id, lifetime) {
        prune_closed_waiters_in(waiters, id, lifetime);
        return 0;
    }
    let mut woken = 0;
    if let Some(list) = waiters.remove(&(id, lifetime)) {
        for tx in list {
            if !tx.is_canceled() && tx.send(()).is_ok() {
                woken += 1;
            }
        }
    }
    woken
}

impl Core {
    pub(crate) fn start_end_transaction(
        &mut self,
        id: DisplayId,
        moving: &[WindowId],
        mut seed: Option<EndSeed>,
    ) {
        let compat_windows = seed
            .as_mut()
            .map(|s| std::mem::take(&mut s.compat_windows))
            .unwrap_or_default();
        let in_flight_returns = self
            .displays
            .get(id)
            .map(|d| self.in_flight_returning_handovers(id, d.lifetime))
            .unwrap_or_default();
        if let Some((tx, seeded_concurrent)) =
            build_end_transaction(&self.displays, id, moving, &in_flight_returns, seed)
        {
            let lifetime = tx.lifetime;
            for w in seeded_concurrent {
                self.concurrent_end_return_waits.insert((id, lifetime, w));
            }
            self.end_transactions.begin(tx);
            if !compat_windows.is_empty() {
                self.end_compat_windows
                    .insert((id, lifetime), compat_windows);
            }
            self.end_compat_windows
                .retain(|&(d, lt), _| self.end_transactions.contains(d, lt));
            self.wake_if_end_transaction_settled(id, lifetime);
        }
    }

    pub(crate) fn end_transaction_waiter(
        &mut self,
        id: DisplayId,
        lifetime: u64,
    ) -> Option<futures::channel::oneshot::Receiver<()>> {
        register_end_transaction_waiter_in(
            &self.end_transactions,
            &mut self.end_transaction_waiters,
            id,
            lifetime,
        )
    }

    pub(crate) fn prune_closed_end_transaction_waiters(&mut self, id: DisplayId, lifetime: u64) {
        prune_closed_waiters_in(&mut self.end_transaction_waiters, id, lifetime);
    }

    /// After each settled return: wakes a panel that waits for its hosts, and
    /// `end_display` once nothing returns any more.
    pub(crate) fn wake_if_end_transaction_settled(&mut self, id: DisplayId, lifetime: u64) {
        super::panels::wake_hosts_in(&mut self.end_host_waiters, id, lifetime);
        let _ = wake_if_settled_in(
            &self.end_transactions,
            &mut self.end_transaction_waiters,
            id,
            lifetime,
        );
    }

    pub(super) fn begin_end_transaction_handover(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        target: WindowTarget,
    ) {
        log_transition(
            id,
            lifetime,
            "track_deferred_handover",
            self.end_transactions
                .track_deferred_handover(id, lifetime, target, None),
        );
        log_transition(
            id,
            lifetime,
            "begin_returning",
            self.end_transactions
                .begin_returning(id, lifetime, target.window_id),
        );
    }

    /// The user's own Take Back moves deferred Handover `window` now: the end
    /// waits for it to finish.
    pub(super) fn await_take_back(&mut self, id: DisplayId, lifetime: u64, window: WindowId) {
        self.concurrent_end_return_waits
            .insert((id, lifetime, window));
        log_transition(
            id,
            lifetime,
            "begin_returning",
            self.end_transactions.begin_returning(id, lifetime, window),
        );
    }

    pub(super) fn defer_end_transaction_handover(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) {
        if let Some(target) = self
            .displays
            .get(id)
            .filter(|d| d.lifetime == lifetime)
            .and_then(|d| d.records.get(&window))
            .filter(|r| r.origin == Origin::HandedOver)
            .map(|r| r.target)
        {
            log_transition(
                id,
                lifetime,
                "track_deferred_handover",
                self.end_transactions
                    .track_deferred_handover(id, lifetime, target, None),
            );
        } else {
            log_transition(
                id,
                lifetime,
                "defer_for_turn",
                self.end_transactions.defer_for_turn(id, lifetime, window),
            );
        }
    }

    pub(super) fn confirm_end_handover_returned(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) {
        self.concurrent_end_return_waits
            .remove(&(id, lifetime, window));
        log_transition(
            id,
            lifetime,
            "confirm_returned",
            self.end_transactions.confirm_returned(id, lifetime, window),
        );
        self.wake_if_end_transaction_settled(id, lifetime);
    }

    pub(super) fn confirm_end_handover_transit(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        window: WindowId,
        transit_display: DisplayId,
    ) {
        self.concurrent_end_return_waits
            .remove(&(id, lifetime, window));
        log_transition(
            id,
            lifetime,
            "confirm_transit",
            self.end_transactions
                .confirm_transit(id, lifetime, window, transit_display),
        );
        self.wake_if_end_transaction_settled(id, lifetime);
    }

    pub(super) fn confirm_end_parked_in_transit(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        targets: &[WindowTarget],
    ) {
        for t in targets {
            self.concurrent_end_return_waits
                .remove(&(id, lifetime, t.window_id));
        }
        log_transition(
            id,
            lifetime,
            "confirm_all_parked_in_transit",
            self.end_transactions
                .confirm_all_parked_in_transit(id, lifetime, targets, id),
        );
        self.wake_if_end_transaction_settled(id, lifetime);
    }

    pub(super) fn fail_end_handover(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        window: WindowId,
        reason: impl Into<String>,
    ) {
        self.concurrent_end_return_waits
            .remove(&(id, lifetime, window));
        log_transition(
            id,
            lifetime,
            "fail",
            self.end_transactions.fail(id, lifetime, window, reason),
        );
        self.wake_if_end_transaction_settled(id, lifetime);
    }

    pub(super) fn fail_end_handovers(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        targets: &[WindowTarget],
        reason: &str,
    ) {
        for target in targets {
            self.concurrent_end_return_waits
                .remove(&(id, lifetime, target.window_id));
            log_transition(
                id,
                lifetime,
                "fail",
                self.end_transactions
                    .fail(id, lifetime, target.window_id, reason),
            );
        }
        self.wake_if_end_transaction_settled(id, lifetime);
    }

    pub(crate) fn fail_all_returning_end_handovers(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        reason: &str,
    ) {
        self.concurrent_end_return_waits
            .retain(|&(d, lt, _)| !(d == id && lt == lifetime));
        log_transition(
            id,
            lifetime,
            "fail_all_returning",
            self.end_transactions
                .fail_all_returning(id, lifetime, reason),
        );
        self.wake_if_end_transaction_settled(id, lifetime);
    }

    pub(super) fn reconcile_ineligible_end_handover(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) {
        let in_flight = self.is_returning_handover(id, lifetime, window);
        match classify_ineligible_handover(&self.displays, id, lifetime, window, in_flight) {
            IneligibleResolution::WaitConcurrentReturn => {
                self.concurrent_end_return_waits
                    .insert((id, lifetime, window));
            }
            IneligibleResolution::HandedOff => {
                self.concurrent_end_return_waits
                    .remove(&(id, lifetime, window));
                log_transition(
                    id,
                    lifetime,
                    "mark_handed_off",
                    self.end_transactions.mark_handed_off(id, lifetime, window),
                );
                self.wake_if_end_transaction_settled(id, lifetime);
            }
            IneligibleResolution::Transit(transit_display) => {
                self.confirm_end_handover_transit(id, lifetime, window, transit_display);
            }
            IneligibleResolution::Returned => {
                self.confirm_end_handover_returned(id, lifetime, window);
            }
            IneligibleResolution::Failed(reason) => {
                self.fail_end_handover(id, lifetime, window, reason);
            }
        }
    }

    pub(super) fn resolve_concurrent_end_return(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) {
        if !self
            .concurrent_end_return_waits
            .remove(&(id, lifetime, window))
        {
            return;
        }
        let still_recorded = self
            .displays
            .get(id)
            .is_some_and(|d| d.lifetime == lifetime && d.records.contains_key(&window));
        if still_recorded {
            self.fail_end_handover(id, lifetime, window, super::STAYED);
        } else {
            self.reconcile_ineligible_end_handover(id, lifetime, window);
        }
    }
}

/// Snapshot of an ended display's sweep-relevant ownership state captured
/// before an off-thread `sweep_ended` probe runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SweepProbe {
    pub(crate) id: DisplayId,
    pub(crate) lifetime: u64,
    pub(crate) recorded: Vec<WindowTarget>,
    pub(crate) not_its: std::collections::HashSet<WindowId>,
    record_stamp: (u64, u64),
    record_keys: Vec<(WindowId, Origin)>,
}

impl SweepProbe {
    pub(crate) fn from_display<H>(d: &Display<H>) -> Self {
        Self {
            id: d.id,
            lifetime: d.lifetime,
            recorded: d.records.values().map(|r| r.target).collect(),
            not_its: d.returned.iter().chain(d.given.iter()).copied().collect(),
            record_stamp: d.record_serial_stamp(),
            record_keys: d.records.iter().map(|(&w, r)| (w, r.origin)).collect(),
        }
    }

    fn matches_display<H>(&self, d: &Display<H>) -> bool {
        d.is_ended()
            && d.lifetime == self.lifetime
            && d.record_serial_stamp() == self.record_stamp
            && d.records.len() == self.record_keys.len()
            && d.records
                .iter()
                .zip(&self.record_keys)
                .all(|((&w, r), &(pw, po))| w == pw && r.origin == po)
            && d.returned
                .iter()
                .chain(d.given.iter())
                .all(|w| self.not_its.contains(w))
            && self
                .not_its
                .iter()
                .all(|w| d.returned.contains(w) || d.given.contains(w))
    }
}

/// Collect ended virtual displays eligible for an off-thread `sweep_ended`
/// probe, excluding any display with an active (`Returning`) `end_display`
/// transaction, an in-flight handover return, or a pending Window Turn.
pub(crate) fn collect_ended_sweep_probes<H>(
    displays: &Displays<H>,
    end_transactions: &EndTransactions,
    returning_handovers: &FxHashMap<(DisplayId, u64, WindowId), u32>,
) -> Vec<SweepProbe> {
    displays
        .virtual_displays()
        .filter(|d| {
            d.is_ended()
                && !end_transactions.is_returning(d.id, d.lifetime)
                && !returning_handovers
                    .keys()
                    .any(|&(disp, lt, _)| disp == d.id && lt == d.lifetime)
                && !displays.turn_waits_on(d.id)
        })
        .map(SweepProbe::from_display)
        .collect()
}

/// Revalidate a completed off-thread `sweep_ended` probe against current model
/// state before removing `probe.id`. Rejects stale zero-count probes if the
/// display lifetime changed, a handover return or `end_display` transaction is
/// active, a Window Turn waits, or record/returned/given ownership mutated
/// during the probe.
pub(crate) fn can_sweep_ended_probe<H>(
    displays: &Displays<H>,
    end_transactions: &EndTransactions,
    returning_handovers: &FxHashMap<(DisplayId, u64, WindowId), u32>,
    probe: &SweepProbe,
    shown_count: Option<usize>,
    held_away: usize,
) -> bool {
    agent_screen_model::ended::sweepable(shown_count, held_away)
        && displays.get(probe.id).is_some_and(|d| {
            probe.matches_display(d)
                && !end_transactions.is_returning(d.id, d.lifetime)
                && !returning_handovers
                    .keys()
                    .any(|&(disp, lt, _)| disp == d.id && lt == d.lifetime)
        })
        && !displays.turn_waits_on(probe.id)
}

pub(super) fn log_transition<T>(
    id: DisplayId,
    lifetime: u64,
    op: &'static str,
    result: Result<T, agent_screen_model::end_transaction::TransitionError>,
) {
    if let Err(err) = result {
        tracing::debug!("end_display tx ({id}, {lifetime}) {op} ignored: {err:?}");
    }
}
