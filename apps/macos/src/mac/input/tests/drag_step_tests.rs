use super::super::Button;
use super::super::mouse::PointerSource;
use super::super::worker::{PostedDown, Worker};
use crate::mac::app_turn;
use crate::model::WindowTarget;
use objc2_core_graphics::CGEventFlags;

const PREVIOUS: (f64, f64) = (27.0, 32.0);

// No test posts an event. The synthetic target also cannot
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

#[test]
fn agent_up_survives_a_refused_turn_and_takeover_cleanup() {
    let pid = i32::MAX - 2;
    let mut worker = dragging(pid, true);
    app_turn::bind(96);
    let busy = app_turn::Busy::Turn {
        pid,
        holder: agent_screen_model::app_turn::Turn {
            display: 95,
            since_ms: 0,
            what: agent_screen_model::app_turn::What::Keys,
        },
        secs: 15,
    };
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
