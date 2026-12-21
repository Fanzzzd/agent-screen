use super::{EndDisplayTransaction, KEEP, TransitionError};
use crate::model::{DisplayId, EndReason, WindowId, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::{BTreeMap, VecDeque};

/// Bounded registry of display-end transactions keyed by `(display_id, lifetime)`.
#[derive(Clone, Debug, Default)]
pub struct EndTransactions {
    order: VecDeque<(DisplayId, u64)>,
    entries: BTreeMap<(DisplayId, u64), EndDisplayTransaction>,
    latest_by_display: BTreeMap<DisplayId, u64>,
}

impl EndTransactions {
    pub const fn new() -> Self {
        Self {
            order: VecDeque::new(),
            entries: BTreeMap::new(),
            latest_by_display: BTreeMap::new(),
        }
    }

    /// Register a new transaction for `(tx.display_id, tx.lifetime)`. Returns
    /// `false` without overwriting when that `(display_id, lifetime)` already
    /// has a transaction (re-entrant/idempotent protection).
    pub fn begin(&mut self, tx: EndDisplayTransaction) -> bool {
        let key = (tx.display_id, tx.lifetime);
        if self.entries.contains_key(&key) {
            return false;
        }
        if self.order.len() >= KEEP {
            self.evict_one();
        }
        self.latest_by_display.insert(tx.display_id, tx.lifetime);
        self.order.push_back(key);
        self.entries.insert(key, tx);
        true
    }

    fn evict_one(&mut self) {
        let evict_pos = self
            .order
            .iter()
            .position(|key| {
                self.entries
                    .get(key)
                    .is_none_or(EndDisplayTransaction::is_settled)
            })
            .unwrap_or(0);
        if let Some(evicted) = self.order.remove(evict_pos) {
            self.entries.remove(&evicted);
            if self.latest_by_display.get(&evicted.0) == Some(&evicted.1) {
                self.latest_by_display.remove(&evicted.0);
            }
        }
    }

    pub fn get(&self, display: DisplayId, lifetime: u64) -> Option<&EndDisplayTransaction> {
        self.entries.get(&(display, lifetime))
    }

    pub fn get_mut(
        &mut self,
        display: DisplayId,
        lifetime: u64,
    ) -> Option<&mut EndDisplayTransaction> {
        self.entries.get_mut(&(display, lifetime))
    }

    pub fn is_returning(&self, display: DisplayId, lifetime: u64) -> bool {
        self.get(display, lifetime)
            .is_some_and(|tx| !tx.is_settled())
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
        let tx = self.entries.get(&(display, lifetime))?;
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
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn begin_returning(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) -> Result<(), TransitionError> {
        self.require_mut(display, lifetime)?.begin_returning(window)
    }

    pub fn defer_for_turn(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) -> Result<(), TransitionError> {
        self.require_mut(display, lifetime)?.defer_for_turn(window)
    }

    pub fn track_deferred_handover(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        target: WindowTarget,
        app: Option<String>,
    ) -> Result<(), TransitionError> {
        self.require_mut(display, lifetime)?
            .track_deferred_handover(target, app);
        Ok(())
    }

    pub fn mark_handed_off(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) -> Result<(), TransitionError> {
        self.require_mut(display, lifetime)?.mark_handed_off(window)
    }

    pub fn confirm_returned(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) -> Result<(), TransitionError> {
        self.require_mut(display, lifetime)?
            .confirm_returned(window)
    }

    pub fn confirm_transit(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
        transit_display: DisplayId,
    ) -> Result<(), TransitionError> {
        self.require_mut(display, lifetime)?
            .confirm_transit(window, transit_display)
    }

    pub fn confirm_all_parked_in_transit(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        targets: &[WindowTarget],
        transit_display: DisplayId,
    ) -> Result<(), TransitionError> {
        self.require_mut(display, lifetime)?
            .confirm_all_parked_in_transit(targets, transit_display)
    }

    pub fn fail(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
        reason: impl Into<String>,
    ) -> Result<(), TransitionError> {
        self.require_mut(display, lifetime)?.fail(window, reason)
    }

    pub fn fail_all_returning(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        reason: impl Into<String>,
    ) -> Result<usize, TransitionError> {
        self.require_mut(display, lifetime)?
            .fail_all_returning(reason)
    }

    fn require_mut(
        &mut self,
        display: DisplayId,
        lifetime: u64,
    ) -> Result<&mut EndDisplayTransaction, TransitionError> {
        self.get_mut(display, lifetime)
            .ok_or(TransitionError::UnknownTransaction { display, lifetime })
    }
}
