use super::{
    Avail, Call, DisplayId, Event, Holder, IDLE_MS, Intent, MAX_NEGOTIATION_SECS, Promise, Slot,
    Turn, Usage, Waiter, WindowId, clean_purpose,
};
use std::collections::{BTreeMap, BTreeSet};

/// Every window's turn, visit and line, and what each session has yet to
/// hear.
#[derive(Clone, Debug, Default)]
pub struct Turns {
    /// [`IDLE_MS`] unless a test shortened it; 0 reads as [`IDLE_MS`].
    pub idle_ms: u64,
    pub(super) slots: BTreeMap<WindowId, Slot>,
    /// By display and window; window 0 for a display-wide call (rule 7).
    pub(super) usage: BTreeMap<(DisplayId, WindowId), Usage>,
    pub(super) events: Vec<Event>,
    next_move_token: u64,
    pub(super) next_slot_id: u64,
    next_call_token: u64,
    /// Per-display monotonic counter bumped whenever a Window Turn involving
    /// that display starts or completes, so async pre-replay probes
    /// (`front_queue::look_kept`) invalidate only when a Window Turn crossed
    /// that display while probing (#412).
    move_epochs: BTreeMap<DisplayId, u64>,
    /// Windows placements between one session's displays move now, with
    /// each placement's token (`Turns::placing_within`), until it lands or
    /// rolls back. Kept apart from the slots so a turn that starts or ends
    /// meanwhile still sees them (#501).
    placing: BTreeMap<WindowId, BTreeSet<u64>>,
}

/// What a window lookup saw of a window's turn when it started
/// ([`Turns::look_start`]). A negative lookup counts only while the turn
/// still matches it ([`Turns::forget_unseen`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    slot_id: u64,
    moves: u64,
}

/// One saved turn: the holder, the window, its state and the session key
/// of the session it goes back to, for the ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub holder: DisplayId,
    pub window: WindowId,
    pub pid: i32,
    /// The app's name, for the entries before the window is seen again.
    pub app: String,
    pub turn: Turn,
    pub from: Option<String>,
    /// Holder's declared purpose saved across restarts (#412).
    pub purpose: Option<String>,
}

impl Turns {
    pub fn idle(&self) -> u64 {
        if self.idle_ms == 0 {
            IDLE_MS
        } else {
            self.idle_ms
        }
    }

    pub fn slot(&self, window: WindowId) -> Option<&Slot> {
        self.slots.get(&window)
    }

    pub fn slots(&self) -> impl Iterator<Item = (&WindowId, &Slot)> {
        self.slots.iter()
    }

    /// Any window away or with a session in line: something may move.
    pub fn active(&self) -> bool {
        self.slots
            .values()
            .any(|s| s.away.is_some() || s.waiters.iter().any(|w| w.in_flight))
    }

    /// A call starts on `window` of display `display`, or on all of its
    /// windows. Input clears a released `free` and brings a `done` window
    /// back to `use` (rule 5).
    pub fn call_start(
        &mut self,
        display: DisplayId,
        window: Option<WindowId>,
        call: Call,
        now_ms: u64,
    ) {
        if call == Call::Input {
            let clear_windows: Vec<WindowId> = self
                .slots
                .iter()
                .filter(|&(&w, slot)| {
                    slot.holder == display
                        && window.is_none_or(|x| x == w)
                        && slot.waiters.is_empty()
                        && self.usage_of(display, w).inputs == 0
                        && (slot.at_step_end || slot.yield_at_ms.is_some_and(|at| now_ms >= at))
                })
                .map(|(&w, _)| w)
                .collect();
            for (w, slot) in &mut self.slots {
                if slot.holder == display && window.is_none_or(|x| x == *w) {
                    slot.released = false;
                    if slot.turn == Turn::Done {
                        slot.turn = Turn::Use;
                    }
                    // Only clear an already-matured promise when no input was
                    // already in flight and nobody is waiting, so an
                    // overlapping second input call never drops `at_step_end`
                    // before the first call completes.
                    if clear_windows.contains(w) {
                        slot.at_step_end = false;
                        slot.yield_at_ms = None;
                    }
                }
            }
        }
        self.usage
            .entry((display, window.unwrap_or(0)))
            .or_default()
            .start(call, now_ms);
    }

    pub fn call_end(
        &mut self,
        display: DisplayId,
        window: Option<WindowId>,
        call: Call,
        now_ms: u64,
    ) {
        self.usage
            .entry((display, window.unwrap_or(0)))
            .or_default()
            .end(call, now_ms);
    }

    /// A call named the window without reading or acting on it, as
    /// `place_window` or `launch_app`: it counts as use (rule 1).
    pub fn touch(&mut self, display: DisplayId, window: WindowId, now_ms: u64) {
        self.usage
            .entry((display, window))
            .or_default()
            .last_touch_ms = Some(now_ms);
    }

    /// The holder's calls on the window: its own and its display's.
    pub fn usage_of(&self, holder: DisplayId, window: WindowId) -> Usage {
        let own = self
            .usage
            .get(&(holder, window))
            .cloned()
            .unwrap_or_default();
        match self.usage.get(&(holder, 0)) {
            Some(all) => own.merged(all),
            None => own,
        }
    }

    /// Display `display` says `turn` for `window`, which it has. From a
    /// session the window is away from, `done` gives up its return
    /// (rule 12). False when the display has no say.
    pub fn set_turn(
        &mut self,
        display: DisplayId,
        window: WindowId,
        pid: i32,
        app: &str,
        turn: Turn,
    ) -> bool {
        self.set_turn_with(display, window, pid, app, turn, Promise::default(), None, 0)
    }

    /// Like [`Turns::set_turn`], recording an optional holder `purpose` and
    /// structured yield [`Promise`] (`in_seconds` / `at_step_end`) (#412).
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors set_turn with structured purpose and yield promise"
    )]
    pub fn set_turn_with(
        &mut self,
        display: DisplayId,
        window: WindowId,
        pid: i32,
        app: &str,
        turn: Turn,
        promise: Promise,
        purpose: Option<&str>,
        now_ms: u64,
    ) -> bool {
        let next_slot_id = &mut self.next_slot_id;
        let slot = self.slots.entry(window).or_insert_with(|| {
            *next_slot_id += 1;
            Slot::new(*next_slot_id, display, pid, app)
        });
        if slot.app.is_empty() {
            slot.app = app.to_string();
        }
        if slot.holder == display {
            if let Some(clean) = purpose.and_then(clean_purpose) {
                slot.purpose = Some(clean);
            }
            match turn {
                Turn::Free if promise.in_seconds.is_some() && !promise.at_step_end => {
                    // `turn: "free"` with `in_seconds: N`: keep using until
                    // the promised deadline (unless already idle), then yield.
                    let secs = promise.in_seconds.unwrap_or(0).min(MAX_NEGOTIATION_SECS);
                    if secs == 0 {
                        slot.turn = Turn::Free;
                        slot.released = true;
                        slot.yield_at_ms = None;
                        slot.at_step_end = false;
                    } else {
                        slot.turn = Turn::Use;
                        slot.released = false;
                        slot.yield_at_ms = Some(now_ms.saturating_add(secs * 1000));
                        slot.at_step_end = false;
                    }
                }
                Turn::Free if promise.at_step_end => {
                    slot.turn = Turn::Free;
                    slot.released = true;
                    slot.at_step_end = true;
                    slot.yield_at_ms = promise
                        .in_seconds
                        .map(|s| now_ms.saturating_add(s.min(MAX_NEGOTIATION_SECS) * 1000));
                }
                Turn::Free => {
                    slot.turn = Turn::Free;
                    slot.released = true;
                    slot.yield_at_ms = None;
                    slot.at_step_end = false;
                }
                Turn::Use | Turn::Done => {
                    slot.turn = turn;
                    slot.released = false;
                    slot.yield_at_ms = None;
                    slot.at_step_end = false;
                }
            }
            true
        } else if slot.away.as_ref().is_some_and(|a| a.from == display) {
            if turn == Turn::Done {
                slot.away = None;
            }
            true
        } else {
            false
        }
    }

    /// Record or update the holder's declared `purpose` without changing its
    /// `turn` state (#412).
    pub fn set_purpose(
        &mut self,
        display: DisplayId,
        window: WindowId,
        pid: i32,
        app: &str,
        purpose: &str,
    ) -> bool {
        let Some(clean) = clean_purpose(purpose) else {
            return false;
        };
        let next_slot_id = &mut self.next_slot_id;
        let slot = self.slots.entry(window).or_insert_with(|| {
            *next_slot_id += 1;
            Slot::new(*next_slot_id, display, pid, app)
        });
        if slot.app.is_empty() {
            slot.app = app.to_string();
        }
        if slot.holder == display {
            slot.purpose = Some(clean);
            true
        } else {
            false
        }
    }

    /// Ensure a turn slot exists for `window` held by `holder` without touching
    /// `waiters` or rotating any in-flight waiter's `call_token` (used when
    /// `turn_transfer` starts a move for a waiter that already called `join`,
    /// or for a return move where `to` is not a waiter).
    pub fn ensure_slot(&mut self, window: WindowId, holder: DisplayId, pid: i32, app: &str) {
        let next_slot_id = &mut self.next_slot_id;
        let slot = self.slots.entry(window).or_insert_with(|| {
            *next_slot_id += 1;
            Slot::new(*next_slot_id, holder, pid, app)
        });
        if !slot.moving {
            slot.holder = holder;
        }
        if slot.app.is_empty() {
            slot.app = app.to_string();
        }
    }

    /// Display `waiter` asks for `window`, which `holder` has: a place in
    /// line, first come first served, one per session (rule 8). Returns a
    /// monotonic call token so only this wait/transfer's cleanup can clear
    /// its `in_flight` flag (`leave_call_token`).
    pub fn join(
        &mut self,
        window: WindowId,
        holder: DisplayId,
        pid: i32,
        app: &str,
        waiter: DisplayId,
        now_ms: u64,
    ) -> u64 {
        self.join_with_intent(window, holder, pid, app, waiter, Intent::default(), now_ms)
    }

    /// Like [`Turns::join`], storing the asking session's structured [`Intent`]
    /// (`purpose`, `expect_secs`) (#412).
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors join with structured asker intent"
    )]
    pub fn join_with_intent(
        &mut self,
        window: WindowId,
        holder: DisplayId,
        pid: i32,
        app: &str,
        waiter: DisplayId,
        intent: Intent,
        now_ms: u64,
    ) -> u64 {
        let next_slot_id = &mut self.next_slot_id;
        let slot = self.slots.entry(window).or_insert_with(|| {
            *next_slot_id += 1;
            Slot::new(*next_slot_id, holder, pid, app)
        });
        if !slot.moving {
            slot.holder = holder;
        }
        if slot.app.is_empty() {
            slot.app = app.to_string();
        }
        // An expired place is not kept: the call joins at the back with a
        // fresh `since_ms`, so it inherits none of its old wait (#481).
        slot.waiters.retain(|w| !w.expired(now_ms));
        self.next_call_token += 1;
        let call_token = self.next_call_token;
        match slot.waiters.iter_mut().find(|w| w.display == waiter) {
            Some(w) => {
                w.in_flight = true;
                w.last_call_ms = now_ms;
                w.call_token = call_token;
                if intent.purpose.is_some() {
                    w.purpose = intent.purpose;
                }
                if intent.expect_secs.is_some() {
                    w.expect_secs = intent.expect_secs;
                }
            }
            None => slot.waiters.push(Waiter {
                display: waiter,
                since_ms: now_ms,
                in_flight: true,
                last_call_ms: now_ms,
                call_token,
                purpose: intent.purpose,
                expect_secs: intent.expect_secs,
            }),
        }
        call_token
    }

    /// The waiter's call returned: its place is kept for [`super::PLACE_MS`].
    pub fn leave_call(&mut self, window: WindowId, waiter: DisplayId, now_ms: u64) {
        if let Some(w) = self
            .slots
            .get_mut(&window)
            .and_then(|s| s.waiters.iter_mut().find(|w| w.display == waiter))
        {
            w.in_flight = false;
            w.last_call_ms = now_ms;
        }
    }

    /// Mark `waiter` inactive ONLY if its active `call_token` still matches
    /// `expected_token`, so stale cleanup after Take Back or a newer call
    /// never clears a newer waiter's `in_flight` flag.
    pub fn leave_call_token(
        &mut self,
        window: WindowId,
        waiter: DisplayId,
        expected_token: u64,
        now_ms: u64,
    ) -> bool {
        if let Some(w) = self.slots.get_mut(&window).and_then(|s| {
            s.waiters
                .iter_mut()
                .find(|w| w.display == waiter && w.call_token == expected_token)
        }) {
            w.in_flight = false;
            w.last_call_ms = now_ms;
            true
        } else {
            false
        }
    }

    /// The display of the same session that took the place of the running
    /// call `token` in `window`'s line (#500). That call no longer waits:
    /// the window goes to the other display.
    pub fn replaced_by(&self, window: WindowId, token: u64) -> Option<DisplayId> {
        self.slot(window)?
            .replaced
            .iter()
            .find(|&&(t, _)| t == token)
            .map(|&(_, by)| by)
    }

    /// The call `token` returned: nothing more to tell it.
    pub fn call_done(&mut self, window: WindowId, token: u64) {
        if let Some(slot) = self.slots.get_mut(&window) {
            slot.replaced.retain(|&(t, _)| t != token);
        }
    }

    /// A move of `window` to `display` runs: the window is arriving there.
    pub fn moving_to(&self, window: WindowId, display: DisplayId) -> bool {
        self.slot(window)
            .is_some_and(|s| s.moving && s.moving_to == Some(display))
    }

    pub fn waiter_token(&self, window: WindowId, waiter: DisplayId) -> Option<u64> {
        self.slots
            .get(&window)?
            .waiters
            .iter()
            .find(|w| w.display == waiter)
            .map(|w| w.call_token)
    }

    /// Whether display `waiter`'s call for `window`, at its timeout, says
    /// the window is arriving (ADR 0030): the mover is moving it to
    /// `waiter`, or it landed there during the call's last check. Either
    /// way the call answers `window_pending` and applies no frame; the
    /// repeat by `window_id` does. The timeout is a hard limit.
    pub fn arriving(&self, window: WindowId, waiter: DisplayId) -> bool {
        self.slot(window).is_some_and(|s| {
            if s.moving {
                s.moving_to == Some(waiter)
            } else {
                s.holder == waiter
            }
        })
    }

    pub fn slot_id(&self, window: WindowId) -> Option<u64> {
        self.slots.get(&window).map(|s| s.slot_id)
    }

    /// Places whose call ended more than [`super::PLACE_MS`] ago leave the line;
    /// a slot with nothing left to say goes.
    pub fn prune(&mut self, now_ms: u64) {
        for slot in self.slots.values_mut() {
            slot.waiters.retain(|w| !w.expired(now_ms));
        }
        let heard: Vec<WindowId> = self.events.iter().map(|e| e.w).collect();
        self.slots
            .retain(|w, slot| !slot.is_plain() || heard.contains(w));
    }

    /// A move of the window starts, or stopped without happening.
    pub fn set_moving(&mut self, window: WindowId, moving: bool) {
        if let Some(slot) = self.slots.get_mut(&window) {
            slot.moving = moving;
            if moving {
                slot.moves += 1;
            } else {
                slot.moving_to = None;
                slot.moving_short_visit = false;
                slot.move_token = None;
            }
        }
    }

    /// Mark `window` as moving and return a unique token so only this transfer's
    /// cleanup can clear its `moving` flag.
    pub fn start_moving(&mut self, window: WindowId) -> Option<u64> {
        self.start_moving_inner(window, None)
    }

    /// Like [`Self::start_moving`], recording the destination display `to` so
    /// incoming transfers block overlapping input replay on `to` (#412).
    pub fn start_moving_to(&mut self, window: WindowId, to: DisplayId) -> Option<u64> {
        self.start_moving_inner(window, Some(to))
    }

    pub(super) fn bump_move_epoch(&mut self, display: DisplayId) {
        let entry = self.move_epochs.entry(display).or_insert(0);
        *entry += 1;
    }

    fn start_moving_inner(&mut self, window: WindowId, to: Option<DisplayId>) -> Option<u64> {
        let holder = self.slots.get(&window)?.holder;
        self.next_move_token += 1;
        let token = self.next_move_token;
        {
            let slot = self.slots.get_mut(&window)?;
            slot.moving = true;
            slot.moves += 1;
            slot.moving_to = to;
            slot.moving_short_visit = to.is_some_and(|dest| {
                slot.waiters
                    .iter()
                    .any(|w| w.display == dest && w.is_short_visit())
            });
            slot.move_token = Some(token);
        }
        self.bump_move_epoch(holder);
        if let Some(dest) = to {
            self.bump_move_epoch(dest);
        }
        Some(token)
    }

    /// Monotonic Window Turn movement epoch for `display` (bumped on every
    /// transfer start and completion involving `display`).
    pub fn move_epoch(&self, display: DisplayId) -> u64 {
        self.move_epochs.get(&display).copied().unwrap_or(0)
    }

    /// Whether any Window Turn is currently moving a window off OR onto `display`.
    pub fn moving_involving(&self, display: DisplayId) -> bool {
        self.slots
            .values()
            .any(|s| s.moving && (s.holder == display || s.moving_to == Some(display)))
    }

    /// Whether `window`'s current turn slot is still the exact in-flight move
    /// identified by `token`.
    pub fn is_moving_token(&self, window: WindowId, token: u64) -> bool {
        self.slots
            .get(&window)
            .is_some_and(|slot| slot.moving && slot.move_token == Some(token))
    }

    /// Clear `moving` on `window` ONLY if its slot still holds `token` (never
    /// clearing a newer turn created after Take Back).
    pub fn stop_moving(&mut self, window: WindowId, token: u64) {
        if let Some(slot) = self.slots.get_mut(&window)
            && slot.move_token == Some(token)
        {
            slot.moving = false;
            slot.moving_to = None;
            slot.moving_short_visit = false;
            slot.move_token = None;
        }
    }

    /// Display `id` ended (rules 13, 19): it leaves every line, a window
    /// away from it stays with its taker, and its calls count no more.
    pub fn display_ended(&mut self, id: DisplayId) {
        for slot in self.slots.values_mut() {
            slot.waiters.retain(|w| w.display != id);
            if slot.away.as_ref().is_some_and(|a| a.from == id) {
                slot.away = None;
            }
        }
        self.usage.retain(|(d, _), _| *d != id);
        self.events.retain(|e| e.to != id);
    }

    /// The window is gone from Agent Screen's hands: closed, or taken back
    /// by the user.
    pub fn forget(&mut self, window: WindowId) {
        self.slots.remove(&window);
        // News of it no session read yet would tell of a turn that ended.
        self.events.retain(|e| e.w != window);
    }

    /// Display `holder` lets `window` go: its turn there goes with it. A
    /// display the window is not with has no say.
    pub fn forget_held(&mut self, holder: DisplayId, window: WindowId) {
        if self.slot(window).is_some_and(|s| s.holder == holder) {
            self.forget(window);
        }
    }

    /// Display `id` is gone for good (rule 22): no slot outlives it. The
    /// windows it held have no turn left, and the display-ended rule runs
    /// for it, so a new display that reuses its id inherits nothing.
    pub fn display_removed(&mut self, id: DisplayId) {
        self.display_ended(id);
        // Leave an in-flight transfer's slot intact until `turn_moved_if` or
        // transfer rollback settles it (both validate `from_lifetime` so a
        // replacement display reusing `id` can never inherit ownership or a
        // return destination).
        let held: Vec<WindowId> = self
            .slots
            .iter()
            .filter(|(_, s)| s.holder == id && !s.moving)
            .map(|(&w, _)| w)
            .collect();
        for w in held {
            self.forget(w);
        }
    }

    /// Display `from` moved the window to `to`, another of its session's
    /// displays: `to` has it now. The window may be off screen meanwhile,
    /// so this counts as a move for window lookups (#501).
    pub fn moved_within(&mut self, window: WindowId, from: DisplayId, to: DisplayId) {
        if let Some(slot) = self.slots.get_mut(&window) {
            // Whoever holds the turn, the window moved.
            slot.moves += 1;
            if slot.holder == from {
                slot.holder = to;
            }
        }
    }

    /// Like [`Self::moved_within`], for a placement that starts now: until
    /// [`Self::placed`] with the token returned, no window lookup for the
    /// window starts (#501), whether or not it has a turn yet.
    pub fn placing_within(&mut self, window: WindowId, from: DisplayId, to: DisplayId) -> u64 {
        self.moved_within(window, from, to);
        self.next_move_token += 1;
        let token = self.next_move_token;
        self.placing.entry(window).or_default().insert(token);
        token
    }

    /// The placement `token` landed or rolled back. Other placements of
    /// the window that still run keep their marks.
    pub fn placed(&mut self, window: WindowId, token: u64) {
        if let Some(tokens) = self.placing.get_mut(&window) {
            tokens.remove(&token);
            if tokens.is_empty() {
                self.placing.remove(&window);
            }
        }
    }

    /// A window lookup for `window` starts: what it must still find when it
    /// ends for a miss to count. `None` while the window moves or is being
    /// placed, as it may be off screen (#501, #502), or when it has no turn.
    pub fn look_start(&self, window: WindowId) -> Option<Look> {
        if self.placing.contains_key(&window) {
            return None;
        }
        self.slots.get(&window).filter(|s| !s.moving).map(|s| Look {
            slot_id: s.slot_id,
            moves: s.moves,
        })
    }

    /// The lookup `look` didn't find `window`: it closed. Forget its turn
    /// only if the same turn is still there and nothing moved the window
    /// since the lookup started, nor moves it now. Returns whether it did.
    pub fn forget_unseen(&mut self, window: WindowId, look: Look) -> bool {
        if self.look_start(window) != Some(look) {
            return false;
        }
        self.forget(window);
        true
    }

    pub(super) fn tell(&mut self, event: Event) {
        self.events
            .retain(|e| !(e.to == event.to && e.w == event.w));
        self.events.push(event);
    }
}

/// Rules 2 to 6, 19: what the holder's turn and calls leave to a taker.
/// `released`: a call carried `turn: "free"` after the last input.
pub fn avail(
    turn: Turn,
    u: &Usage,
    released: bool,
    holder: Holder,
    idle_ms: u64,
    now_ms: u64,
) -> Avail {
    avail_with_promise(turn, u, released, None, false, holder, idle_ms, now_ms)
}

/// Like [`avail`], honoring a holder's structured yield promise (`yield_at_ms`
/// or `at_step_end`) (#412).
#[expect(
    clippy::too_many_arguments,
    reason = "pure turn-availability rule takes all slot and promise inputs explicitly"
)]
pub fn avail_with_promise(
    turn: Turn,
    u: &Usage,
    released: bool,
    yield_at_ms: Option<u64>,
    at_step_end: bool,
    holder: Holder,
    idle_ms: u64,
    now_ms: u64,
) -> Avail {
    let within = |at: Option<u64>| at.is_some_and(|t| now_ms.saturating_sub(t) < idle_ms);
    // No call that sends input is ever cut short, in any state.
    if u.inputs > 0 || holder.grace {
        return Avail::Busy;
    }
    if holder.takeover {
        return Avail::User;
    }
    if at_step_end || yield_at_ms.is_some_and(|at| now_ms >= at) {
        return match turn {
            Turn::Done => Avail::Keep,
            Turn::Use | Turn::Free => Avail::Visit,
        };
    }
    match turn {
        Turn::Done => Avail::Keep,
        Turn::Free => {
            if within(u.last_input_ms) && !released {
                Avail::Busy
            } else {
                Avail::Visit
            }
        }
        Turn::Use => {
            if u.reads > 0 || within(u.wait_since_ms) || within(u.last_touch_ms) {
                Avail::Busy
            } else {
                Avail::Visit
            }
        }
    }
}
