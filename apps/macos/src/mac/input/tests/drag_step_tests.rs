use super::super::Button;
use super::super::mouse::PointerSource;
use super::super::worker::{PostedDown, Worker};
use crate::mac::app_turn;
use crate::model::WindowTarget;
use objc2_core_graphics::CGEventFlags;

const PREVIOUS: (f64, f64) = (27.0, 32.0);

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
        agent: true,
        viewer: None,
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
            bounds: crate::model::Rect::new(500., 100., 101., 101.),
        }),
        false,
    );
    let admission = gesture
        .admit(gesture.snapshot().unwrap(), 0, PREVIOUS)
        .unwrap();
    let press = worker.posted.as_mut().unwrap();
    press.agent = false;
    press.viewer = Some(admission.token);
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
        assert!(forwarder.prepare_agent_press().await);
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
            let result = forwarder
                .start_agent_drag(async {
                    assert_eq!(forwarder.run(|w| w.posted.is_none()).await, Some(true));
                    route
                })
                .await;
            assert_eq!(result, Some(route));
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
            assert_eq!(forwarder.prepare_click(real_input).await, Some(expected));
            assert_eq!(forwarder.run(|w| w.posted.is_none()).await, Some(true));
            assert!(forwarder.move_to((-1e9, -1e9)).await.is_ok());
            // Hover hit-tests the point. A drag would reuse the old target.
            assert_eq!(forwarder.run(|w| w.cache.is_some()).await, Some(true));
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
