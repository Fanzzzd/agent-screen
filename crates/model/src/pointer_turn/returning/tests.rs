use super::*;
use crate::model::Rect;
use crate::pointer_turn::Session;
use crate::viewer_gesture::Stamp;
use core::time::Duration;

const HOME: Point = (20.25, 25.5);
const HIDDEN: Point = (300., 200.);
const DISPLAY: Rect = Rect::new(250., 0., 100., 300.);
const LAYOUT: PointerLayout<'static> = PointerLayout {
    generation: 5,
    users: &[Rect::new(0., 0., 100., 100.)],
};

fn grant() -> (PointerTurn, Grant) {
    let mut turn = PointerTurn::default();
    let id = turn.save(HOME).unwrap();
    turn.arm(id);
    (turn, id)
}

fn refused(turn: &PointerTurn, attempt: PointerReturn) -> PointerReturn {
    let result = attempt.execute(
        turn,
        LAYOUT,
        Some(HIDDEN),
        |to| {
            assert_eq!(to, HOME);
            false
        },
        || panic!("association after failed warp"),
    );
    let ReturnResult::Retry(retry) = result else {
        panic!("missing retry");
    };
    retry
}

fn blocked(turn: &PointerTurn, attempt: PointerReturn, layout: PointerLayout<'_>, at: Point) {
    assert!(matches!(
        attempt.execute(
            turn,
            layout,
            Some(at),
            |_| panic!("unexpected warp"),
            || unreachable!()
        ),
        ReturnResult::Failed
    ));
}

#[test]
fn grant_keeps_ownership_through_one_retry_and_releases_after_either_result() {
    for success in [true, false] {
        let (mut turn, id) = grant();
        let mut warps = Vec::new();
        let mut warp = |to| {
            warps.push(to);
            warps.len() == 2 && success
        };
        let first = PointerReturn::grant(id, false).execute(
            &turn,
            LAYOUT,
            Some(HIDDEN),
            &mut warp,
            || unreachable!(),
        );
        let restored = first.finish(|retry| {
            assert!(turn.save(HOME).is_none());
            assert!(turn.start(Session::KeyboardBorrow).is_none());
            assert!(!turn.guards(HIDDEN));
            let result = retry.execute(&turn, LAYOUT, Some(HIDDEN), warp, || unreachable!());
            assert!(!matches!(result, ReturnResult::Retry(_)));
            result
        });
        assert_eq!(warps, [HOME, HOME]);
        assert_eq!(restored, success.then_some(HOME));
        turn.end(id);
        assert!(turn.save(HOME).is_some());
    }
}

#[test]
fn grant_and_replay_share_the_nearest_visible_point() {
    let (turn, id) = grant();
    assert_eq!(turn.saved_position(id, LAYOUT.users), Some(HOME));
    let users = &[
        Rect::new(-200., 0., 100., 100.),
        Rect::new(80., 0., 100., 100.),
    ];
    let expected = (80., HOME.1);
    let layout = PointerLayout { users, ..LAYOUT };
    assert_eq!(turn.saved_position(id, users), Some(expected));
    let result = PointerReturn::grant(id, true).execute(
        &turn,
        layout,
        Some(HIDDEN),
        |at| at == expected,
        || unreachable!(),
    );
    assert_eq!(result.finish(|_| unreachable!()), Some(expected));
    assert_eq!(turn.saved_position(id, &[]), None);
    blocked(
        &turn,
        PointerReturn::grant(id, true),
        PointerLayout {
            users: &[],
            ..layout
        },
        HIDDEN,
    );
}

#[test]
fn touch_revokes_ask_and_cancels_pending_retries_even_in_auto() {
    for by_mode in [false, true] {
        let (mut turn, id) = grant();
        let retry = refused(&turn, PointerReturn::grant(id, by_mode));
        assert!(turn.touch());
        blocked(&turn, retry, LAYOUT, HIDDEN);
        blocked(&turn, PointerReturn::grant(id, false), LAYOUT, HIDDEN);
        let retry = refused(&turn, PointerReturn::grant(id, true));
        blocked(&turn, retry, LAYOUT, HOME);
    }
}

#[test]
fn stale_grant_cannot_retry_into_its_replacement() {
    let (mut turn, id) = grant();
    let retry = refused(&turn, PointerReturn::grant(id, true));
    turn.end(id);
    let next = turn.save(HOME).unwrap();
    turn.arm(next);
    blocked(&turn, retry, LAYOUT, HIDDEN);
    assert_eq!(turn.saved_position(next, LAYOUT.users), Some(HOME));
}

#[test]
fn guard_requires_both_warp_and_association() {
    let turn = PointerTurn::default();
    for (warped, associated) in [(false, false), (true, false), (true, true)] {
        let retry = refused(&turn, PointerReturn::guard(HOME));
        let result = retry.execute(
            &turn,
            LAYOUT,
            Some(HIDDEN),
            |_| warped,
            || {
                assert!(warped);
                associated
            },
        );
        assert_eq!(
            result.finish(|_| unreachable!()),
            (warped && associated).then_some(HOME)
        );
    }
    let failed =
        PointerReturn::guard(HOME).execute(&turn, LAYOUT, Some(HIDDEN), |_| true, || false);
    assert_eq!(failed.finish(|_| unreachable!()), None);
}

#[test]
fn grant_and_guard_stop_at_a_new_generation_or_live_position() {
    let (turn, id) = grant();
    for (owner, attempt) in [
        (&turn, PointerReturn::grant(id, false)),
        (&PointerTurn::default(), PointerReturn::guard(HOME)),
    ] {
        let retry = refused(owner, attempt);
        blocked(
            owner,
            retry,
            PointerLayout {
                generation: 6,
                ..LAYOUT
            },
            HIDDEN,
        );
    }
    let turn = PointerTurn::default();
    blocked(
        &turn,
        refused(&turn, PointerReturn::guard(HOME)),
        LAYOUT,
        HOME,
    );
}

#[test]
fn guard_retry_cannot_compete_with_a_new_owner() {
    for owner in 0..3 {
        let mut turn = PointerTurn::default();
        let retry = refused(&turn, PointerReturn::guard(HOME));
        match owner {
            0 => {
                turn.save(HOME).unwrap();
            }
            1 => {
                turn.start(Session::KeyboardBorrow).unwrap();
            }
            _ => {
                turn.place(DISPLAY, HOME, Stamp(Duration::ZERO), LAYOUT)
                    .unwrap();
            }
        }
        blocked(&turn, retry, LAYOUT, HIDDEN);
    }
}

#[test]
fn viewer_retry_keeps_a_live_user_point_and_cannot_retry_twice() {
    for current in [HIDDEN, HOME] {
        let mut turn = PointerTurn::default();
        let id = turn
            .place(DISPLAY, HOME, Stamp(Duration::ZERO), LAYOUT)
            .unwrap();
        let retry = refused(&turn, PointerReturn::viewer(id));
        let result = retry.execute(
            &turn,
            LAYOUT,
            Some(current),
            |_| {
                assert_eq!(current, HIDDEN);
                false
            },
            || unreachable!(),
        );
        assert_eq!(
            result.finish(|_| unreachable!()),
            (current == HOME).then_some(HOME)
        );
    }
}
