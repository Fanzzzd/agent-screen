//! The windows on their way off a display, and what each still owes `Core`
//! when its future is dropped before the move ended. That happens when a task
//! is cancelled and when another future it runs beside panics.

use super::transaction::log_transition;
use super::{Core, ReturnCtx};
use crate::model::{DisplayId, Displays, GivenBack, WindowId, WindowTarget};
use agent_screen_model::end_transaction::{EndTransactions, HandoverReturnState};
use agent_screen_model::returns::ReturnTicket;
use gpui::{AsyncApp, Context, WeakEntity};
use rustc_hash::{FxHashMap, FxHashSet};
use scopeguard::ScopeGuard;
use std::rc::Rc;

/// Why a window stays recorded after its move was cut off, for the agent.
pub(crate) const INTERRUPTED: &str =
    "the return was interrupted before Agent Screen confirmed that the window left";

type Key = (DisplayId, u64, WindowId);

/// How many moves of a window off a display are under way.
pub(crate) type Moves = FxHashMap<Key, u32>;

pub(crate) type Owed<T> = ScopeGuard<T, Box<dyn FnOnce(T)>>;

/// Hold `state` for a future: `settle` runs with it if the future is dropped
/// before `ScopeGuard::into_inner`. A drop can come while `Core` is borrowed,
/// so `settle` runs in a task of its own.
pub(crate) fn owed<T: 'static>(
    state: T,
    core: WeakEntity<Core>,
    cx: &AsyncApp,
    settle: impl FnOnce(&mut Core, T, &mut Context<Core>) + 'static,
) -> Owed<T> {
    let app = cx.clone();
    scopeguard::guard(
        state,
        Box::new(move |state| {
            app.spawn(async move |cx| {
                core.update(cx, |core, cx| settle(core, state, cx)).ok();
            })
            .detach();
        }),
    )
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

/// One move of `key` ended. True when it was the last under way.
fn end_move(moves: &mut Moves, key: Key) -> bool {
    let Some(count) = moves.get_mut(&key) else {
        return false;
    };
    *count = count.saturating_sub(1);
    let last = *count == 0;
    if last {
        moves.remove(&key);
    }
    last
}

/// Settle a return that was cut off. The window's record is back where it
/// was, so it can go home again, and the end no longer waits for it: it
/// failed, unless another move of the window is still under way and decides.
pub(crate) fn cancel_in<H>(
    displays: &mut Displays<H>,
    end_transactions: &mut EndTransactions,
    moves: &mut Moves,
    waits: &mut FxHashSet<Key>,
    in_flight: InFlight,
) {
    let InFlight {
        id,
        lifetime,
        target,
        given,
    } = in_flight;
    let window = target.window_id;
    let key = (id, lifetime, window);
    if let Some((from, given)) = given {
        // Recorded on the Transit Display already, but not waiting there.
        if let Some(to) = displays.transit.display.filter(|&to| to != from)
            && !displays.transit.holds(window)
            && displays.recorded_display_of(window) == Some(to)
        {
            displays.forget_on(to, window);
        }
        displays.give_back_failed_on(from, given);
    }
    end_move(moves, key);
    if moves.contains_key(&key) {
        waits.insert(key);
        return;
    }
    waits.remove(&key);
    let unsettled = unsettled_in(end_transactions, moves, (id, lifetime), &[target]);
    if !unsettled.is_empty() {
        log_transition(
            id,
            lifetime,
            "fail",
            end_transactions.fail(id, lifetime, window, INTERRUPTED),
        );
    }
}

/// Those of `targets` the end still waits for with no move to settle them.
/// One a Window Turn takes is the turn's to settle.
pub(crate) fn unsettled_in(
    end_transactions: &EndTransactions,
    moves: &Moves,
    (id, lifetime): (DisplayId, u64),
    targets: &[WindowTarget],
) -> Vec<WindowTarget> {
    let Some(tx) = end_transactions.get(id, lifetime) else {
        return Vec::new();
    };
    targets
        .iter()
        .copied()
        .filter(|t| !moves.contains_key(&(id, lifetime, t.window_id)))
        .filter(|t| {
            tx.handovers.get(&t.window_id).is_some_and(|h| {
                h.state
                    == HandoverReturnState::Returning {
                        deferred_for_turn: false,
                    }
            })
        })
        .collect()
}

impl Core {
    pub(crate) fn begin_returning_handover(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) {
        *self
            .returning_handovers
            .entry((display, lifetime, window))
            .or_insert(0) += 1;
        self.note_launch_window_taken_back(display, lifetime, window);
    }

    pub(crate) fn end_returning_handover(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) {
        if end_move(&mut self.returning_handovers, (display, lifetime, window)) {
            self.resolve_concurrent_end_return(display, lifetime, window);
        }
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
        cancel_in(
            &mut self.displays,
            &mut self.end_transactions,
            &mut self.returning_handovers,
            &mut self.concurrent_end_return_waits,
            in_flight,
        );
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
        let given = moving.given.take();
        if let Some(given) = given.filter(|_| !left) {
            self.displays.give_back_failed_on(moving.id, given);
        }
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
