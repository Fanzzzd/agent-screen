use super::{EndDisplayTransaction, KEEP, ReviewWindow, TransitionError};
use crate::model::{DisplayId, EndReason, WindowId, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::{BTreeMap, VecDeque};

/// Registry of display-end transactions keyed by `(display_id, lifetime)`.
///
/// Active (`Returning`) transactions live in an unbounded map so in-flight
/// sweep protection and retry/idempotency state are never evicted. Settled
/// transactions are bounded separately at [`KEEP`].
#[derive(Clone, Debug, Default)]
pub struct EndTransactions {
    active: BTreeMap<(DisplayId, u64), EndDisplayTransaction>,
    settled_order: VecDeque<(DisplayId, u64)>,
    settled: BTreeMap<(DisplayId, u64), EndDisplayTransaction>,
    latest_by_display: BTreeMap<DisplayId, u64>,
}

impl EndTransactions {
    pub const fn new() -> Self {
        Self {
            active: BTreeMap::new(),
            settled_order: VecDeque::new(),
            settled: BTreeMap::new(),
            latest_by_display: BTreeMap::new(),
        }
    }

    /// Register a new transaction for `(tx.display_id, tx.lifetime)`. Returns
    /// `false` without overwriting when that `(display_id, lifetime)` already
    /// has a transaction (re-entrant/idempotent protection).
    pub fn begin(&mut self, tx: EndDisplayTransaction) -> bool {
        let key = (tx.display_id, tx.lifetime);
        if self.active.contains_key(&key) || self.settled.contains_key(&key) {
            return false;
        }
        self.latest_by_display.insert(tx.display_id, tx.lifetime);
        if tx.is_settled() {
            self.insert_settled(key, tx);
        } else {
            self.active.insert(key, tx);
        }
        true
    }

    fn insert_settled(&mut self, key: (DisplayId, u64), tx: EndDisplayTransaction) {
        self.settled.insert(key, tx);
        self.settled_order.push_back(key);
        while self.settled_order.len() > KEEP {
            if let Some(evicted) = self.settled_order.pop_front() {
                self.settled.remove(&evicted);
                if self.latest_by_display.get(&evicted.0) == Some(&evicted.1) {
                    self.latest_by_display.remove(&evicted.0);
                }
            }
        }
    }

    pub fn get(&self, display: DisplayId, lifetime: u64) -> Option<&EndDisplayTransaction> {
        let key = (display, lifetime);
        self.active.get(&key).or_else(|| self.settled.get(&key))
    }

    pub fn contains(&self, display: DisplayId, lifetime: u64) -> bool {
        let key = (display, lifetime);
        self.active.contains_key(&key) || self.settled.contains_key(&key)
    }

    pub fn is_returning(&self, display: DisplayId, lifetime: u64) -> bool {
        self.active.contains_key(&(display, lifetime))
    }

    /// Clear `display`'s latest-transaction pointer when a new live display
    /// adopts or reuses `display`, so a later non-`Finished` end on the new
    /// lifetime can never resurrect an older lifetime's `Finished` transaction.
    pub fn clear_latest_for_display(&mut self, display: DisplayId) {
        self.latest_by_display.remove(&display);
    }

    /// Look up the latest `EndReason::Finished` transaction for `display`
    /// owned by `session_key`, for idempotent repeat `end_display` calls.
    ///
    /// When `require_parked_transit` is true, matches only a transaction whose
    /// display stayed in place as the Transit Display on `display`.
    pub fn idempotent_for_display(
        &self,
        display: DisplayId,
        session_key: Option<&str>,
        require_parked_transit: bool,
    ) -> Option<&EndDisplayTransaction> {
        let session_key = session_key?;
        let &lifetime = self.latest_by_display.get(&display)?;
        let tx = self.get(display, lifetime)?;
        if tx.reason != EndReason::Finished || tx.session_key.as_deref() != Some(session_key) {
            return None;
        }
        if require_parked_transit
            && (!tx.parked_in_place_transit || tx.transit_display() != Some(display))
        {
            return None;
        }
        Some(tx)
    }

    pub fn len(&self) -> usize {
        self.active.len() + self.settled.len()
    }

    pub fn active_len(&self) -> usize {
        self.active.len()
    }

    pub fn settled_len(&self) -> usize {
        self.settled.len()
    }

    pub fn is_empty(&self) -> bool {
        self.active.is_empty() && self.settled.is_empty()
    }

    pub fn begin_returning(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) -> Result<(), TransitionError> {
        self.mutate(display, lifetime, |tx| tx.begin_returning(window))
    }

    pub fn defer_for_turn(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) -> Result<(), TransitionError> {
        self.mutate(display, lifetime, |tx| tx.defer_for_turn(window))
    }

    pub fn track_deferred_handover(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        target: WindowTarget,
        app: Option<String>,
    ) -> Result<(), TransitionError> {
        self.mutate(display, lifetime, |tx| {
            tx.track_deferred_handover(target, app);
            Ok(())
        })
    }

    /// See [`EndDisplayTransaction::release`].
    pub fn release(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        review: ReviewWindow,
    ) -> Result<(), TransitionError> {
        self.mutate(display, lifetime, |tx| tx.release(review))
    }

    /// See [`EndDisplayTransaction::add_review`].
    pub fn add_review(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        review: ReviewWindow,
    ) -> Result<(), TransitionError> {
        self.mutate(display, lifetime, |tx| {
            tx.add_review(review);
            Ok(())
        })
    }

    pub fn mark_handed_off(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) -> Result<(), TransitionError> {
        self.mutate(display, lifetime, |tx| tx.mark_handed_off(window))
    }

    pub fn confirm_returned(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) -> Result<(), TransitionError> {
        self.mutate(display, lifetime, |tx| tx.confirm_returned(window))
    }

    pub fn confirm_transit(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
        transit_display: DisplayId,
    ) -> Result<(), TransitionError> {
        self.mutate(display, lifetime, |tx| {
            tx.confirm_transit(window, transit_display)
        })
    }

    pub fn confirm_all_parked_in_transit(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        targets: &[WindowTarget],
        transit_display: DisplayId,
    ) -> Result<(), TransitionError> {
        self.mutate(display, lifetime, |tx| {
            tx.confirm_all_parked_in_transit(targets, transit_display)
        })
    }

    pub fn fail(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
        reason: impl Into<String>,
    ) -> Result<(), TransitionError> {
        let reason = reason.into();
        self.mutate(display, lifetime, |tx| tx.fail(window, reason))
    }

    pub fn fail_all_returning(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        reason: impl Into<String>,
    ) -> Result<usize, TransitionError> {
        let reason = reason.into();
        self.mutate(display, lifetime, |tx| tx.fail_all_returning(reason))
    }

    fn mutate<T>(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        f: impl FnOnce(&mut EndDisplayTransaction) -> Result<T, TransitionError>,
    ) -> Result<T, TransitionError> {
        let key = (display, lifetime);
        if let Some(tx) = self.active.get_mut(&key) {
            let out = f(tx);
            if tx.is_settled()
                && let Some(settled_tx) = self.active.remove(&key)
            {
                self.insert_settled(key, settled_tx);
            }
            return out;
        }
        if let Some(tx) = self.settled.get_mut(&key) {
            let out = f(tx);
            if !tx.is_settled()
                && let Some(reopened) = self.settled.remove(&key)
            {
                self.settled_order.retain(|k| *k != key);
                self.active.insert(key, reopened);
            }
            return out;
        }
        Err(TransitionError::UnknownTransaction { display, lifetime })
    }
}
