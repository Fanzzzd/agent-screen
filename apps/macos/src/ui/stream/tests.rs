//! Unit tests for stream planning, wake gating and repair backoff.

use super::plan::{Stream, WantPlan, needs_fresh_stream, should_wake_idle_stream};
use super::wake_gate::{UiWakeGate, WakeAction};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[test]
fn peek_reconfigures_in_place_when_frame_exists_and_rebuilds_only_when_needed() {
    let thumb = (800, 500);
    let full = (2560, 1600);
    assert!(!needs_fresh_stream((1, thumb), (12, thumb), true));
    assert!(needs_fresh_stream((1, thumb), (12, thumb), false));
    assert!(needs_fresh_stream((12, thumb), (60, full), true));
    assert!(!needs_fresh_stream((60, full), (12, thumb), true));
}

#[test]
fn idle_stream_wakes_only_for_new_subscriber_past_failure_backoff() {
    let now = Instant::now();
    let future = now + Duration::from_secs(5);
    assert!(should_wake_idle_stream(true, None, now));
    // Repeated waitForChange calls from the same subscriber do not restart
    // an idle stream early.
    assert!(!should_wake_idle_stream(false, None, now));
    // A failing capture honors its backoff even for a new subscriber.
    assert!(!should_wake_idle_stream(true, Some(future), now));
    assert!(should_wake_idle_stream(true, Some(now), now));
}

#[test]
fn stream_apply_want_wires_backoff_warm_reconfigure_and_pixel_growth() {
    let now = Instant::now();
    let future = now + Duration::from_secs(5);
    let thumb = (800, 500);
    let full = (2560, 1600);
    let mut s = Stream::new();

    // Warm 1 fps subscriber starts an idle stream immediately.
    assert_eq!(
        s.apply_want("warm", 1, thumb, false, false, now),
        WantPlan::Start
    );
    assert_eq!(s.running, (1, thumb));

    // Simulate failed start entering backoff: repeated wants and rate raises
    // update desired rate without bypassing `retry_at`.
    s.failures = 2;
    s.retry_at = Some(future);
    assert_eq!(
        s.apply_want("warm", 1, thumb, false, false, now),
        WantPlan::NoOp
    );
    assert_eq!(
        s.apply_want("agent", 1, thumb, false, false, now),
        WantPlan::NoOp
    );
    assert_eq!(
        s.apply_want("peek", 12, thumb, false, false, now),
        WantPlan::NoOp
    );
    assert_eq!(s.running, (12, thumb));

    // Once backoff elapses, a new subscriber wakes the idle stream.
    assert_eq!(
        s.apply_want("viewer_probe", 12, thumb, false, false, future),
        WantPlan::Start
    );

    // With a live capture and cached frame, dropping back to 1 fps and
    // hovering Peek (12 fps) reconfigures in place instead of rebuilding.
    s.retry_at = None;
    let _ = s.apply_want("peek", 0, (0, 0), true, true, future);
    let _ = s.apply_want("viewer_probe", 0, (0, 0), true, true, future);
    assert_eq!(s.running, (1, thumb));
    assert_eq!(
        s.apply_want("peek", 12, thumb, true, true, future),
        WantPlan::Reconfigure
    );
    // Opening Viewer at full pixels rebuilds the stream for higher resolution.
    assert_eq!(
        s.apply_want("viewer", 60, full, true, true, future),
        WantPlan::RestartFresh { start_now: true }
    );
    // Dropping every subscriber stops the running capture.
    let _ = s.apply_want("warm", 0, (0, 0), true, true, future);
    let _ = s.apply_want("agent", 0, (0, 0), true, true, future);
    let _ = s.apply_want("peek", 0, (0, 0), true, true, future);
    assert_eq!(
        s.apply_want("viewer", 0, (0, 0), true, true, future),
        WantPlan::Stop
    );
}

#[test]
fn web_want_does_not_enable_agent_change_counting() {
    let now = Instant::now();
    let mut s = Stream::new();
    assert!(!s.latest.counting());

    let _ = s.apply_want("web", 8, (1280, 800), false, false, now);
    assert!(!s.latest.counting());

    let _ = s.apply_want("agent", 30, (416, 260), true, true, now);
    assert!(s.latest.counting());

    let _ = s.apply_want("agent", 0, (0, 0), true, true, now);
    assert!(!s.latest.counting());

    let _ = s.apply_want("web", 0, (0, 0), true, true, now);
    assert!(!s.latest.counting());
}

#[test]
fn agent_warm_keeps_stream_warm_without_luma_counting_and_throttles_ui_wakes() {
    let now = Instant::now();
    let mut s = Stream::new();
    let thumb = (800, 500);
    let small = (416, 260);
    let full = (2560, 1600);

    // Non-UI subscriber only: no UI main-thread wakeups.
    let _ = s.apply_want("agent-warm", 30, small, false, false, now);
    assert!(!s.latest.counting());
    assert_eq!(s.ui_min_interval_ns.load(Ordering::Relaxed), u64::MAX);

    // Adding `"warm"` (1 fps UI) while `"agent-warm"` runs at 30 fps
    // throttles UI wakeups to 1 fps instead of waking the main thread 30/s.
    let _ = s.apply_want("warm", 1, thumb, true, true, now);
    assert_eq!(s.ui_min_interval_ns.load(Ordering::Relaxed), 1_000_000_000);

    // Active `"agent"` enables counting; dropping `"agent"` while keeping
    // `"agent-warm"` immediately turns counting off without stopping capture.
    let _ = s.apply_want("agent", 30, small, true, true, now);
    assert!(s.latest.counting());
    assert_eq!(
        s.apply_want("agent", 0, (0, 0), true, true, now),
        WantPlan::NoOp
    );
    assert!(!s.latest.counting());
    assert_eq!(s.running.0, 30);

    // Opening Viewer (60 fps UI) sets UI wake interval to 0 (every frame).
    let _ = s.apply_want("viewer", 60, full, true, true, now);
    assert_eq!(s.ui_min_interval_ns.load(Ordering::Relaxed), 0);
}

#[test]
fn ui_wake_gate_schedules_single_trailing_wake_for_throttled_burst() {
    let gate = UiWakeGate::new();
    let t0 = Instant::now();
    let one_sec = 1_000_000_000u64;

    // Suppressed when no UI subscriber exists.
    assert_eq!(gate.on_frame(u64::MAX, t0), WakeAction::Suppress);

    // First frame wakes immediately.
    assert_eq!(gate.on_frame(one_sec, t0), WakeAction::WakeNow);

    // Burst within the 1 s window schedules one trailing wake and coalesces
    // further frames until it fires.
    let g1 = match gate.on_frame(one_sec, t0 + Duration::from_millis(100)) {
        WakeAction::ScheduleTrailing { delay, generation } => {
            assert_eq!(delay, Duration::from_millis(900));
            generation
        }
        other => panic!("expected ScheduleTrailing, got {other:?}"),
    };
    assert_eq!(
        gate.on_frame(one_sec, t0 + Duration::from_millis(250)),
        WakeAction::AlreadyScheduled
    );
    assert_eq!(
        gate.on_frame(one_sec, t0 + Duration::from_millis(700)),
        WakeAction::AlreadyScheduled
    );

    // Trailing wake delivers the final frame of the burst and starts a new
    // throttle window from `t0 + 1000ms`.
    assert!(gate.finish_trailing(g1, one_sec, t0 + Duration::from_millis(1000)));
    assert!(!gate.finish_trailing(g1, one_sec, t0 + Duration::from_millis(1000)));

    // Another burst right after trailing wake schedules a new trailing wake.
    let g2 = match gate.on_frame(one_sec, t0 + Duration::from_millis(1100)) {
        WakeAction::ScheduleTrailing { delay, generation } => {
            assert_eq!(delay, Duration::from_millis(900));
            generation
        }
        other => panic!("expected ScheduleTrailing, got {other:?}"),
    };

    // Raising UI rate (e.g. Peek at 10 fps = 100ms) while a 1s trailing
    // wake is pending either wakes immediately or supersedes with an earlier
    // trailing wake.
    let g3 = match gate.on_frame(200_000_000, t0 + Duration::from_millis(1150)) {
        WakeAction::ScheduleTrailing { delay, generation } => {
            assert_eq!(delay, Duration::from_millis(50));
            generation
        }
        other => panic!("expected earlier ScheduleTrailing, got {other:?}"),
    };
    assert!(!gate.finish_trailing(g2, 200_000_000, t0 + Duration::from_millis(1200)));
    assert!(gate.finish_trailing(g3, 200_000_000, t0 + Duration::from_millis(1200)));

    // Unthrottled (`min_ns == 0`) always wakes immediately and cancels any
    // prior trailing wake.
    let g4 = match gate.on_frame(one_sec, t0 + Duration::from_millis(1300)) {
        WakeAction::ScheduleTrailing { generation, .. } => generation,
        other => panic!("expected ScheduleTrailing, got {other:?}"),
    };
    assert_eq!(
        gate.on_frame(0, t0 + Duration::from_millis(1350)),
        WakeAction::WakeNow
    );
    assert!(!gate.finish_trailing(g4, 0, t0 + Duration::from_millis(2200)));

    // Unsubscribing all UI views cancels a pending trailing wake.
    let g5 = match gate.on_frame(one_sec, t0 + Duration::from_millis(1400)) {
        WakeAction::ScheduleTrailing { generation, .. } => generation,
        other => panic!("expected ScheduleTrailing, got {other:?}"),
    };
    assert!(!gate.finish_trailing(g5, u64::MAX, t0 + Duration::from_millis(2350)));
}

#[test]
fn plan_repair_resets_breaks_from_good_serial_without_ui_wakes() {
    let mut s = Stream::new();

    // Capture 1 delivered a verified frame (no UI view woke on it).
    s.latest.good_serial.fetch_max(1, Ordering::Relaxed);
    assert_eq!(s.plan_repair(1), (false, Duration::ZERO));
    assert_eq!(s.breaks, 1);

    // Capture 2 also delivered a verified frame without waking UI; when it
    // breaks later, `breaks` resets so restart is immediate (no backoff).
    s.latest.good_serial.fetch_max(2, Ordering::Relaxed);
    assert_eq!(s.plan_repair(2), (false, Duration::ZERO));
    assert_eq!(s.breaks, 1);

    // Captures 3 and 4 break before delivering any good frame: backoff
    // escalates normally.
    assert_eq!(s.plan_repair(3), (true, Duration::from_millis(500)));
    assert_eq!(s.breaks, 2);
    assert_eq!(s.plan_repair(4), (true, Duration::from_millis(1000)));
    assert_eq!(s.breaks, 3);

    // Capture 5 delivers a good frame: its later break resets backoff.
    s.latest.good_serial.fetch_max(5, Ordering::Relaxed);
    assert_eq!(s.plan_repair(5), (false, Duration::ZERO));
    assert_eq!(s.breaks, 1);
}

#[test]
fn revocation_discards_a_pending_start_and_preserves_demand() {
    let mut stream = Stream::new();
    let _ = stream.apply_want("agent", 30, (416, 260), false, false, Instant::now());
    let pending = stream.latest.clone();
    stream.starting = true;
    assert!(stream.suspend().is_none());
    assert!(pending.user_stopped());
    assert!(stream.idle());
    assert!(stream.latest.counting());
    assert_eq!(stream.running, (30, (416, 260)));
}

#[test]
fn stop_sharing_survives_wake_resize_and_subscriber_changes_for_this_display() {
    use screencapturekit::error::SCStreamErrorCode;
    let mut stream = Stream::new();
    let now = Instant::now();
    let thumb = (800, 500);
    assert_eq!(
        stream.apply_want("warm", 1, thumb, false, false, now),
        WantPlan::Start
    );
    stream
        .latest
        .note_stop(&SCStreamErrorCode::SystemStoppedStream.into());
    assert!(stream.idle());
    stream
        .latest
        .note_stop(&SCStreamErrorCode::UserStopped.into());
    stream
        .latest
        .note_stop(&SCStreamErrorCode::SystemStoppedStream.into());
    assert!(!stream.idle());
    assert!(stream.suspend().is_none());
    assert!(stream.latest.user_stopped());
    assert_eq!(*stream.target.lock(), (0, (0, 0)));
    assert!(stream.wants.is_empty());
    for (who, fps) in [
        ("warm", 0),
        ("peek", 12),
        ("viewer", 60),
        ("web", 30),
        ("agent", 30),
    ] {
        assert_eq!(
            stream.apply_want(who, fps, (2560, 1600), false, false, now),
            WantPlan::NoOp
        );
    }
    assert_eq!(
        Stream::new().apply_want("warm", 1, thumb, false, false, now),
        WantPlan::Start
    );
}
