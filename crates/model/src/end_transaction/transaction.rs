use super::{
    EndDisplayState, FailedHandover, HandoverEntry, HandoverReturnState, ReviewWindow,
    TransactionSummary, TransitionError,
};
use crate::model::{DisplayId, EndReason, WindowId, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::{BTreeMap, BTreeSet};

/// Explicit state machine for one ended virtual Agent Display `(display_id, lifetime)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndDisplayTransaction {
    pub display_id: DisplayId,
    pub lifetime: u64,
    pub reason: EndReason,
    pub session_key: Option<String>,
    pub review_windows: Vec<ReviewWindow>,
    pub handovers: BTreeMap<WindowId, HandoverEntry>,
    /// Handovers transferred to another live Agent Session via Window Turn
    /// instead of returning to the user.
    pub handed_off: BTreeSet<WindowId>,
    /// True when the display itself stayed in place as the Transit Display.
    pub parked_in_place_transit: bool,
}

impl EndDisplayTransaction {
    /// Construct a new transaction for ended display `(display_id, lifetime)`.
    ///
    /// Handovers start in [`HandoverReturnState::Returning`] and only move to
    /// `Returned`, `Transit`, or `Failed` via explicit confirmation/failure
    /// transitions.
    pub fn new(
        display_id: DisplayId,
        lifetime: u64,
        reason: EndReason,
        session_key: Option<String>,
        review_windows: Vec<ReviewWindow>,
        handovers: impl IntoIterator<Item = (WindowTarget, Option<String>, bool)>,
    ) -> Self {
        let mut map = BTreeMap::new();
        if reason.returns_handovers() {
            for (target, app, deferred_for_turn) in handovers {
                map.insert(
                    target.window_id,
                    HandoverEntry {
                        target,
                        app,
                        state: HandoverReturnState::Returning { deferred_for_turn },
                    },
                );
            }
        }
        Self {
            display_id,
            lifetime,
            reason,
            session_key,
            review_windows,
            handovers: map,
            handed_off: BTreeSet::new(),
            parked_in_place_transit: false,
        }
    }

    /// Derive the display-level transaction state with strict precedence:
    /// `Returning > Failed > Review > Transit > Returned`.
    pub fn state(&self) -> EndDisplayState {
        if self.has_returning() {
            EndDisplayState::Returning
        } else if self.has_failed() {
            EndDisplayState::Failed
        } else if !self.review_windows.is_empty() {
            EndDisplayState::Review
        } else if self.has_transit() {
            EndDisplayState::Transit
        } else {
            EndDisplayState::Returned
        }
    }

    pub fn has_returning(&self) -> bool {
        self.handovers.values().any(|h| h.state.is_returning())
    }

    pub fn has_failed(&self) -> bool {
        self.handovers
            .values()
            .any(|h| matches!(h.state, HandoverReturnState::Failed { .. }))
    }

    pub fn has_transit(&self) -> bool {
        self.handovers
            .values()
            .any(|h| matches!(h.state, HandoverReturnState::Transit { .. }))
    }

    pub fn is_settled(&self) -> bool {
        self.state().is_terminal()
    }

    /// An ended display must not be swept empty while handover returns or
    /// transit probes are still in flight.
    pub fn allows_sweep(&self) -> bool {
        !self.has_returning()
    }

    pub fn returning_ids(&self) -> Vec<WindowId> {
        self.handovers
            .iter()
            .filter_map(|(&id, h)| h.state.is_returning().then_some(id))
            .collect()
    }

    pub fn returned_ids(&self) -> Vec<WindowId> {
        self.handovers
            .iter()
            .filter_map(|(&id, h)| matches!(h.state, HandoverReturnState::Returned).then_some(id))
            .collect()
    }

    pub fn transit_ids(&self) -> Vec<WindowId> {
        self.handovers
            .iter()
            .filter_map(|(&id, h)| {
                matches!(h.state, HandoverReturnState::Transit { .. }).then_some(id)
            })
            .collect()
    }

    pub fn transit_display(&self) -> Option<DisplayId> {
        self.handovers.values().find_map(|h| match h.state {
            HandoverReturnState::Transit { display } => Some(display),
            _ => None,
        })
    }

    pub fn failed_handovers(&self) -> Vec<FailedHandover> {
        self.handovers
            .values()
            .filter_map(|h| match &h.state {
                HandoverReturnState::Failed { reason } => Some(FailedHandover {
                    window_id: h.target.window_id,
                    app: h.app.clone(),
                    reason: reason.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    pub fn summary(&self) -> TransactionSummary {
        TransactionSummary {
            state: self.state(),
            review: self.review_windows.clone(),
            returning: self.returning_ids(),
            returned: self.returned_ids(),
            transit: self.transit_ids(),
            transit_display: self.transit_display(),
            failed: self.failed_handovers(),
        }
    }

    /// Track a Handover whose return was deferred by Window Turn (including a
    /// window that rolled back or landed onto this ended display), or a
    /// window claimed as a Handover after the display ended (#700). Tracked,
    /// it is no Review window: no window is in both.
    pub fn track_deferred_handover(&mut self, target: WindowTarget, app: Option<String>) {
        if !self.reason.returns_handovers() {
            return;
        }
        let w = target.window_id;
        self.review_windows.retain(|r| r.window_id != w);
        if let Some(entry) = self.handovers.get_mut(&w) {
            if entry.state.is_returning() {
                entry.state = HandoverReturnState::Returning {
                    deferred_for_turn: true,
                };
            }
            return;
        }
        self.handed_off.remove(&w);
        self.handovers.insert(
            w,
            HandoverEntry {
                target,
                app,
                state: HandoverReturnState::Returning {
                    deferred_for_turn: true,
                },
            },
        );
    }

    /// Ensure an active Handover return is tracked in `Returning { deferred_for_turn: false }`.
    pub fn begin_returning(&mut self, window: WindowId) -> Result<(), TransitionError> {
        let entry = self.returning_entry_mut(window)?;
        entry.state = HandoverReturnState::Returning {
            deferred_for_turn: false,
        };
        Ok(())
    }

    /// Mark an in-flight Handover as deferred while a Window Turn transfer runs.
    pub fn defer_for_turn(&mut self, window: WindowId) -> Result<(), TransitionError> {
        let entry = self.returning_entry_mut(window)?;
        entry.state = HandoverReturnState::Returning {
            deferred_for_turn: true,
        };
        Ok(())
    }

    /// Stop waiting for a returning window that stays where it is, for
    /// `review`.
    pub fn release(&mut self, review: ReviewWindow) -> Result<(), TransitionError> {
        self.returning_entry(review.window_id)?;
        self.handovers.remove(&review.window_id);
        self.add_review(review);
        Ok(())
    }

    /// List a window that stays for review, as one that opened after the
    /// display ended, unless the end tracks or lists it already.
    pub fn add_review(&mut self, review: ReviewWindow) {
        let window = review.window_id;
        if !self.handovers.contains_key(&window)
            && !self.handed_off.contains(&window)
            && !self.review_windows.iter().any(|r| r.window_id == window)
        {
            self.review_windows.push(review);
        }
    }

    /// Record that a Handover moved to another live Agent Session via Window
    /// Turn instead of returning to the user.
    pub fn mark_handed_off(&mut self, window: WindowId) -> Result<(), TransitionError> {
        let _ = self.returning_entry_mut(window)?;
        self.handovers.remove(&window);
        self.handed_off.insert(window);
        Ok(())
    }

    /// Confirm that `window` returned to the user's screen or Dock (or closed).
    pub fn confirm_returned(&mut self, window: WindowId) -> Result<(), TransitionError> {
        let entry = self.returning_entry_mut(window)?;
        entry.state = HandoverReturnState::Returned;
        Ok(())
    }

    /// Confirm that `window` is waiting on Transit Display `transit_display`.
    pub fn confirm_transit(
        &mut self,
        window: WindowId,
        transit_display: DisplayId,
    ) -> Result<(), TransitionError> {
        let entry = self.returning_entry_mut(window)?;
        entry.state = HandoverReturnState::Transit {
            display: transit_display,
        };
        if transit_display == self.display_id {
            self.parked_in_place_transit = true;
        }
        Ok(())
    }

    /// Atomically confirm that every window in `targets` parked in Transit on
    /// `transit_display`. Refuses without mutating if any target is missing or
    /// already terminal.
    pub fn confirm_all_parked_in_transit(
        &mut self,
        targets: &[WindowTarget],
        transit_display: DisplayId,
    ) -> Result<(), TransitionError> {
        for target in targets {
            let _ = self.returning_entry(target.window_id)?;
        }
        for target in targets {
            if let Some(entry) = self.handovers.get_mut(&target.window_id) {
                entry.state = HandoverReturnState::Transit {
                    display: transit_display,
                };
            }
        }
        if !targets.is_empty() && transit_display == self.display_id {
            self.parked_in_place_transit = true;
        }
        Ok(())
    }

    /// Explicitly fail returning `window` with a non-empty `reason`.
    pub fn fail(
        &mut self,
        window: WindowId,
        reason: impl Into<String>,
    ) -> Result<(), TransitionError> {
        let reason = reason.into();
        if reason.trim().is_empty() {
            return Err(TransitionError::EmptyFailureReason);
        }
        let entry = self.returning_entry_mut(window)?;
        entry.state = HandoverReturnState::Failed { reason };
        Ok(())
    }

    /// Fail every handover still in `Returning` with `reason`, leaving already
    /// terminal handovers untouched. Returns the number of handovers failed.
    pub fn fail_all_returning(
        &mut self,
        reason: impl Into<String>,
    ) -> Result<usize, TransitionError> {
        let reason = reason.into();
        if reason.trim().is_empty() {
            return Err(TransitionError::EmptyFailureReason);
        }
        let mut count = 0;
        for entry in self.handovers.values_mut() {
            if entry.state.is_returning() {
                entry.state = HandoverReturnState::Failed {
                    reason: reason.clone(),
                };
                count += 1;
            }
        }
        Ok(count)
    }

    fn returning_entry(&self, window: WindowId) -> Result<&HandoverEntry, TransitionError> {
        let entry = self
            .handovers
            .get(&window)
            .ok_or(TransitionError::UnknownWindow { window })?;
        if entry.state.is_terminal() {
            return Err(TransitionError::AlreadyTerminal {
                window,
                current: entry.state.clone(),
            });
        }
        Ok(entry)
    }

    fn returning_entry_mut(
        &mut self,
        window: WindowId,
    ) -> Result<&mut HandoverEntry, TransitionError> {
        let entry = self
            .handovers
            .get_mut(&window)
            .ok_or(TransitionError::UnknownWindow { window })?;
        if entry.state.is_terminal() {
            return Err(TransitionError::AlreadyTerminal {
                window,
                current: entry.state.clone(),
            });
        }
        Ok(entry)
    }
}
