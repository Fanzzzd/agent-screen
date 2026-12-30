use super::{DisplayId, DisplayRole, Displays, Moved, Origin, Record, WindowId, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;

impl<H> Displays<H> {
    /// Claim a stray and protect its turn until placement finishes. Returns
    /// the record serial for rollback and the token for `Turns::placed`.
    pub fn claim_stray(&mut self, id: DisplayId, target: WindowTarget) -> Option<(u64, u64)> {
        let serial = self.claim_unproven_on(id, target, Origin::Placed)?;
        Some((serial, self.turns.placing(target.window_id)))
    }

    /// Whether a window off every Agent Display is display `id`'s to place:
    /// a stray of it or of another live display of its session, so a
    /// window an app the session started on one display opened on the
    /// user's screen goes onto whichever of its displays asks (ADR 0016).
    /// `recorded_elsewhere` is whether a display of another session, or
    /// one no session uses, records it.
    pub fn is_session_stray(
        &self,
        id: DisplayId,
        target: WindowTarget,
        recorded_elsewhere: bool,
        source: DisplayRole,
        held_on_source: bool,
    ) -> bool {
        let Some(d) = self.get(id) else {
            return false;
        };
        // Taken back on any display (live or Review) of the session, it is the
        // user's on all of them, even in an app the session started (#413).
        if self.returned_in_session(id, target.window_id) {
            return false;
        }
        let mut displays = vec![d];
        if let Some(key) = d.session() {
            displays.extend(
                self.of_session(key)
                    .into_iter()
                    .filter(|&o| o != id)
                    .filter_map(|o| self.get(o)),
            );
        }
        displays
            .iter()
            .any(|d| d.is_stray_from(target, recorded_elsewhere, source, held_on_source))
    }

    /// Move a window's record from display `from` to display `to`, both
    /// live displays of one session, as `place_window` moves it between them.
    /// The record keeps its origin, Disposition and home, so a Handover
    /// stays a Handover and still goes home. A window `from` never recorded
    /// becomes `to`'s as launched when `from`'s session started its app,
    /// placed otherwise, with nothing to prove it (`Record::proven`). Returns what `undo_move` needs if the move fails.
    /// `on_from`: the window sits on `from`, so a Takeover there holds it.
    /// A stray `from` recorded sits on the user's screen instead. A window
    /// the user took back or made stays theirs either way.
    pub fn move_between(
        &mut self,
        from: DisplayId,
        to: DisplayId,
        target: WindowTarget,
        on_from: bool,
    ) -> Result<Moved, String> {
        if from == to || !self.same_session(from, to) {
            return Err(format!(
                "display {from} isn't another live display of this session"
            ));
        }
        let source = self.get(from).ok_or("the display has ended")?;
        let window = target.window_id;
        if self.users_window(from, to, window) {
            return Err(format!(
                "window {window} is the user's: they took it back or opened it themselves. Ask them to hand it over"
            ));
        }
        if on_from && source.takeover {
            return Err(format!(
                "the user is operating display {from}, where the window is. Call wait_for_control on it, or ask the user to hand it back"
            ));
        }
        if source.handing_over.contains_key(&target.window_id) {
            return Err(
                "the window is being handed over right now; wait for that placement to finish"
                    .into(),
            );
        }
        let launched = source.started.contains(&target.pid);
        let record = source.records.get(&target.window_id).cloned();
        let before_to = self
            .get(to)
            .and_then(|d| d.records.get(&target.window_id).cloned());
        let moved = record.clone().unwrap_or(Record {
            target,
            origin: if launched {
                Origin::Launched
            } else {
                Origin::Placed
            },
            disposition: None,
            home: None,
            left: false,
            pending_recovery: false,
            proven: false,
        });
        let from_lifetime = self.get(from).map_or(0, |d| d.lifetime);
        let to_lifetime = self.get(to).map_or(0, |d| d.lifetime);
        let mut from_serial = 0;
        if let Some(d) = self.get_mut(from) {
            d.forget(target.window_id);
            from_serial = d.record_serial(target.window_id).unwrap_or(0);
        }
        let mut to_serial = 0;
        if let Some(d) = self.get_mut(to) {
            // Placed on `to` now, wherever it had gone from `from`.
            d.records.insert(
                target.window_id,
                Record {
                    target,
                    left: false,
                    ..moved
                },
            );
            // Its own window again on this display (ADR 0017).
            d.given.remove(&target.window_id);
            to_serial = d.bump_record_serial(target.window_id);
        }
        let placing = self.turns.placing_within(target.window_id, from, to);
        self.publish_recorded_owners();
        Ok(Moved {
            from,
            to,
            from_lifetime,
            to_lifetime,
            from_serial,
            to_serial,
            target,
            record,
            before_to,
            placing,
        })
    }

    /// The window `move_between` moved landed on `to`, or the placement
    /// ended without `undo_move`: window lookups may start again (#501).
    pub fn placed(&mut self, moved: &Moved) {
        self.turns.placed(moved.target.window_id, moved.placing);
    }

    /// Whether the user took window `window` back or made it, on `from`, `to`,
    /// or any other display (live or Review) of their session: then it is
    /// theirs, and no Placement moves it (#413).
    fn users_window(&self, from: DisplayId, to: DisplayId, window: WindowId) -> bool {
        self.returned_in_session(from, window)
            || self.returned_in_session(to, window)
            || [from, to].iter().any(|&d| {
                self.get(d).is_some_and(|d| {
                    d.user_made.contains(&window)
                        || d.owner_session().is_some_and(|key| {
                            self.list.iter().any(|o| {
                                o.owner_session() == Some(key) && o.user_made.contains(&window)
                            })
                        })
                })
            })
    }

    /// Of an app's windows on the session's other displays, in the order
    /// found, the first `place_window` may move onto display `to`: not one
    /// the user took back or made, nor one on a display the user is
    /// operating. None when every one is refused.
    pub fn first_movable(
        &self,
        to: DisplayId,
        found: &[(DisplayId, WindowTarget)],
    ) -> Option<(DisplayId, WindowTarget)> {
        found
            .iter()
            .find(|&&(from, target)| {
                self.same_session(from, to)
                    && !self.users_window(from, to, target.window_id)
                    && self.get(from).is_some_and(|d| !d.takeover)
            })
            .copied()
    }

    /// The window didn't reach display `to`: put both records back as they
    /// were, unless a Take Back or another Placement/Hand Over changed them
    /// since (#413).
    pub fn undo_move(&mut self, moved: Moved) {
        let window = moved.target.window_id;
        self.placed(&moved);
        let to_same = self
            .get(moved.to)
            .is_some_and(|d| d.lifetime == moved.to_lifetime);
        let from_same = self
            .get(moved.from)
            .is_some_and(|d| d.lifetime == moved.from_lifetime);
        // Validate destination and global ownership FIRST: if another display
        // now owns or is handing over `window` (e.g. an onward transfer B->C),
        // or if a newer Hand Over/placement replaced our record on `to`, never
        // clobber `to` or resurrect `from` (#413).
        let owned_elsewhere = self.list.iter().any(|d| {
            d.id != moved.to
                && (d.records.contains_key(&window) || d.handing_over.contains_key(&window))
        });
        let replaced_on_to = to_same
            && self.get(moved.to).is_some_and(|d| {
                d.handing_over.contains_key(&window)
                    || d.given.contains(&window)
                    || (d.records.contains_key(&window)
                        && d.record_serial(window) != Some(moved.to_serial))
            });
        if owned_elsewhere || replaced_on_to {
            return;
        }
        // If any display (live or Review) of the session recorded a Take Back
        // meanwhile, the window is the user's and neither side gets its record
        // back (#413).
        let returned_any = (to_same && self.returned_in_session(moved.to, window))
            || (from_same && self.returned_in_session(moved.from, window));
        if returned_any {
            if to_same
                && let Some(d) = self.get_mut(moved.to)
                && !d.handing_over.contains_key(&window)
                && d.record_serial(window) == Some(moved.to_serial)
            {
                d.forget(window);
            }
            if from_same
                && let Some(d) = self.get_mut(moved.from)
                && !d.handing_over.contains_key(&window)
                && d.record_serial(window) == Some(moved.from_serial)
            {
                d.forget(window);
            }
            self.publish_recorded_owners();
            return;
        }
        // Without a session return, if `to` is still on `to_lifetime`, it must
        // still hold this move's exact record and serial (if forgotten or
        // transferred onward since, do not resurrect `from`).
        if to_same
            && self.get(moved.to).is_some_and(|d| {
                !d.records.contains_key(&window) || d.record_serial(window) != Some(moved.to_serial)
            })
        {
            return;
        }
        if to_same && let Some(d) = self.get_mut(moved.to) {
            match moved.before_to {
                Some(record) => {
                    d.records.insert(window, record);
                    d.bump_record_serial(window);
                }
                None => d.forget(window),
            }
        }
        if from_same
            && let Some(record) = moved.record
            && let Some(d) = self.get_mut(moved.from)
            && !d.handing_over.contains_key(&window)
            && !d.records.contains_key(&window)
            && d.record_serial(window) == Some(moved.from_serial)
        {
            d.records.insert(window, record);
            d.bump_record_serial(window);
        }
        if to_same && from_same {
            self.turns.moved_within(window, moved.to, moved.from);
        }
        self.publish_recorded_owners();
    }
}
