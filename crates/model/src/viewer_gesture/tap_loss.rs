use super::*;

fn viewer() -> ViewerGesture {
    let mut g = ViewerGesture::default();
    g.layout(
        Some(Picture {
            window: 1,
            display: 2,
            content: [0., 0., 100., 100.],
            height: 100.,
            bounds: Rect::new(500., 100., 101., 101.),
        }),
        false,
    );
    g
}

fn capture(g: &mut ViewerGesture) -> Admission {
    g.capture(0, Some((g.snapshot().unwrap(), (0., 0.))))
        .unwrap()
}

#[test]
fn queued_physical_up_survives_tap_loss_before_the_next_down_reaches_main() {
    let mut g = viewer();
    let first = capture(&mut g);
    let down = g.down(first, (1., 1.)).unwrap();
    let released = g.follow(0, true).unwrap();
    let second = capture(&mut g);
    g.disable().unwrap();
    let up = g.motion(released.token, (2., 2.), true).unwrap();
    assert!(!g.current(second.token));
    assert!(g.down(second, (3., 3.)).is_none());
    assert!(g.cancel(Cancel::TapDisabled).is_none());
    assert!(g.cancel(Cancel::TapDisabled).is_none());
    assert!(!g.live(second.token));
    assert!(g.dispatch(down));
    assert!(g.dispatch(up));
    assert!(!g.dispatch(down));
    assert!(!g.dispatch(up));
    assert!(g.disable().is_none());
    assert!(g.held().is_none());
}

#[test]
fn a_replacement_preserves_a_captured_release_even_before_worker_dispatch() {
    for early in [false, true] {
        let mut g = viewer();
        let first = capture(&mut g);
        if early {
            g.follow(0, true).unwrap();
        }
        let down = g.down(first, (1., 1.)).unwrap();
        if !early {
            g.follow(0, true).unwrap();
        }
        let next = capture(&mut g);
        let up = g
            .cancel(Cancel::Replaced {
                button: 0,
                next: next.token,
            })
            .unwrap();
        assert!(g.live(first.token));
        assert!(g.dispatch(down));
        assert!(g.dispatch(up));
        assert!(!g.dispatch(up));
        assert!(g.motion(first.token, (2., 2.), true).is_none());
    }
}

#[derive(Clone, Copy, Debug)]
enum Event {
    Down,
    Up,
    Loss,
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Tap,
    Main,
    Worker,
}

// Replay each prefix through the public interface. Only schedule a queue
// that has work, preserving FIFO within all three queues.
fn enumerate(events: &[Event], steps: &mut Vec<Step>) -> usize {
    let mut g = viewer();
    let mut tap = events.iter();
    let mut main = VecDeque::new();
    let mut worker = VecDeque::new();
    let mut captured = Vec::new();
    let mut completed = Vec::new();
    let mut cancelled = Vec::new();
    let mut delivered = Vec::new();
    for step in steps.iter() {
        match step {
            Step::Tap => match tap.next().unwrap() {
                Event::Down => {
                    let receipt = capture(&mut g);
                    captured.push(receipt.token);
                    main.push_back((Event::Down, Some(receipt)));
                }
                Event::Up => {
                    let receipt = g.follow(0, true).unwrap();
                    completed.push(receipt.token);
                    main.push_back((Event::Up, Some(receipt)));
                }
                Event::Loss => {
                    // Loss after the latest up produces no recovery callback.
                    // In that case main still processes replacement in FIFO order.
                    let outstanding = !completed.contains(captured.last().unwrap());
                    assert_eq!(g.disable().is_some(), outstanding);
                    if outstanding {
                        cancelled
                            .extend(captured.iter().copied().filter(|t| !completed.contains(t)));
                        main.push_back((Event::Loss, None));
                    }
                }
            },
            Step::Main => match main.pop_front().unwrap() {
                (_, Some(a)) if !g.current(a.token) => {}
                (Event::Down, Some(a)) => {
                    cancelled.extend(
                        captured
                            .iter()
                            .copied()
                            .take_while(|&t| t != a.token)
                            .filter(|t| !completed.contains(t)),
                    );
                    worker.extend(g.cancel(Cancel::Replaced {
                        button: 0,
                        next: a.token,
                    }));
                    worker.push_back(g.down(a, (1., 1.)).unwrap());
                }
                (Event::Up, Some(a)) => {
                    worker.push_back(g.motion(a.token, (2., 2.), true).unwrap());
                }
                (Event::Loss, None) => worker.extend(g.cancel(Cancel::TapDisabled)),
                _ => unreachable!(),
            },
            Step::Worker => {
                let post = worker.pop_front().unwrap();
                let sent = g.dispatch(post);
                if post.phase == Phase::Down {
                    assert_eq!(
                        sent,
                        !cancelled.contains(&post.token),
                        "{events:?} {steps:?}"
                    );
                }
                if sent {
                    delivered.push((post.token, post.phase));
                }
            }
        }
    }
    let mut count = 0;
    for (step, ready) in [
        (Step::Tap, tap.len() > 0),
        (Step::Main, !main.is_empty()),
        (Step::Worker, !worker.is_empty()),
    ] {
        if ready {
            steps.push(step);
            count += enumerate(events, steps);
            steps.pop();
        }
    }
    if count != 0 {
        return count;
    }
    assert_eq!(g.held(), None, "{events:?} {steps:?}");
    let mut expected = Vec::new();
    for token in captured {
        if completed.contains(&token) || delivered.contains(&(token, Phase::Down)) {
            expected.extend([(token, Phase::Down), (token, Phase::Up)]);
        }
    }
    assert_eq!(delivered, expected, "{events:?} {steps:?}");
    1
}

#[test]
fn all_tap_main_and_worker_orderings() {
    use Event::{Down, Loss, Up};
    // Each row gives the physical events and number of legal FIFO schedules.
    // A and B each have an up or miss it. Lose the tap after either or both.
    let cases: &[(&[Event], usize)] = &[
        (&[Down, Loss], 4),
        (&[Down, Up, Loss], 21),
        (&[Down, Down, Loss], 50),
        (&[Down, Up, Down, Loss], 362),
        (&[Down, Down, Up, Loss], 386),
        (&[Down, Up, Down, Up, Loss], 2574),
        (&[Down, Loss, Down, Up], 231),
        (&[Down, Up, Loss, Down, Up], 956),
        (&[Down, Loss, Down, Loss], 181),
        (&[Down, Up, Loss, Down, Loss], 758),
        (&[Down, Loss, Down, Up, Loss], 1223),
        (&[Down, Up, Loss, Down, Up, Loss], 5077),
    ];
    for &(events, schedules) in cases {
        assert_eq!(enumerate(events, &mut Vec::new()), schedules, "{events:?}");
    }
}
