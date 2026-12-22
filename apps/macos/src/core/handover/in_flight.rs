//! The windows on their way off a display, and what each still owes `Core`
//! when its future is dropped before the move ended. That happens when a task
//! is cancelled and when another future it runs beside panics.

use super::transaction::log_transition;
use super::{Core, ReturnCtx};
use crate::core::DisplayHandle;
use crate::model::{DisplayId, Displays, GivenBack, WindowId, WindowTarget};
use agent_screen_model::end_transaction::{EndTransactions, HandoverReturnState};
use agent_screen_model::returns::ReturnTicket;
use gpui::{AsyncApp, Context, WeakEntity};
use rustc_hash::{FxHashMap, FxHashSet};
use scopeguard::ScopeGuard;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

/// Why a window stays recorded after its move was cut off, for the agent.
pub(crate) const INTERRUPTED: &str =
    "the return was interrupted before Agent Screen confirmed that the window left";

type Key = (DisplayId, u64, WindowId);

/// The moves of windows off a display that are under way.
pub(crate) type Moves = FxHashMap<Key, Moved>;

/// What is known of a window while something moves it off a display.
#[derive(Default)]
pub(crate) struct Moved {
    /// How many moves of it off this display are under way.
    count: u32,
    /// `Shell` confirmed that it left.
    left: bool,
    /// Its returns that were cut off while another move of it was under way:
    /// that move decides how they ended.
    cut_off: Vec<InFlight>,
}

/// State a future holds: dropped before `settled`, as when the future is
/// cancelled or panics, it runs what settles the state.
pub(crate) struct Owed<T>(ScopeGuard<T, Box<dyn FnOnce(T)>>);

impl<T> Owed<T> {
    pub(super) fn new(state: T, settle: impl FnOnce(T) + 'static) -> Self {
        Self(scopeguard::guard(state, Box::new(settle)))
    }

    /// The future settles the state itself: nothing is owed any more.
    pub(crate) fn settled(self) -> T {
        ScopeGuard::into_inner(self.0)
    }

    /// Owe the state until `work` is done.
    pub(crate) async fn through<R>(self, work: impl Future<Output = R>) -> R {
        let done = work.await;
        self.settled();
        done
    }
}

impl<T> Deref for Owed<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Owed<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

/// Hold `state` for a future: `settle` runs with it if the future is dropped
/// before `Owed::settled`. A drop can come while `Core` is borrowed, so
/// `settle` runs in a task of its own.
pub(crate) fn owed<T: 'static>(
    state: T,
    core: WeakEntity<Core>,
    cx: &AsyncApp,
    settle: impl FnOnce(&mut Core, T, &mut Context<Core>) + 'static,
) -> Owed<T> {
    let app = cx.clone();
    Owed::new(state, move |state| {
        app.spawn(async move |cx| {
            core.update(cx, |core, cx| settle(core, state, cx)).ok();
        })
        .detach();
    })
}

/// One Handover the end of display `id` moves.
pub(crate) struct InFlight {
    pub(crate) id: DisplayId,
    pub(crate) lifetime: u64,
    pub(crate) target: WindowTarget,
    /// What puts its record back, and the display it goes to: `id`, or the
    /// Transit Display once the window left that.
    pub(crate) given: Option<(DisplayId, GivenBack)>,
}

impl InFlight {
    fn key(&self) -> Key {
        (self.id, self.lifetime, self.target.window_id)
    }
}

/// All the windows one end of display `id` returns.
pub(super) struct Run {
    pub(super) id: DisplayId,
    pub(super) lifetime: u64,
    /// Windows the user takes back, counted here until their panels are
    /// claimed.
    pub(super) taken_back: Vec<WindowTarget>,
    pub(super) targets: Vec<WindowTarget>,
    pub(super) ctx: Option<Rc<ReturnCtx>>,
}

/// A window `Shell` moves home from display `id`.
pub(crate) struct Moving {
    pub(crate) id: DisplayId,
    pub(crate) window: WindowId,
    /// The display's lifetime, while the move counts as under way.
    pub(crate) lifetime: Option<u64>,
    /// What puts the record back if the window doesn't leave.
    pub(crate) given: Option<GivenBack>,
    /// Until the app's catch is there.
    pub(crate) ticket: Option<ReturnTicket>,
}

/// What `Core` keeps of the windows that move, together.
pub(crate) struct Ledger<'a, H> {
    pub(crate) displays: &'a mut Displays<H>,
    pub(crate) end_transactions: &'a mut EndTransactions,
    pub(crate) moves: &'a mut Moves,
    pub(crate) waits: &'a mut FxHashSet<Key>,
}

impl<H> Ledger<'_, H> {
    fn begin(&mut self, key: Key) {
        self.moves.entry(key).or_default().count += 1;
    }

    /// One move of `key` ended. When it was the last under way, the ends
    /// whose cut-off returns it decided.
    fn end(&mut self, key: Key) -> Option<Vec<(DisplayId, u64)>> {
        let moved = self.moves.get_mut(&key)?;
        moved.count = moved.count.saturating_sub(1);
        if moved.count > 0 {
            return None;
        }
        let Moved { left, cut_off, .. } = self.moves.remove(&key)?;
        let ends = cut_off.iter().map(|c| (c.id, c.lifetime)).collect();
        for in_flight in cut_off {
            self.decide(in_flight, left);
        }
        Some(ends)
    }

    /// `Shell` found out whether the window it moves left. One that left may
    /// have an end's return under way as well, which reads it here.
    fn report(&mut self, moving: &mut Moving, left: bool) {
        let given = moving.given.take();
        if left {
            for (key, moved) in self.moves.iter_mut() {
                moved.left |= key.2 == moving.window;
            }
        } else if let Some(given) = given {
            self.displays.give_back_failed_on(moving.id, given);
        }
    }

    /// A return was cut off.
    fn cancel(&mut self, in_flight: InFlight) {
        let key = in_flight.key();
        let left = self.moves.get(&key).is_some_and(|m| m.left);
        self.end(key);
        self.decide(in_flight, left);
    }

    /// Settle a return that was cut off, so the end no longer waits for it.
    /// A window that `left` is returned. Otherwise another move of it that is
    /// still under way decides. With none, its record is back where it was,
    /// so it can go home again, and the return failed.
    fn decide(&mut self, in_flight: InFlight, left: bool) {
        let key = in_flight.key();
        let (id, lifetime, window) = key;
        self.waits.remove(&key);
        if !left && let Some(other) = self.other_move(window) {
            other.cut_off.push(in_flight);
            return;
        }
        if !left && let Some((from, given)) = in_flight.given {
            self.put_back(from, window, given);
        }
        if !waits_for(self.end_transactions, key) {
            return;
        }
        let (op, settled) = if left {
            let returned = self.end_transactions.confirm_returned(id, lifetime, window);
            ("confirm_returned", returned)
        } else {
            let failed = self
                .end_transactions
                .fail(id, lifetime, window, INTERRUPTED);
            ("fail", failed)
        };
        log_transition(id, lifetime, op, settled);
    }

    /// A move of `window` that is under way, off whichever display.
    fn other_move(&mut self, window: WindowId) -> Option<&mut Moved> {
        self.moves
            .iter_mut()
            .find_map(|(key, moved)| (key.2 == window).then_some(moved))
    }

    fn put_back(&mut self, from: DisplayId, window: WindowId, given: GivenBack) {
        // Recorded on the Transit Display already, but not waiting there.
        if let Some(to) = self.displays.transit.display.filter(|&to| to != from)
            && !self.displays.transit.holds(window)
            && self.displays.recorded_display_of(window) == Some(to)
        {
            self.displays.forget_on(to, window);
        }
        self.displays.give_back_failed_on(from, given);
    }
}

/// Whether the end still waits for the window of `key`. One a Window Turn
/// takes is the turn's to settle.
fn waits_for(end_transactions: &EndTransactions, (id, lifetime, window): Key) -> bool {
    end_transactions
        .get(id, lifetime)
        .and_then(|tx| tx.handovers.get(&window))
        .is_some_and(|h| {
            h.state
                == HandoverReturnState::Returning {
                    deferred_for_turn: false,
                }
        })
}

/// Those of `targets` the end still waits for with no move to settle them.
pub(crate) fn unsettled_in(
    end_transactions: &EndTransactions,
    moves: &Moves,
    (id, lifetime): (DisplayId, u64),
    targets: &[WindowTarget],
) -> Vec<WindowTarget> {
    let decided_later = |key: Key| {
        moves.contains_key(&key)
            || moves
                .values()
                .any(|m| m.cut_off.iter().any(|c| c.key() == key))
    };
    targets
        .iter()
        .copied()
        .filter(|t| {
            let key = (id, lifetime, t.window_id);
            waits_for(end_transactions, key) && !decided_later(key)
        })
        .collect()
}

impl Core {
    fn ledger(&mut self) -> Ledger<'_, DisplayHandle> {
        Ledger {
            displays: &mut self.displays,
            end_transactions: &mut self.end_transactions,
            moves: &mut self.returning_handovers,
            waits: &mut self.concurrent_end_return_waits,
        }
    }

    pub(crate) fn begin_returning_handover(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) {
        self.ledger().begin((display, lifetime, window));
        self.note_launch_window_taken_back(display, lifetime, window);
    }

    pub(crate) fn end_returning_handover(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) {
        let Some(ends) = self.ledger().end((display, lifetime, window)) else {
            return;
        };
        for (id, lt) in ends {
            self.wake_if_end_transaction_settled(id, lt);
        }
        self.resolve_concurrent_end_return(display, lifetime, window);
    }

    pub(crate) fn is_returning_handover(
        &self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) -> bool {
        self.returning_handovers
            .contains_key(&(display, lifetime, window))
    }

    pub(crate) fn in_flight_returning_handovers(
        &self,
        display: DisplayId,
        lifetime: u64,
    ) -> Vec<WindowId> {
        let mut windows: Vec<WindowId> = self
            .returning_handovers
            .keys()
            .filter_map(|&(d, lt, w)| (d == display && lt == lifetime).then_some(w))
            .collect();
        windows.sort_unstable();
        windows
    }

    /// Give `target` back for its move home. Only one still a Handover: the
    /// user may have taken it back while an earlier window moved, and a
    /// second give-back would race their move.
    pub(super) fn begin_return(
        &mut self,
        ctx: &ReturnCtx,
        target: WindowTarget,
    ) -> Option<(InFlight, GivenBack)> {
        let (id, lifetime, window) = (ctx.id, ctx.lifetime, target.window_id);
        let here = self.displays.get(id).filter(|d| d.lifetime == lifetime);
        let is_handover = here.is_some_and(|d| d.handovers().contains(&target));
        if here.is_some() && self.displays.turn_leaving(id).contains(&window) {
            self.defer_end_handover(id, window);
            return None;
        }
        let given = is_handover
            .then(|| self.displays.give_back(id, target))
            .flatten();
        let Some(given) = given else {
            self.reconcile_ineligible_end_handover(id, lifetime, window);
            return None;
        };
        self.attempted_end_handovers.insert((id, lifetime, window));
        self.begin_returning_handover(id, lifetime, window);
        self.begin_end_transaction_handover(id, lifetime, target);
        let in_flight = InFlight {
            id,
            lifetime,
            target,
            given: Some((id, given.clone())),
        };
        Some((in_flight, given))
    }

    pub(super) fn return_cancelled(&mut self, in_flight: InFlight, cx: &mut Context<Self>) {
        let (id, lifetime) = (in_flight.id, in_flight.lifetime);
        let window = in_flight.target.window_id;
        tracing::warn!("display {id}: the return of window {window} was cut off");
        self.ledger().cancel(in_flight);
        self.wake_if_end_transaction_settled(id, lifetime);
        cx.notify();
        self.sweep_ended(cx);
    }

    /// The return of an ended display's windows was cut off: those it didn't
    /// get to stay, as when no window can move any more.
    pub(super) fn interrupted(&mut self, run: Run, cx: &mut Context<Self>) {
        let (id, lifetime) = (run.id, run.lifetime);
        for host in run.taken_back {
            self.end_returning_handover(id, lifetime, host.window_id);
        }
        let rest = unsettled_in(
            &self.end_transactions,
            &self.returning_handovers,
            (id, lifetime),
            &run.targets,
        );
        match run.ctx {
            Some(ctx) => self.fail_rest(&ctx, &rest, INTERRUPTED),
            None => self.fail_end_handovers(id, lifetime, &rest, INTERRUPTED),
        }
        cx.notify();
        self.sweep_ended(cx);
    }

    /// The window `Shell` moved left its display or, with its record back,
    /// is still there. Nothing the second time.
    pub(crate) fn settle_move(&mut self, moving: &mut Moving, left: bool) {
        self.ledger().report(moving, left);
        if let Some(lifetime) = moving.lifetime.take() {
            self.end_returning_handover(moving.id, lifetime, moving.window);
        }
    }

    pub(crate) fn move_cancelled(&mut self, mut moving: Moving, cx: &mut Context<Self>) {
        self.settle_move(&mut moving, false);
        if let Some(ticket) = moving.ticket {
            self.pending_returns.complete(ticket);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests;
