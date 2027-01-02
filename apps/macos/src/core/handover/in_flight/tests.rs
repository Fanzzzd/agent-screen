use super::*;
use crate::core::handover::by_app;
use crate::core::handover::transaction::{
    EndWaiters, build_end_transaction, register_end_transaction_waiter_in, wake_if_settled_in,
};
use crate::model::{EndReason, Home, Origin, Rect};
use agent_screen_model::end_transaction::EndDisplayState;
use futures::channel::oneshot;
use futures::executor::LocalPool;
use futures::task::LocalSpawnExt as _;
use std::cell::RefCell;

const fn window(pid: i32, window_id: u32) -> WindowTarget {
    WindowTarget { pid, window_id }
}

const DOCUMENT: WindowTarget = window(50, 100);
const DRAFT: WindowTarget = window(50, 102);
const NOTES: WindowTarget = window(60, 200);
const ALL: [WindowTarget; 3] = [DOCUMENT, NOTES, DRAFT];
const ENDED: DisplayId = 7;
const TRANSIT: DisplayId = 9;

fn home() -> Home {
    Home {
        display: None,
        frame: Rect::new(100.0, 200.0, 1000.0, 600.0),
        workspace: None,
        minimized: false,
        space: None,
    }
}

/// What `Core` holds of an end that returns `ALL`.
struct End {
    displays: Displays<()>,
    transactions: EndTransactions,
    moves: Moves,
    waits: FxHashSet<Key>,
    lt: u64,
}

impl End {
    fn new() -> Self {
        let mut displays = Displays::<()>::default();
        for id in [ENDED, TRANSIT] {
            displays.add(id, "Agent".into(), (1280.0, 800.0), None, ());
        }
        for target in ALL {
            displays.claim_on(ENDED, target, Origin::HandedOver, Some(home()));
        }
        assert!(displays.end(ENDED, EndReason::Finished));
        let lt = displays.get(ENDED).unwrap().lifetime;
        let (tx, _) = build_end_transaction(&displays, ENDED, &[], &[], None).unwrap();
        let mut transactions = EndTransactions::new();
        assert!(transactions.begin(tx));
        Self {
            displays,
            transactions,
            moves: Moves::default(),
            waits: FxHashSet::default(),
            lt,
        }
    }

    fn key(&self, target: WindowTarget) -> Key {
        (ENDED, self.lt, target.window_id)
    }

    /// Give `target` back and count its move, as each return begins.
    fn begin(&mut self, target: WindowTarget) -> InFlight {
        let given = self.displays.give_back(ENDED, target).unwrap();
        let key = self.key(target);
        self.ledger().begin(key);
        InFlight {
            id: ENDED,
            lifetime: self.lt,
            target,
            given: Some((ENDED, given)),
        }
    }

    /// `Shell` starts to move the window of `given` off `id`.
    fn shell(&mut self, id: DisplayId, given: GivenBack) -> Moving {
        let (window, lifetime) = (given.target.window_id, self.lifetime(id));
        self.ledger().begin((id, lifetime, window));
        Moving {
            id,
            window,
            lifetime: Some(lifetime),
            given: Some(given),
            ticket: None,
        }
    }

    /// `Shell`'s move ended, as `Core::settle_move` settles it.
    fn shell_done(&mut self, mut moving: Moving, left: bool) {
        self.ledger().report(&mut moving, left);
        let key = (moving.id, moving.lifetime.unwrap(), moving.window);
        self.ledger().end(key);
    }

    fn lifetime(&self, id: DisplayId) -> u64 {
        self.displays.get(id).unwrap().lifetime
    }

    fn returned(&mut self, target: WindowTarget) {
        let key = self.key(target);
        assert!(self.ledger().end(key).is_some());
        self.transactions
            .update(ENDED, self.lt, |tx| tx.confirm_returned(target.window_id))
            .unwrap();
    }

    fn ledger(&mut self) -> Ledger<'_, ()> {
        Ledger {
            displays: &mut self.displays,
            end_transactions: &mut self.transactions,
            moves: &mut self.moves,
            waits: &mut self.waits,
        }
    }

    fn cancel(&mut self, in_flight: InFlight) {
        self.ledger().cancel(in_flight);
    }

    fn nothing_under_way(&self) -> bool {
        self.moves.is_empty() && self.waits.is_empty()
    }

    fn unsettled(&self) -> Vec<WindowTarget> {
        unsettled_in(&self.transactions, &self.moves, (ENDED, self.lt), &ALL)
    }

    fn state(&self, target: WindowTarget) -> HandoverReturnState {
        let tx = self.transactions.get(ENDED, self.lt).unwrap();
        tx.handovers[&target.window_id].state.clone()
    }

    fn home_on(&self, id: DisplayId, target: WindowTarget) -> Option<Home> {
        let records = &self.displays.get(id).unwrap().records;
        records.get(&target.window_id)?.home.clone()
    }
}

fn interrupted() -> HandoverReturnState {
    HandoverReturnState::Failed {
        reason: INTERRUPTED.into(),
    }
}

#[test]
fn dropping_a_return_leaves_nothing_under_way() {
    let end = Rc::new(RefCell::new(End::new()));
    let cut_off = Rc::new(RefCell::new(Vec::new()));
    let mut pool = LocalPool::new();
    let (_stalled, document) = oneshot::channel::<()>();
    let task = {
        let (end, cut_off) = (end.clone(), cut_off.clone());
        let document = RefCell::new(Some(document));
        async move {
            by_app::run(
                &ALL,
                &[],
                async |target| {
                    let begun = end.borrow_mut().begin(target);
                    let cut_off = cut_off.clone();
                    let moving = Owed::new(begun, move |m| cut_off.borrow_mut().push(m));
                    if target == DOCUMENT {
                        let document = document.take().unwrap();
                        document.await.ok();
                    }
                    moving.settled();
                    end.borrow_mut().returned(target);
                    true
                },
                || (),
                async |_| Vec::new(),
            )
            .await;
        }
    };
    pool.spawner().spawn_local(task).unwrap();
    pool.run_until_stalled();
    // Notes is home, Preview's document moves and its draft waits for that.
    assert_eq!(end.borrow().state(NOTES), HandoverReturnState::Returned);
    assert_eq!(end.borrow().moves.len(), 1);
    assert!(cut_off.borrow().is_empty());

    drop(pool);
    let mut end = Rc::into_inner(end).unwrap().into_inner();
    let lt = end.lt;
    let mut waiters = EndWaiters::default();
    let mut told =
        register_end_transaction_waiter_in(&end.transactions, &mut waiters, ENDED, lt).unwrap();
    let cut_off = cut_off.take();
    assert_eq!(cut_off.len(), 1);
    for in_flight in cut_off {
        end.cancel(in_flight);
    }
    assert_eq!(end.unsettled(), [DRAFT]);
    end.transactions
        .update(ENDED, lt, |tx| tx.fail(DRAFT.window_id, INTERRUPTED))
        .unwrap();

    assert!(end.moves.is_empty() && end.waits.is_empty() && end.unsettled().is_empty());
    for stays in [DOCUMENT, DRAFT] {
        assert_eq!(end.state(stays), interrupted());
        assert_eq!(end.home_on(ENDED, stays), Some(home()));
    }
    assert_eq!(end.home_on(ENDED, NOTES), None);
    let tx = end.transactions.get(ENDED, lt).unwrap();
    assert_eq!(tx.state(), EndDisplayState::Failed);
    // `end_display` hears of it.
    assert_eq!(
        wake_if_settled_in(&end.transactions, &mut waiters, ENDED, lt),
        1
    );
    assert_eq!(told.try_recv(), Ok(Some(())));
}

/// A move of the document that settles through the guard `Core` uses, in a
/// task of its own on `pool`, as `owed` does.
fn guarded(end: &Rc<RefCell<End>>, pool: &LocalPool) -> Owed<InFlight> {
    let begun = end.borrow_mut().begin(DOCUMENT);
    let (end, spawner) = (end.clone(), pool.spawner());
    Owed::new(begun, move |in_flight| {
        let settle = async move { end.borrow_mut().cancel(in_flight) };
        spawner.spawn_local(settle).unwrap();
    })
}

#[test]
fn a_return_that_panics_is_settled_while_the_app_is_borrowed() {
    let mut pool = LocalPool::new();
    let end = Rc::new(RefCell::new(End::new()));
    let moving = guarded(&end, &pool);
    let panics = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut end = end.borrow_mut();
        let _moving = moving;
        end.waits.clear();
        std::panic::resume_unwind(Box::new(()));
    }));
    assert!(panics.is_err());
    assert!(end.borrow().state(DOCUMENT).is_returning());
    pool.run_until_stalled();
    let end = end.borrow();
    assert!(end.nothing_under_way());
    assert_eq!(end.state(DOCUMENT), interrupted());
    assert_eq!(end.home_on(ENDED, DOCUMENT), Some(home()));
}

#[test]
fn a_return_that_ended_owes_nothing() {
    let mut pool = LocalPool::new();
    let end = Rc::new(RefCell::new(End::new()));
    let moving = guarded(&end, &pool);
    moving.settled();
    end.borrow_mut().returned(DOCUMENT);
    pool.run_until_stalled();
    let end = end.borrow();
    assert_eq!(end.state(DOCUMENT), HandoverReturnState::Returned);
    assert_eq!(end.home_on(ENDED, DOCUMENT), None);
}

/// The document's return and the move `Shell` makes for it, off the ended
/// display or, once the document reached that, off the Transit Display.
fn with_shell(from: DisplayId) -> (End, InFlight, Moving) {
    let mut end = End::new();
    let mut in_flight = end.begin(DOCUMENT);
    if from == TRANSIT {
        end.displays.transit.display = Some(TRANSIT);
        end.displays
            .claim_on(TRANSIT, DOCUMENT, Origin::HandedOver, Some(home()));
        let back = end.displays.give_back(TRANSIT, DOCUMENT).unwrap();
        in_flight.given = Some((TRANSIT, back));
    }
    let (_, given) = in_flight.given.clone().unwrap();
    let shell = end.shell(from, given);
    (end, in_flight, shell)
}

#[test]
fn a_return_cut_off_after_the_window_left_is_returned() {
    for from in [ENDED, TRANSIT] {
        // `Shell` still registers the app's catch.
        let (mut end, in_flight, shell) = with_shell(from);
        end.shell_done(shell, true);
        end.cancel(in_flight);
        assert_eq!(end.state(DOCUMENT), HandoverReturnState::Returned);
        assert_eq!(end.home_on(ENDED, DOCUMENT), None);
        assert_eq!(end.home_on(TRANSIT, DOCUMENT), None);
        assert!(end.nothing_under_way());
    }
}

#[test]
fn another_move_of_the_window_decides_a_return_cut_off() {
    for from in [ENDED, TRANSIT] {
        for left in [true, false] {
            let (mut end, in_flight, shell) = with_shell(from);
            let key = end.key(DOCUMENT);
            end.waits.insert(key);
            end.cancel(in_flight);
            // Neither put back nor failed while it moves, and the end's own
            // cleanup leaves it alone.
            assert_eq!(end.home_on(from, DOCUMENT), None);
            assert!(end.state(DOCUMENT).is_returning());
            assert!(!end.unsettled().contains(&DOCUMENT));

            end.shell_done(shell, left);
            let (state, stays) = if left {
                (HandoverReturnState::Returned, None)
            } else {
                (interrupted(), Some(home()))
            };
            assert_eq!(end.state(DOCUMENT), state);
            assert_eq!(end.home_on(from, DOCUMENT), stays);
            assert!(end.nothing_under_way());
        }
    }
}

#[test]
fn a_return_and_another_move_that_both_end_settle_once() {
    let (mut end, _in_flight, shell) = with_shell(ENDED);
    end.shell_done(shell, true);
    let key = end.key(DOCUMENT);
    assert_eq!(end.moves[&key].count, 1);
    end.returned(DOCUMENT);
    assert_eq!(end.state(DOCUMENT), HandoverReturnState::Returned);
    assert_eq!(end.home_on(ENDED, DOCUMENT), None);
    assert!(end.nothing_under_way());
}

#[test]
fn the_last_move_puts_the_record_back() {
    // `Shell`'s move is cut off after the return it was for, and a third
    // move of the window goes on.
    let (mut end, in_flight, shell) = with_shell(ENDED);
    let key = end.key(DOCUMENT);
    end.ledger().begin(key);
    end.cancel(in_flight);
    end.shell_done(shell, false);
    assert!(end.state(DOCUMENT).is_returning());
    let ends = end.ledger().end(key);
    assert_eq!(ends, Some(vec![(ENDED, end.lt)]));
    assert_eq!(end.state(DOCUMENT), interrupted());
    assert_eq!(end.home_on(ENDED, DOCUMENT), Some(home()));
    assert!(end.nothing_under_way());
}

#[test]
fn a_window_cut_off_on_its_way_to_transit_is_recorded_once() {
    let mut end = End::new();
    end.displays.transit.display = Some(TRANSIT);
    let moving = end.begin(DOCUMENT);
    end.displays
        .claim_on(TRANSIT, DOCUMENT, Origin::HandedOver, Some(home()));
    end.cancel(moving);
    assert_eq!(end.home_on(TRANSIT, DOCUMENT), None);
    assert_eq!(end.home_on(ENDED, DOCUMENT), Some(home()));
    assert_eq!(end.state(DOCUMENT), interrupted());

    // On its way home from there, it stays there.
    let mut moving = end.begin(NOTES);
    end.displays
        .claim_on(TRANSIT, NOTES, Origin::HandedOver, Some(home()));
    let back = end.displays.give_back(TRANSIT, NOTES).unwrap();
    moving.given = Some((TRANSIT, back));
    end.cancel(moving);
    assert_eq!(end.home_on(TRANSIT, NOTES), Some(home()));
    assert_eq!(end.home_on(ENDED, NOTES), None);
    assert_eq!(end.state(NOTES), interrupted());
}

#[test]
fn only_what_the_return_left_open_is_settled() {
    let mut end = End::new();
    assert_eq!(end.unsettled(), ALL);
    let moving = end.begin(DOCUMENT);
    end.transactions
        .update(ENDED, end.lt, |tx| tx.defer_for_turn(DRAFT.window_id))
        .unwrap();
    assert_eq!(end.unsettled(), [NOTES]);
    // Settled meanwhile, as by a display that went.
    end.transactions
        .update(ENDED, end.lt, |tx| tx.fail(DOCUMENT.window_id, "gone"))
        .unwrap();
    end.cancel(moving);
    let HandoverReturnState::Failed { reason } = end.state(DOCUMENT) else {
        panic!("it failed before");
    };
    assert_eq!(reason, "gone");
}
