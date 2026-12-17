use super::super::Button;
use super::super::PrepareError;
use super::super::mouse::{PointerSource, ViewerHit};
use super::super::worker::{PostedDown, Press, Worker};
use crate::keychord::Modifiers;
use crate::mac::app_turn;
use crate::model::{Rect, WindowTarget};
use objc2_core_graphics::CGEventFlags;

const PREVIOUS: (f64, f64) = (27.0, 32.0);
const OFFSCREEN: Rect = Rect::new(-1e9, -1e9, 800., 600.);

// Recovery can post an up only to a synthetic target that cannot
// name a process or a window on this Mac.
fn dragging(pid: i32, moved: bool) -> Worker {
    let mut worker = Worker::new();
    worker.posted = Some(PostedDown {
        target: WindowTarget {
            pid,
            window_id: u32::MAX - 1,
        },
        group: 1,
        press: Press::AgentHeld,
        at: PREVIOUS,
        moved,
    });
    worker
}

fn timeout(pid: i32) -> app_turn::Busy {
    app_turn::Busy::Turn {
        pid,
        holder: agent_screen_model::app_turn::Turn {
            display: 95,
            since_ms: 0,
            what: agent_screen_model::app_turn::What::Keys,
        },
        secs: 15,
    }
}

#[test]
fn a_queued_move_cannot_take_the_refusal_from_a_release_reply() {
    futures::executor::block_on(async {
        let forwarder = super::super::Forwarder::for_display(83);
        let refusal = timeout(i32::MAX - 12);
        let (resume, wait) = std::sync::mpsc::channel();
        let mut release = std::pin::pin!(forwarder.run_with_busy(move |w| {
            w.posted = dragging(refusal.pid(), true).posted;
            wait.recv().unwrap();
            app_turn::note(refusal);
            w.mouse_up(PREVIOUS, Button::Left, 1, CGEventFlags::empty())
        }));
        assert!(futures::poll!(&mut release).is_pending());
        let mut movement =
            std::pin::pin!(forwarder.prepare_agent_move(async |held| Ok::<_, ()>(held)));
        assert!(futures::poll!(&mut movement).is_pending());
        resume.send(()).unwrap();
        // Read the release only after the next job has finished.
        assert_eq!(movement.await, Ok(false));
        assert_eq!(release.await, Some((false, Some(refusal))));
    });
}

#[test]
fn handback_during_release_cancels_the_waiting_input_but_finishes_the_up() {
    use agent_screen_model::takeover_end::Takeover;
    futures::executor::block_on(async {
        let forwarder = super::super::Forwarder::for_display(82);
        let (resume, wait) = std::sync::mpsc::channel();
        forwarder.send(move |w| {
            w.posted = dragging(i32::MAX - 13, true).posted;
            wait.recv().unwrap();
        });
        let mut click = std::pin::pin!(forwarder.prepare_click::<()>(true));
        let mut drag =
            std::pin::pin!(forwarder.prepare_agent_points(&[PREVIOUS], async |_| Ok::<_, ()>(())));
        let mut movement = std::pin::pin!(forwarder.prepare_agent_move(async |_| Ok::<_, ()>(())));
        assert!(futures::poll!(&mut click).is_pending());
        assert!(futures::poll!(&mut drag).is_pending());
        assert!(futures::poll!(&mut movement).is_pending());
        forwarder.takeover(Takeover { on: true, epoch: 1 });
        forwarder.takeover(Takeover {
            on: false,
            epoch: 2,
        });
        resume.send(()).unwrap();
        assert_eq!(click.await, Err(PrepareError::Takeover));
        assert_eq!(drag.await, Err(PrepareError::Takeover));
        assert_eq!(movement.await, Err(PrepareError::Takeover));
        assert_eq!(forwarder.run(|w| w.posted.is_none()).await, Some(true));
    });
}

#[test]
fn viewer_up_timeout_does_not_block_the_next_hover() {
    use agent_screen_model::viewer_gesture::{Picture, ViewerGesture};

    let pid = i32::MAX - 3;
    let mut worker = dragging(pid, true);
    let mut gesture = ViewerGesture::default();
    gesture.layout(
        Some(Picture {
            window: 7,
            display: 42,
            content: [0., 0., 100., 100.],
            height: 100.,
            bounds: Rect::new(500., 100., 101., 101.),
        }),
        false,
    );
    let admission = gesture
        .admit(gesture.snapshot().unwrap(), 0, PREVIOUS)
        .unwrap();
    let press = worker.posted.as_mut().unwrap();
    press.press = Press::Viewer(admission.token);
    app_turn::bind(94);
    let refusal = timeout(pid);
    app_turn::note(refusal);
    assert!(!worker.mouse_up(PREVIOUS, Button::Left, 1, CGEventFlags::empty()));
    assert_eq!(app_turn::job_done(), Some(refusal));
    assert!(worker.posted.is_none());
    // An offscreen hover reaches hit testing without posting to an app.
    worker.mouse_moved((-1e9, -1e9), CGEventFlags::empty(), PointerSource::Viewer);
    assert!(worker.cache.is_some());
}

#[test]
fn a_timed_out_drag_must_release_before_title_bar_or_devtools_routing() {
    futures::executor::block_on(async {
        let forwarder = super::super::Forwarder::for_display(92);
        let refusal = timeout(i32::MAX - 4);
        let released = forwarder
            .run(move |worker| {
                worker.posted = dragging(refusal.pid(), true).posted;
                app_turn::note(refusal);
                worker.mouse_up(PREVIOUS, Button::Left, 1, CGEventFlags::empty())
            })
            .await;
        assert_eq!(released, Some(false));
        assert_eq!(forwarder.take_busy(), Some(refusal));

        // Neither route calls mouse_down or mouse_up on the worker.
        // The preflight alone must stop the next move becoming a drag.
        assert_eq!(
            forwarder
                .prepare_agent_points(&[PREVIOUS], async |_| Ok::<_, ()>(()))
                .await,
            Ok(())
        );
        assert_eq!(
            forwarder.run(|worker| worker.posted.is_none()).await,
            Some(true)
        );
    });
}

#[test]
fn complete_drag_routes_start_only_after_the_old_press_is_released() {
    futures::executor::block_on(async {
        let forwarder = super::super::Forwarder::for_display(90);
        for route in ["placement", "devtools"] {
            let refusal = timeout(i32::MAX - 5);
            let released = forwarder
                .run(move |worker| {
                    worker.posted = dragging(refusal.pid(), true).posted;
                    app_turn::note(refusal);
                    worker.mouse_up(PREVIOUS, Button::Left, 1, CGEventFlags::empty())
                })
                .await;
            assert_eq!(released, Some(false));
            assert_eq!(forwarder.take_busy(), Some(refusal));

            // Both routes finish without posting another down or up.
            let ready = forwarder
                .prepare_agent_points(&[PREVIOUS, (50., 60.)], async |_| Ok::<_, ()>(()))
                .await;
            assert_eq!(ready, Ok(()), "{route}");
            assert_eq!(forwarder.run(|w| w.posted.is_none()).await, Some(true));
        }
    });
}

#[test]
fn real_input_and_shared_app_clicks_end_a_timed_out_drag_before_routing() {
    use super::super::AgentClickRoute;

    futures::executor::block_on(async {
        let forwarder = super::super::Forwarder::for_display(89);
        for (real_input, expected) in [
            (true, AgentClickRoute::RealInput),
            (false, AgentClickRoute::Background),
        ] {
            let refusal = timeout(i32::MAX - 6);
            let released = forwarder
                .run(move |worker| {
                    worker.cache = None;
                    worker.posted = dragging(refusal.pid(), true).posted;
                    app_turn::note(refusal);
                    worker.mouse_up(PREVIOUS, Button::Left, 1, CGEventFlags::empty())
                })
                .await;
            assert_eq!(released, Some(false));
            assert_eq!(forwarder.take_busy(), Some(refusal));

            // A queued real click and a shared app's accessibility press
            // both finish without a posted click on the worker.
            assert_eq!(
                forwarder.prepare_click::<()>(real_input).await,
                Ok(expected)
            );
            assert_eq!(forwarder.run(|w| w.posted.is_none()).await, Some(true));
            assert!(matches!(
                forwarder.move_to((-1e9, -1e9), Modifiers::default()).await,
                Ok(false)
            ));
            // Hover hit-tests the point. A drag would reuse the old target.
            assert_eq!(forwarder.run(|w| w.cache.is_some()).await, Some(true));
        }
    });
}

#[test]
fn takeover_timeout_cannot_resume_a_drag_after_handback() {
    futures::executor::block_on(async {
        let forwarder = super::super::Forwarder::for_display(88);
        let refusal = timeout(i32::MAX - 7);
        let result = forwarder
            .run(move |w| {
                w.posted = dragging(refusal.pid(), true).posted;
                app_turn::note(refusal);
                w.mouse_up(PREVIOUS, Button::Left, 1, CGEventFlags::empty())
            })
            .await;
        assert_eq!(result, Some(false));
        assert_eq!(forwarder.take_busy(), Some(refusal));
        // The next job is the cleanup queued by Takeover, also refused.
        forwarder
            .stopped
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let pending = forwarder
            .run(move |w| {
                app_turn::note(refusal);
                w.release_for_takeover();
                w.posted.as_ref().map(|g| g.at)
            })
            .await;
        assert_eq!(pending, Some(Some(PREVIOUS)));
        assert_eq!(forwarder.take_busy(), Some(refusal));
        forwarder.stop_agent(false);
        assert_eq!(
            forwarder
                .prepare_agent_move(async |held| Ok::<_, ()>(held))
                .await,
            Ok(false)
        );
        assert!(matches!(
            forwarder.move_to((-1e9, -1e9), Modifiers::default()).await,
            Ok(false)
        ));
        assert_eq!(
            forwarder
                .run(|w| (w.posted.is_none(), w.cache.is_some()))
                .await,
            Some((true, true))
        );
    });
}

#[test]
fn viewer_hover_without_takeover_leaves_the_agents_release_for_retry() {
    futures::executor::block_on(async {
        let forwarder = super::super::Forwarder::for_display(84);
        let refusal = timeout(i32::MAX - 11);
        let released = forwarder
            .run(move |w| {
                w.posted = dragging(refusal.pid(), true).posted;
                app_turn::note(refusal);
                w.mouse_up(PREVIOUS, Button::Left, 1, CGEventFlags::empty())
            })
            .await;
        assert_eq!(released, Some(false));
        assert_eq!(forwarder.take_busy(), Some(refusal));
        forwarder.mouse_moved_in(OFFSCREEN.mid(), CGEventFlags::empty(), || OFFSCREEN);
        let retry = forwarder
            .button(PREVIOUS, false, Modifiers::default(), None)
            .await;
        assert!(matches!(retry, Ok((Some(target), None)) if target.pid == refusal.pid()));
        assert_eq!(forwarder.run(|w| w.posted.is_none()).await, Some(true));
    });
}

#[test]
fn viewer_hover_retries_a_timed_out_takeover_release_without_a_press() {
    futures::executor::block_on(async {
        let forwarder = super::super::Forwarder::for_display(86);
        let refusal = timeout(i32::MAX - 9);
        forwarder
            .stopped
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let pending = forwarder
            .run(move |w| {
                w.posted = dragging(refusal.pid(), true).posted;
                app_turn::note(refusal);
                w.release_for_takeover();
                w.posted
                    .as_ref()
                    .is_some_and(|g| g.press == Press::TakeoverRelease)
            })
            .await;
        assert_eq!(pending, Some(true));
        assert_eq!(forwarder.take_busy(), Some(refusal));
        // No handback or new press. The first Viewer hover after the
        // turn frees must both finish the release and reach hit testing.
        forwarder.mouse_moved_in(OFFSCREEN.mid(), CGEventFlags::empty(), || OFFSCREEN);
        assert_eq!(
            forwarder
                .run(|w| (w.posted.is_none(), w.cache.is_some()))
                .await,
            Some((true, true))
        );
        assert!(forwarder.agent_stopped());
    });
}

#[test]
fn viewer_press_and_hover_locate_after_takeover_recovery_or_cancel_offline() {
    let refusal = timeout(i32::MAX - 14);
    app_turn::bind(81);
    let moved = OFFSCREEN.offset(1400., -200.);
    for action in [ViewerHit::Press, ViewerHit::Hover] {
        for current in [moved, Rect::default()] {
            let mut worker = dragging(refusal.pid(), true);
            app_turn::note(refusal);
            worker.release_for_takeover();
            assert_eq!(app_turn::job_done(), Some(refusal));
            // While the App Turn is refused, even looking up the
            // hit-test point would be too early.
            app_turn::note(refusal);
            assert_eq!(
                worker.viewer_hit_point(PREVIOUS, action, || panic!("still waiting")),
                None
            );
            assert_eq!(app_turn::job_done(), Some(refusal));
            let point = worker.viewer_hit_point(PREVIOUS, action, || current);
            assert_eq!(app_turn::job_done(), None);
            assert!(worker.posted.is_none());
            let expected =
                (current == moved).then_some((moved.x + PREVIOUS.0, moved.y + PREVIOUS.1));
            assert_eq!(point, expected);
        }
    }
}

#[test]
fn agent_move_checks_the_target_after_recovery_but_keeps_a_live_drag() {
    futures::executor::block_on(async {
        let forwarder = super::super::Forwarder::for_display(85);
        let refusal = timeout(i32::MAX - 10);
        assert_eq!(
            forwarder
                .run(move |w| {
                    w.posted = dragging(refusal.pid(), true).posted;
                })
                .await,
            Some(())
        );
        assert_eq!(
            forwarder
                .prepare_agent_move(async |held| Ok::<_, ()>(held))
                .await,
            Ok(true)
        );
        let released = forwarder
            .run(move |w| {
                assert!(
                    w.posted
                        .as_ref()
                        .is_some_and(|g| g.press == Press::AgentHeld)
                );
                app_turn::note(refusal);
                w.mouse_up(PREVIOUS, Button::Left, 1, CGEventFlags::empty())
            })
            .await;
        assert_eq!(released, Some(false));
        assert_eq!(forwarder.take_busy(), Some(refusal));
        // The point is covered by a prompt by the time the up gets through.
        let result = forwarder
            .prepare_agent_move(async |_| {
                if forwarder.run(|w| w.posted.is_none()).await == Some(true) {
                    return Err("prompt");
                }
                Ok(())
            })
            .await;
        assert_eq!(result, Err(PrepareError::Guard("prompt")));
        assert_eq!(forwarder.run(|w| w.cache.is_none()).await, Some(true));
    });
}

#[test]
fn a_changed_press_or_drag_endpoint_is_refused_after_release() {
    futures::executor::block_on(async {
        let forwarder = super::super::Forwarder::for_display(87);
        let to = (50., 60.);
        for (points, changed) in [
            (&[PREVIOUS][..], PREVIOUS),
            (&[PREVIOUS, to][..], PREVIOUS),
            (&[PREVIOUS, to][..], to),
        ] {
            let seeded = forwarder
                .run(|w| {
                    w.posted = dragging(i32::MAX - 8, true).posted;
                })
                .await;
            assert_eq!(seeded, Some(()));
            // The point becomes unavailable when the old up gets through.
            let result = forwarder
                .prepare_agent_points(points, async |at| {
                    if at == changed && forwarder.run(|w| w.posted.is_none()).await == Some(true) {
                        return Err(at);
                    }
                    Ok(())
                })
                .await;
            assert_eq!(result, Err(PrepareError::Guard(changed)));
        }
    });
}

#[test]
fn agent_up_survives_a_refused_turn_and_takeover_cleanup() {
    let pid = i32::MAX - 2;
    let mut worker = dragging(pid, true);
    app_turn::bind(96);
    let busy = timeout(pid);
    // A timeout refuses further delivery to this pid for the whole job.
    app_turn::note(busy);
    assert!(!worker.mouse_up((50.0, 60.0), Button::Left, 1, CGEventFlags::empty()));
    assert_eq!(worker.posted.as_ref().map(|g| g.group), Some(1));
    worker.release_agent_button();
    let stopped = std::sync::atomic::AtomicBool::new(true);
    assert_eq!(
        worker.mouse_down(
            PREVIOUS,
            Button::Left,
            1,
            CGEventFlags::empty(),
            PointerSource::Agent(&stopped),
        ),
        None
    );
    assert_eq!(app_turn::job_done(), Some(busy));
    assert_eq!(worker.posted.as_ref().map(|g| g.at), Some(PREVIOUS));
}

#[test]
fn a_refused_drag_step_keeps_the_last_point_for_takeover() {
    let pid = i32::MAX;
    app_turn::bind(99);
    let refusal = app_turn::Busy::KeyWindow { pid, holder: 98 };
    app_turn::note(refusal);
    let mut worker = dragging(pid, true);
    worker.mouse_dragged((220.0, 80.0), Button::Left, CGEventFlags::empty());
    let released_at = worker.posted.take().map(|g| g.at);
    assert_eq!(app_turn::job_done(), Some(refusal));
    assert_eq!(released_at, Some(PREVIOUS));
}

#[test]
fn takeover_after_the_turn_prevents_the_first_drag_step() {
    app_turn::bind(97);
    let mut worker = dragging(i32::MAX - 1, false);
    let allowed = std::cell::Cell::new(true);
    let sent =
        worker.mouse_dragged_while((220.0, 80.0), Button::Left, CGEventFlags::empty(), || {
            allowed.replace(false)
        });
    assert_eq!(app_turn::job_done(), None);
    assert!(!sent);
    assert_eq!(
        worker.posted.take().map(|g| (g.at, g.moved)),
        Some((PREVIOUS, false))
    );
}
