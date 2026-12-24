use super::{
    Avail, Away, DisplayId, Ev, Event, Holder, Intent, Next, NoSay, Record,
    SHORT_VISIT_STARVATION_MS, Saved, Slot, Turn, Waiter, Whose, Why, WindowId, avail_with_promise,
    peer,
};
use crate::held::Transfer;
use crate::model::{Display, Displays, Disposition, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeMap;

impl<H> Displays<H> {
    /// Display `id`'s label for `peer` and `from`.
    pub(super) fn peer_of(&self, id: DisplayId) -> Option<String> {
        let d = self.get(id)?;
        Some(match &d.owner {
            Some(o) => peer(&o.client, &o.title),
            None => d.label(),
        })
    }

    /// Whether display `id`, which doesn't show `window`, still has a say
    /// in its turn: its turn says the display has it, or the window is
    /// away from it on a visit (rule 12). Otherwise the display that has
    /// it, or the move that runs, so a `turn` meant for the window isn't
    /// dropped unheard (#542).
    pub fn turn_say(&self, id: DisplayId, window: WindowId) -> Result<(), NoSay> {
        let holder = match self.turns.slot(window) {
            // Rule 12 holds through a move: `done` gives up the return.
            Some(s) if s.away.as_ref().is_some_and(|a| a.from == id) => return Ok(()),
            // The turn it lands with replaces any said meanwhile.
            Some(s) if s.moving => return Err(NoSay::Moving { to: s.moving_to }),
            Some(s) if s.holder == id => return Ok(()),
            Some(s) => Some(s.holder),
            None => self.recorded_display_of(window),
        };
        // A window that left on its own is on the user's screen (ADR
        // 0018): no display has it to say its turn.
        let left = |d: DisplayId| {
            self.get(d)
                .and_then(|d| d.records.get(&window))
                .is_some_and(|r| r.left)
        };
        match holder.filter(|&d| !left(d)) {
            Some(holder) if holder == id => Ok(()),
            Some(holder) => Err(NoSay::Elsewhere {
                holder,
                whose: if self.same_session(id, holder) {
                    Whose::Ours
                } else if self.get(holder).and_then(|d| d.session()).is_some() {
                    Whose::Theirs
                } else {
                    Whose::Nobodys
                },
            }),
            None => Err(NoSay::Nowhere),
        }
    }

    /// The holder's display as a turn sees it.
    pub fn turn_holder(&self, id: DisplayId) -> Holder {
        let d = self.get(id);
        Holder {
            takeover: d.is_some_and(|d| d.takeover),
            grace: d.is_some_and(|d| d.grace_since_ms().is_some()),
        }
    }

    /// What a session asking for `window` may do now. None when it has no
    /// turn or line.
    pub fn turn_avail(&self, window: WindowId, now_ms: u64) -> Option<Avail> {
        let slot = self.turns.slot(window)?;
        Some(avail_with_promise(
            slot.turn,
            &self.turns.usage_of(slot.holder, window),
            slot.released,
            slot.yield_at_ms,
            slot.at_step_end,
            self.turn_holder(slot.holder),
            self.turns.idle(),
            now_ms,
        ))
    }

    /// Pick the next live in-flight waiter, honoring short-visit priority
    /// (`expect_seconds <= 30`) unless the earliest waiter has already waited
    /// past [`SHORT_VISIT_STARVATION_MS`] (#412).
    fn pick_waiter(&self, slot: &Slot, now_ms: u64) -> Option<DisplayId> {
        let live = |id: DisplayId| self.get(id).is_some_and(Display::is_live);
        let eligible: Vec<&Waiter> = slot
            .waiters
            .iter()
            .filter(|w| w.in_flight && w.display != slot.holder && live(w.display))
            .collect();
        Self::select_waiter(&eligible, now_ms).map(|w| w.display)
    }

    fn select_waiter<'a>(eligible: &[&'a Waiter], now_ms: u64) -> Option<&'a Waiter> {
        let first = *eligible.first()?;
        let starved = now_ms.saturating_sub(first.since_ms) >= SHORT_VISIT_STARVATION_MS;
        if !starved && let Some(&short) = eligible.iter().find(|w| w.is_short_visit()) {
            return Some(short);
        }
        Some(first)
    }

    /// The live waiter next in line for `slot`, honoring short-visit priority
    /// and the 60 s starvation floor (for Peek and Viewer UI, #412). Prefers
    /// in-flight waiters (matching [`Self::pick_waiter`]) and falls back to
    /// queued live waiters when none is currently in flight.
    pub fn next_waiter<'a>(&self, slot: &'a Slot, now_ms: u64) -> Option<&'a Waiter> {
        let live = |id: DisplayId| self.get(id).is_some_and(Display::is_live);
        let in_flight: Vec<&'a Waiter> = slot
            .waiters
            .iter()
            .filter(|w| w.in_flight && w.display != slot.holder && live(w.display))
            .collect();
        if let Some(chosen) = Self::select_waiter(&in_flight, now_ms) {
            return Some(chosen);
        }
        let queued: Vec<&'a Waiter> = slot
            .waiters
            .iter()
            .filter(|w| w.display != slot.holder && live(w.display) && !w.expired(now_ms))
            .collect();
        Self::select_waiter(&queued, now_ms)
    }

    /// The first live waiter with a call in flight, and the live session
    /// the window goes back to.
    fn turn_parties(&self, slot: &Slot, now_ms: u64) -> (Option<DisplayId>, Option<DisplayId>) {
        let live = |id: DisplayId| self.get(id).is_some_and(Display::is_live);
        let first = self.pick_waiter(slot, now_ms);
        let from = slot.away.as_ref().map(|a| a.from).filter(|&f| live(f));
        (first, from)
    }

    /// Rules 10, 14, 15 for a holder whose display ended, or is about to:
    /// a window it took on a visit goes back, and one a session waits for
    /// goes on, unless the holder keeps it for the user's review.
    pub(super) fn turn_on_end(&self, window: WindowId, slot: &Slot, now_ms: u64) -> Next {
        let (first, from) = self.turn_parties(slot, now_ms);
        let kept = self
            .get(slot.holder)
            .and_then(|d| d.records.get(&window))
            .is_some_and(|r| r.disposition == Some(Disposition::Keep));
        let returning_short_visit = slot.away.as_ref().is_some_and(|a| a.short_visit);
        match (first, from) {
            (_, Some(from)) if returning_short_visit => Next::Back(from, Why::End),
            (Some(to), _) if from.is_some() || !kept => Next::To(to, Why::End),
            (_, Some(from)) => Next::Back(from, Why::End),
            _ => Next::Stay,
        }
    }

    /// Rules 10, 13, 14 + #412 short visits: where `window` goes next.
    pub fn turn_next(&self, window: WindowId, now_ms: u64) -> Next {
        let Some(slot) = self.turns.slot(window) else {
            return Next::Stay;
        };
        if slot.moving {
            return Next::Stay;
        }
        if !self.get(slot.holder).is_some_and(Display::is_live) {
            return self.turn_on_end(window, slot, now_ms);
        }
        let (first, from) = self.turn_parties(slot, now_ms);
        let why = match self.turn_avail(window, now_ms) {
            Some(Avail::Visit)
                if slot.turn == Turn::Free
                    || slot.at_step_end
                    || slot.yield_at_ms.is_some_and(|at| now_ms >= at) =>
            {
                Why::Free
            }
            Some(Avail::Visit) => Why::Idle,
            Some(Avail::Keep) => Why::Done,
            _ => {
                // Short visit (`expect_seconds <= 30`) jumps in between the
                // holder's steps without waiting for the 30 s idle timeout, as
                // long as no call is in flight, the holder is not in Takeover
                // or Disconnect Grace, no future yield promise locks the window,
                // the window is not already away on a visit, and `pick_waiter`
                // selects a short visitor (honoring the 60 s anti-starvation
                // floor for earlier long waiters) (#412).
                let holder = self.turn_holder(slot.holder);
                let usage = self.turns.usage_of(slot.holder, window);
                let between_steps = usage.inputs == 0 && usage.reads == 0 && usage.waits == 0;
                let locked_by_promise = slot.yield_at_ms.is_some_and(|at| now_ms < at);
                if slot.away.is_none()
                    && !holder.takeover
                    && !holder.grace
                    && between_steps
                    && !locked_by_promise
                    && let Some(short_id) = first
                    && slot
                        .waiters
                        .iter()
                        .any(|w| w.display == short_id && w.is_short_visit())
                {
                    return Next::To(short_id, Why::ShortVisit);
                }
                return Next::Stay;
            }
        };
        let returning_short_visit = slot.away.as_ref().is_some_and(|a| a.short_visit);
        match (first, from) {
            (_, Some(from)) if returning_short_visit => Next::Back(from, why),
            (Some(to), _) => Next::To(to, why),
            (None, Some(from)) => Next::Back(from, why),
            (None, None) => Next::Stay,
        }
    }

    /// Display `id`'s waiting call for `window` has it: its turn says so,
    /// and no move of it runs. A record alone proves nothing: a move puts
    /// it on the display before the window lands, and a Take Back can drop
    /// the turn mid-move. With no turn left the call answers that, and
    /// its repeat finds the window wherever it is (#513).
    pub fn turn_landed(&self, window: WindowId, id: DisplayId) -> bool {
        self.turn_landed_by(window, id, u64::MAX)
    }

    /// The next check may be late. Only a move committed by the deadline
    /// lets that call apply its frame (#526).
    pub fn turn_landed_by(&self, window: WindowId, id: DisplayId, deadline_ms: u64) -> bool {
        self.turns
            .slot(window)
            .is_some_and(|s| s.holder == id && !s.moving && s.landed_ms <= deadline_ms)
    }

    /// Rule 15: the windows display `id` has that go on by turn, not home
    /// or closed, when it ends: to the session it took them from, or to a
    /// session waiting. Dismissing it leaves them out, and so do the
    /// Handovers its end sends home. A window already moving off it
    /// counts too, so dismissing never sends it home mid-move.
    pub fn turn_leaving(&self, id: DisplayId) -> Vec<WindowId> {
        self.turns
            .slots()
            .filter(|&(&w, s)| self.leaves_by_turn(id, w, s))
            .map(|(&w, _)| w)
            .collect()
    }

    fn leaves_by_turn(&self, id: DisplayId, w: WindowId, s: &Slot) -> bool {
        (s.holder == id && (s.moving || self.turn_on_end(w, s, 0) != Next::Stay))
            || (s.moving && s.moving_to == Some(id))
    }

    /// Rule 15: display `id` still has windows that go on by turn, or one
    /// moving off it. It stays until they have gone, so none lands on the
    /// user's screen as the display goes.
    pub fn turn_waits_on(&self, id: DisplayId) -> bool {
        self.turns
            .slots()
            .any(|(&w, s)| self.leaves_by_turn(id, w, s))
    }

    /// The move of `target` from display `from` to `to` starts (rules 9,
    /// 20, 22): [`Displays::transfer`] first (or
    /// [`Displays::transfer_stranded_on_review`] when `stranded_review` is
    /// true, #414), then the move's turn, so a refused move leaves no slot
    /// behind. Every move has a turn, so both sides hear it.
    pub fn turn_transfer_on_review(
        &mut self,
        from: DisplayId,
        to: DisplayId,
        target: WindowTarget,
        app: &str,
        _now_ms: u64,
        stranded_review: bool,
    ) -> Result<Transfer, String> {
        let mut moved = if stranded_review {
            self.transfer_stranded_on_review(from, to, target)?
        } else {
            self.transfer(from, to, target)?
        };
        let w = target.window_id;
        let origin = moved.record.origin;
        self.turns.ensure_slot(w, from, target.pid, app);
        moved.move_token = self.turns.start_moving_to_with_origin(w, to, Some(origin));
        Ok(moved)
    }

    /// Rules 2, 20, checked in the same step as a move of `window` from
    /// `from`: no input call of its holder's runs, no input call on the
    /// receiving display runs (for automatic moves), and the move the mover
    /// picked (`due`) is still what [`Displays::turn_next`] picks, with
    /// `from` still the holder. `None` for a move the user asked for.
    pub fn turn_still_due(
        &self,
        window: WindowId,
        from: DisplayId,
        due: Option<Next>,
        now_ms: u64,
    ) -> Result<(), &'static str> {
        if self.turns.usage_of(from, window).inputs > 0 {
            return Err("its session is sending it input");
        }
        let Some(due) = due else {
            return Ok(());
        };
        let dest = match due {
            Next::To(to, _) | Next::Back(to, _) => Some(to),
            Next::Stay => None,
        };
        if dest.is_some_and(|to| self.turns.usage_of(to, window).inputs > 0) {
            return Err("its target session is sending input");
        }
        let held = self
            .turns
            .slot(window)
            .is_some_and(|s| s.holder == from && !s.moving);
        if held && self.turn_next(window, now_ms) == due {
            Ok(())
        } else {
            Err("it is no longer due to move")
        }
    }

    /// Display `waiter` asks for `window`, which `holder` has: one place in
    /// line per session (rule 8), so a session asking from another of its
    /// displays keeps its place. A call still running on the other display
    /// is replaced ([`Turns::replaced_by`]).
    pub fn turn_join(
        &mut self,
        window: WindowId,
        holder: DisplayId,
        pid: i32,
        app: &str,
        waiter: DisplayId,
        now_ms: u64,
    ) -> u64 {
        self.turn_join_with_intent(window, holder, pid, app, waiter, Intent::default(), now_ms)
    }

    /// Like [`Displays::turn_join`], recording structured asker [`Intent`] (#412).
    #[expect(
        clippy::too_many_arguments,
        reason = "forwards structured Window Turn asker intent through Displays"
    )]
    pub fn turn_join_with_intent(
        &mut self,
        window: WindowId,
        holder: DisplayId,
        pid: i32,
        app: &str,
        waiter: DisplayId,
        intent: Intent,
        now_ms: u64,
    ) -> u64 {
        if let Some(slot) = self.turns.slots.get_mut(&window) {
            slot.waiters.retain(|w| !w.expired(now_ms));
        }
        let ours: Vec<DisplayId> = self
            .turns
            .slot(window)
            .map(|s| {
                s.waiters
                    .iter()
                    .map(|w| w.display)
                    .filter(|&d| d == waiter || self.same_session(d, waiter))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(slot) = self.turns.slots.get_mut(&window) {
            // A running call of another display loses its place here: it
            // hears it was replaced instead of waiting for a window that
            // now goes to `waiter` (#500).
            slot.replaced.extend(
                slot.waiters
                    .iter()
                    .filter(|w| w.in_flight && w.display != waiter && ours.contains(&w.display))
                    .map(|w| (w.call_token, waiter)),
            );
            let mut first = true;
            slot.waiters.retain_mut(|w| {
                if !ours.contains(&w.display) {
                    return true;
                }
                w.display = waiter;
                core::mem::replace(&mut first, false)
            });
        }
        self.turns
            .join_with_intent(window, holder, pid, app, waiter, intent, now_ms)
    }

    /// The non-default turns and returns, for the ledger: the session a
    /// window goes back to by its session key, which outlives a restart.
    pub fn turn_saved(&self) -> Vec<Saved> {
        let key = |id: DisplayId| {
            self.get(id)
                .and_then(|d| d.owner.as_ref())
                .map(|o| o.session_key.clone())
        };
        self.turns
            .slots()
            .filter(|(_, s)| {
                s.turn != Turn::Use
                    || s.purpose.is_some()
                    || s.away.is_some()
                    || s.from_key.is_some()
            })
            .map(|(&window, s)| Saved {
                holder: s.holder,
                window,
                pid: s.pid,
                app: s.app.clone(),
                turn: s.turn,
                from: s
                    .away
                    .as_ref()
                    .and_then(|a| key(a.from))
                    .or_else(|| s.from_key.clone()),
                purpose: s.purpose.clone(),
            })
            .collect()
    }

    /// The turns `kept` has, on displays that stayed through a restart with
    /// their windows. A visit goes back to the very display it came from, or
    /// stays when that one is gone. As in rule 21, the holder counts as
    /// having just used the window.
    pub(crate) fn turn_resume(&mut self, kept: BTreeMap<WindowId, Slot>, now_ms: u64) {
        for (window, slot) in kept {
            if !self.get(slot.holder).is_some_and(Display::is_live) {
                continue;
            }
            self.turns.next_slot_id += 1;
            let usage = self.turns.usage.entry((slot.holder, window)).or_default();
            usage.last_touch_ms = Some(now_ms);
            usage.last_input_ms = Some(now_ms);
            let away = slot
                .away
                .filter(|a| self.get(a.from).is_some_and(Display::is_live))
                .map(|a| Away {
                    since_ms: now_ms,
                    ..a
                });
            let slot = Slot {
                slot_id: self.turns.next_slot_id,
                away,
                ..slot
            };
            self.turns.slots.insert(window, slot);
        }
    }

    /// Rule 21: session `key`'s saved turns back after a restart. Each
    /// comes back on the live display of the session that adopted the
    /// window's app, which gathers the window again. One no display of the
    /// session adopted is dropped: a window on a visit from an app another
    /// session started went back with that app. The session it goes back
    /// to stays a key until that session has a live display. The holder
    /// counts as having just used it, so nothing moves at once.
    pub fn turn_restore(&mut self, key: &str, saved: &[Saved], now_ms: u64) -> usize {
        let mut restored = 0;
        for s in saved {
            let Some(holder) = self
                .of_session(key)
                .into_iter()
                .find(|&id| self.get(id).is_some_and(|d| d.started.contains(&s.pid)))
            else {
                continue;
            };
            let next_slot_id = &mut self.turns.next_slot_id;
            let slot = self.turns.slots.entry(s.window).or_insert_with(|| {
                *next_slot_id += 1;
                Slot::new(*next_slot_id, holder, s.pid, &s.app)
            });
            slot.holder = holder;
            slot.pid = s.pid;
            if slot.app.is_empty() {
                slot.app.clone_from(&s.app);
            }
            slot.turn = s.turn;
            slot.released = false;
            slot.purpose.clone_from(&s.purpose);
            slot.yield_at_ms = None;
            slot.at_step_end = false;
            slot.away = None;
            slot.from_key = s.from.clone().filter(|f| f != key);
            let usage = self.turns.usage.entry((holder, s.window)).or_default();
            usage.last_touch_ms = Some(now_ms);
            usage.last_input_ms = Some(now_ms);
            restored += 1;
        }
        self.turn_resolve(now_ms);
        restored
    }

    /// A return saved across a restart goes back to its session once that
    /// session has a live display again. True when one did.
    pub fn turn_resolve(&mut self, now_ms: u64) -> bool {
        let found: Vec<(WindowId, DisplayId)> = self
            .turns
            .slots()
            .filter_map(|(&w, s)| {
                let d = self.for_session(s.from_key.as_deref()?)?;
                (d.is_live() && !self.same_session(d.id, s.holder)).then_some((w, d.id))
            })
            .collect();
        for &(w, from) in &found {
            if let Some(slot) = self.turns.slots.get_mut(&w) {
                slot.from_key = None;
                slot.away = Some(Away {
                    from,
                    since_ms: now_ms,
                    turn: Turn::Use,
                    purpose: None,
                    short_visit: false,
                    record: None,
                });
            }
        }
        !found.is_empty()
    }

    /// Every window due to move, with the display that has it now.
    pub fn turn_due(&self, now_ms: u64) -> Vec<(WindowId, DisplayId, Next)> {
        self.turns
            .slots()
            .map(|(&w, s)| (w, s.holder, self.turn_next(w, now_ms)))
            .filter(|(_, _, next)| *next != Next::Stay)
            .collect()
    }

    /// Complete a turn move ONLY if `expected_token` (when provided) still
    /// matches the slot's in-flight `move_token`, so an older transfer
    /// continuation can never overwrite a newer turn created after Take Back.
    /// When `from_lifetime` is provided, verifies the previous holder still
    /// has that exact display lifetime before saving it as the visit return
    /// destination or emitting departure events to it.
    #[expect(
        clippy::too_many_arguments,
        reason = "atomic lifetime-checked Window Turn transfer"
    )]
    pub fn turn_moved_if(
        &mut self,
        window: WindowId,
        to: DisplayId,
        why: Why,
        record: Option<Record>,
        now_ms: u64,
        expected_token: Option<u64>,
        from_lifetime: Option<u64>,
    ) -> bool {
        if let Some(tok) = expected_token
            && !self.turns.is_moving_token(window, tok)
        {
            return false;
        }
        let to_peer = self.peer_of(to);
        let Some(slot) = self.turns.slots.get(&window) else {
            return true;
        };
        let prev = slot.holder;
        let prev_live = self
            .get(prev)
            .is_some_and(|d| d.is_live() && from_lifetime.is_none_or(|lt| d.lifetime == lt));
        let prev_peer = prev_live.then(|| self.peer_of(prev)).flatten();
        let app = slot.app.clone();
        let prev_turn = slot.turn;
        let prev_purpose = slot.purpose.clone();
        let slot = self.turns.slots.get_mut(&window).expect("checked");
        let waiter_match = slot.waiters.iter().find(|w| w.display == to);
        let waiter_purpose = waiter_match.and_then(|w| w.purpose.clone());
        let waiter_is_short = (slot.moving_to == Some(to) && slot.moving_short_visit)
            || waiter_match.is_some_and(Waiter::is_short_visit);
        let back = slot.away.take_if(|a| a.from == to);
        if why == Why::User {
            slot.away = None;
        } else if why.visits() && slot.away.is_none() && back.is_none() && prev_live {
            slot.away = Some(Away {
                from: prev,
                since_ms: now_ms,
                turn: prev_turn,
                purpose: prev_purpose,
                short_visit: why == Why::ShortVisit || waiter_is_short,
                record,
            });
        } else if let Some(away) = slot.away.as_mut() {
            // A short waiter promoted while the window is already away on a
            // normal visit must still return to `away.from` when done rather
            // than handing the window straight to a waiting long task (#412).
            away.short_visit = why == Why::ShortVisit || waiter_is_short;
        }
        let went = slot.away.as_ref().is_some_and(|a| a.from == prev);
        slot.holder = to;
        slot.landed_ms = now_ms;
        slot.turn = back.as_ref().map_or(Turn::Use, |b| b.turn);
        slot.released = slot.turn == Turn::Free;
        slot.purpose = back
            .as_ref()
            .and_then(|b| b.purpose.clone())
            .or(waiter_purpose);
        slot.yield_at_ms = None;
        slot.at_step_end = false;
        slot.waiters.retain(|w| w.display != to);
        slot.moving = false;
        slot.moving_to = None;
        slot.moving_origin = None;
        slot.moving_short_visit = false;
        slot.move_token = None;
        // A return saved across a restart whose session is not back: the
        // window counted as done with its holder, which gave it on.
        slot.from_key = None;
        self.turns.bump_move_epoch(prev);
        self.turns.bump_move_epoch(to);
        self.turns
            .usage
            .entry((to, window))
            .or_default()
            .last_touch_ms = Some(now_ms);
        let to_event = match &back {
            Some(b) => Event {
                to,
                w: window,
                app: app.clone(),
                ev: Ev::Back,
                why: None,
                peer: prev_peer,
                s: Some(now_ms.saturating_sub(b.since_ms) / 1000),
            },
            None => Event {
                to,
                w: window,
                app: app.clone(),
                ev: Ev::Got,
                why: Some(why),
                peer: None,
                s: None,
            },
        };
        self.turns.tell(to_event);
        if prev_live {
            self.turns.tell(Event {
                to: prev,
                w: window,
                app,
                ev: if went { Ev::Went } else { Ev::Left },
                why: Some(why),
                peer: to_peer,
                s: went.then_some(0),
            });
        }
        true
    }
}
