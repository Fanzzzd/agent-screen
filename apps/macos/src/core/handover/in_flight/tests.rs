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
        *self.moves.entry(self.key(target)).or_insert(0) += 1;
        InFlight {
            id: ENDED,
            lifetime: self.lt,
            target,
            given: Some((ENDED, given)),
        }
    }

    fn returned(&mut self, target: WindowTarget) {
        let key = self.key(target);
        assert!(end_move(&mut self.moves, key));
        self.transactions
            .confirm_returned(ENDED, self.lt, target.window_id)
            .unwrap();
    }

    fn cancel(&mut self, in_flight: InFlight) {
        cancel_in(
            &mut self.displays,
            &mut self.transactions,
            &mut self.moves,
            &mut self.waits,
            in_flight,
        );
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
                    let moving = scopeguard::guard(begun, move |m| cut_off.borrow_mut().push(m));
                    if target == DOCUMENT {
                        let document = document.take().unwrap();
                        document.await.ok();
                    }
                    ScopeGuard::into_inner(moving);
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
        .fail(ENDED, lt, DRAFT.window_id, INTERRUPTED)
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

#[test]
fn a_return_that_ended_owes_nothing() {
    let owes = Rc::new(RefCell::new(0));
    let guard = || {
        let owes = owes.clone();
        scopeguard::guard((), move |()| *owes.borrow_mut() += 1)
    };
    ScopeGuard::into_inner(guard());
    assert_eq!(*owes.borrow(), 0);
    let panics = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _moving = guard();
        std::panic::resume_unwind(Box::new(()));
    }));
    assert!(panics.is_err());
    assert_eq!(*owes.borrow(), 1);
}

#[test]
fn another_move_of_the_window_decides_instead() {
    let mut end = End::new();
    let first = end.begin(DOCUMENT);
    // The move `Shell` counts for the same return, not dropped yet.
    let key = end.key(DOCUMENT);
    *end.moves.get_mut(&key).unwrap() += 1;
    end.cancel(first);
    assert_eq!(end.moves[&key], 1);
    assert!(end.waits.contains(&key));
    assert!(end.state(DOCUMENT).is_returning());
    assert!(!end.unsettled().contains(&DOCUMENT));
    // Its record is back, so that one's end reads as a window that stayed.
    assert_eq!(end.home_on(ENDED, DOCUMENT), Some(home()));
    assert!(end_move(&mut end.moves, key));
    assert!(!end_move(&mut end.moves, key));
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
        .defer_for_turn(ENDED, end.lt, DRAFT.window_id)
        .unwrap();
    assert_eq!(end.unsettled(), [NOTES]);
    // Settled meanwhile, as by a display that went.
    end.transactions
        .fail(ENDED, end.lt, DOCUMENT.window_id, "gone")
        .unwrap();
    end.cancel(moving);
    let HandoverReturnState::Failed { reason } = end.state(DOCUMENT) else {
        panic!("it failed before");
    };
    assert_eq!(reason, "gone");
}
