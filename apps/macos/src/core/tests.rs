use super::repark::execute_repark_writes;
use super::*;
use crate::model::{Rect, WindowTarget};

#[test]
fn repark_writes_skip_timed_out_pid_and_respect_pass_budget() {
    let shifts = vec![
        (
            WindowTarget {
                pid: 10,
                window_id: 1,
            },
            Rect::new(0.0, 0.0, 100.0, 100.0),
        ),
        (
            WindowTarget {
                pid: 10,
                window_id: 2,
            },
            Rect::new(0.0, 0.0, 100.0, 100.0),
        ),
        (
            WindowTarget {
                pid: 20,
                window_id: 3,
            },
            Rect::new(0.0, 0.0, 100.0, 100.0),
        ),
        (
            WindowTarget {
                pid: 30,
                window_id: 4,
            },
            Rect::new(0.0, 0.0, 100.0, 100.0),
        ),
    ];
    let now_ms = std::cell::Cell::new(0u64);
    let mut called = Vec::new();
    let failed = execute_repark_writes(
        &shifts,
        Duration::from_millis(500),
        || Duration::from_millis(now_ms.get()),
        |target, _| {
            called.push(target.window_id);
            match target.window_id {
                1 => {
                    now_ms.set(now_ms.get() + 250);
                    Err(ax::ReparkMoveError::TimedOut)
                }
                3 => {
                    now_ms.set(now_ms.get() + 300);
                    Ok(())
                }
                _ => Ok(()),
            }
        },
    );
    // Window 2 of hung pid 10 was skipped without calling AX; window 3 of pid 20
    // ran and succeeded; window 4 hit the 500ms budget cap and was deferred!
    assert_eq!(called, vec![1, 3]);
    assert_eq!(
        failed.into_iter().map(|t| t.window_id).collect::<Vec<_>>(),
        vec![1, 2, 4]
    );
}

#[test]
fn spare_infos_mark_physically_occupied_spare_without_releasing_it_on_tidy() {
    let raw = vec![(9, (1280.0, 800.0), false), (10, (1280.0, 800.0), false)];
    let counts = HashMap::from([(9, 0usize), (10, 0usize)]);
    let mut physical = HashSet::new();
    physical.insert(9);
    let infos = Core::spare_infos_with(&raw, &[], &counts, &physical, &OldSide::default());
    assert!(!infos[0].has_windows);
    assert!(infos[0].physically_covered);
    assert!(!infos[1].physically_covered);
    // `pick_spare` skips covered spare 9 and hands out clean spare 10 (index 1).
    assert_eq!(
        agent_screen_model::spares::pick_spare(&infos, (1280.0, 800.0)),
        Some(1)
    );
    // `keep_spares` keeps both spares so idle `tidy` causes zero churn (M1).
    assert_eq!(
        agent_screen_model::spares::keep_spares(&infos, true, 3, &[]),
        vec![true, true]
    );
}

#[test]
fn core_session_wiring_reregisters_input_queue_owners_and_rejects_closed_connections() {
    use crate::model::Owner;

    let mut displays = Displays::<()>::default();
    let mut input_queue = agent_screen_model::input_queue::InputQueue::new(
        agent_screen_model::input_queue::Gate::ASK,
    );
    let mut closed = FxHashSet::default();
    let mut closed_order = std::collections::VecDeque::new();
    let mut sessions = FxHashMap::default();

    // Session "s1" creates display 7 on connection 1 and registers in InputQueue.
    let owner1 = Owner {
        session_key: "s1".into(),
        client: "Claude".into(),
        title: "Work".into(),
        connection: 1,
    };
    displays.add(
        7,
        "Agent Screen 1".into(),
        (1280.0, 800.0),
        Some(owner1.clone()),
        (),
    );
    input_queue.register(7, &owner1);
    sessions.insert(1, "s1".into());

    // 1. Overlapping connection 2 joins "s1"; closing connection 1 migrates display 7
    // AND re-registers InputQueue ownership onto connection 2 (`L3` / `RV6`).
    let (started_on_2, _) = Core::begin_session_call_in(
        &mut displays,
        &mut input_queue,
        &closed,
        &mut sessions,
        2,
        Some("s1"),
        None,
        100,
    );
    assert_eq!(started_on_2.as_deref(), Some("s1"));
    assert_eq!(
        Core::reuse_session_display_in(&mut displays, &mut input_queue, &closed, 2, "s1", 100),
        Some(7)
    );
    let marked = Core::disconnect_connection_in(
        &mut displays,
        &mut input_queue,
        &mut closed,
        &mut closed_order,
        &mut sessions,
        1,
        200,
    );
    assert_eq!(marked, 0);
    assert!(input_queue.owner(7, 2).is_ok());
    assert!(input_queue.owner(7, 1).is_err());

    // Closed connection 1 is rejected by begin_session_call_in, reuse_session_display_in,
    // and rebind_session_in (`L3` / `RV6`).
    assert_eq!(
        Core::begin_session_call_in(
            &mut displays,
            &mut input_queue,
            &closed,
            &mut sessions,
            1,
            Some("s1"),
            Some(7),
            210,
        ),
        (None, false)
    );
    assert_eq!(
        Core::reuse_session_display_in(&mut displays, &mut input_queue, &closed, 1, "s1", 210),
        None
    );

    // 2. Closing connection 2 puts display 7 into disconnect grace; a late call on
    // closed connection 2 cannot rebind it, while open connection 3 rebinds display 7
    // AND re-registers InputQueue ownership onto connection 3 (`L3` / `RV6`).
    let marked_2 = Core::disconnect_connection_in(
        &mut displays,
        &mut input_queue,
        &mut closed,
        &mut closed_order,
        &mut sessions,
        2,
        300,
    );
    assert_eq!(marked_2, 1);
    assert!(
        Core::rebind_session_in(&mut displays, &mut input_queue, &closed, "s1", 2, 350).is_empty()
    );
    let (started_on_3, rebound_3) = Core::begin_session_call_in(
        &mut displays,
        &mut input_queue,
        &closed,
        &mut sessions,
        3,
        Some("s1"),
        Some(7),
        400,
    );
    assert_eq!(started_on_3.as_deref(), Some("s1"));
    assert!(rebound_3);
    assert!(input_queue.owner(7, 3).is_ok());
}

#[test]
fn wake_channel_coalesces_many_notifications_without_unbounded_growth() {
    let (tx, mut rx) = wake_channel();
    for _ in 0..10_000 {
        tx.notify();
    }
    let mut drained = 0usize;
    while rx.try_recv().is_ok() {
        drained += 1;
    }
    // `futures::channel::mpsc::channel(1)` caps capacity at 1 + senders (2).
    assert!((1..=2).contains(&drained));
    assert!(rx.try_recv().is_err());

    tx.notify();
    assert!(rx.try_recv().is_ok());
    assert!(rx.try_recv().is_err());
}
