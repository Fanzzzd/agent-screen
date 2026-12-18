use super::{Cancel, Picture, PointerInput, Stamp, TapPoint, ViewerGesture};
use crate::model::Rect;
use core::time::Duration;

fn ms(value: u64) -> Stamp {
    Stamp(Duration::from_millis(value))
}

const START: (f64, f64) = (50., 50.);

fn run(private: bool, scale: f64, path: &[(f64, f64)], expected: &[bool]) {
    let mut g = ViewerGesture::default();
    let bounds = Rect::new(1280., -800., 100. * scale, 100. * scale);
    let picture = Picture {
        window: 7,
        display: 42,
        content: [0., 0., 100., 100.],
        height: 100.,
        bounds,
    };
    g.layout(Some(picture), false);
    let snapshot = g.snapshot().unwrap();
    g.sample(PointerInput::Down, ms(1), TapPoint::Raw(START));
    let a = g
        .capture(0, START, private.then_some((snapshot, (0., 0.))))
        .or_else(|| g.admit(snapshot, 0, (0., 0.)))
        .unwrap();
    let down = g.down(a, a.local(START)).unwrap();
    let mut last = START;
    let mut moves = Vec::new();
    for &(dx, dy) in path {
        let at = (START.0 + dx, START.1 + dy);
        g.sample(
            PointerInput::LeftDrag((at.0 - last.0, at.1 - last.1)),
            ms(12),
            TapPoint::Raw(at),
        );
        let receipt = g.follow(0, false).or_else(|| g.active(0)).unwrap();
        moves.push(g.motion(receipt, receipt.local(at), false).unwrap());
        last = at;
    }
    g.sample(PointerInput::LeftUp, ms(40), TapPoint::Raw(last));
    let receipt = g.follow(0, true).or_else(|| g.active(0)).unwrap();
    if !private {
        g.confirm_local_up(receipt, ms(41), last, ms(42), last);
    }
    let up = g.motion(receipt, receipt.local(last), true).unwrap();
    assert!(g.dispatch(down));
    assert_eq!(moves.len(), expected.len());
    for (step, &deliver) in moves.into_iter().zip(expected) {
        assert_eq!(step.forwards_motion(), deliver);
        assert_eq!(g.dispatch(step), deliver);
    }
    let drag = expected.contains(&true);
    assert!(
        g.check_return_point(a.token, last, (last.0 + 1., last.1))
            .is_err()
    );
    assert_eq!(up.moved, drag);
    assert_eq!(g.can_place(up, bounds, ms(50)), !drag);
    assert!(g.dispatch(up));
    assert!(!g.dispatch(up));
    assert!(g.cancel(Cancel::Reset).is_none());
}

#[test]
fn jitter_stays_a_click_in_viewer_points_on_both_routes() {
    for private in [true, false] {
        for scale in [0.5, 1., 1.652, 4.] {
            for dx in [0.5, 1., 1.5, 2., 2.5] {
                run(private, scale, &[(dx, 0.)], &[false]);
            }
            run(
                private,
                scale,
                &[(2., 2.), (-1., -1.), (0., 0.)],
                &[false; 3],
            );
        }
    }
}

#[test]
fn threshold_crossing_commits_even_after_reversal() {
    for private in [true, false] {
        for scale in [0.5, 1., 4.] {
            run(
                private,
                scale,
                &[(1., 0.), (3., 0.), (0., 0.)],
                &[false, true, true],
            );
            run(private, scale, &[(2., -2.5), (1., 0.)], &[true, true]);
        }
    }
}

#[test]
fn only_continuous_hover_inside_the_same_view_can_outlive_a_release() {
    for private in [true, false] {
        for (end, extra, expected) in [
            ((56., 50.), None, true),
            ((56., 50.), Some(PointerInput::Scroll), false),
            ((56., 50.), Some(PointerInput::Down), false),
            ((156., 50.), None, false),
        ] {
            let (mut g, _) = super::tests::captured();
            let snapshot = g.snapshot().unwrap();
            let a = g
                .capture(0, START, private.then_some((snapshot, (0., 0.))))
                .or_else(|| g.admit(snapshot, 0, (0., 0.)))
                .unwrap();
            let down = g.down(a, START).unwrap();
            assert!(g.dispatch(down));
            g.sample(PointerInput::LeftUp, ms(10), TapPoint::Raw(START));
            let up = g.follow(0, true).unwrap_or(a);
            if private {
                g.captured_point(
                    up,
                    TapPoint::Raw(START),
                    crate::pointer_turn::PointerLayout {
                        generation: 1,
                        users: &[Rect::new(0., 0., 400., 300.)],
                    },
                );
            }
            g.sample(PointerInput::Hover((6., 0.)), ms(12), TapPoint::Raw(end));
            if let Some(input) = extra {
                g.sample(input, ms(13), TapPoint::Raw(end));
            }
            if !private {
                g.confirm_local_up(a, ms(11), START, ms(14), end);
            }
            let post = g.motion(up, START, true).unwrap();
            assert_eq!(g.can_place(post, a.picture.bounds, ms(15)), expected);
            if expected {
                assert!(g.check_return_point(a.token, START, end).is_ok());
                assert!(g.check_return_point(a.token, end, (150., 50.)).is_err());
                assert!(g.check_return_point(a.token, end, (55., 50.)).is_err());
            }
            assert!(!g.can_place(post, a.picture.bounds, ms(60)));
            assert!(g.dispatch(post));
            assert!(!g.dispatch(post));
        }
    }
}

#[test]
fn coalesced_excursion_or_handoff_cannot_rearm_a_passed_click() {
    for interrupt in [true, false] {
        let (mut g, _) = super::tests::captured();
        g.capture(0, START, None);
        let a = g.admit(g.snapshot().unwrap(), 0, (0., 0.)).unwrap();
        let down = g.down(a, START).unwrap();
        assert!(g.dispatch(down));
        if interrupt {
            g.interrupt_release();
        } else {
            g.sample(
                PointerInput::LeftDrag((0., 0.)),
                ms(2),
                TapPoint::Raw((54., 50.)),
            );
        }
        g.sample(
            PointerInput::LeftDrag((-1., 0.)),
            ms(3),
            TapPoint::Raw(START),
        );
        g.sample(PointerInput::LeftUp, ms(4), TapPoint::Raw(START));
        g.confirm_local_up(a, ms(5), START, ms(6), START);
        let up = g.motion(a, START, true).unwrap();
        assert!(!g.can_place(up, a.picture.bounds, ms(7)));
        assert!(g.dispatch(up));
        assert!(!g.dispatch(up));
    }
}
