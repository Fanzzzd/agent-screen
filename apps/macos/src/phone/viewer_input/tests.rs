//! Route-neutral Viewer input tests: scroll gesture tracking and coalescing,
//! FIFO coalescing, and worker reaping.

use super::queue::{ViewerInputQueue, ViewerQueueItem, enqueue_viewer_job, viewer_queues};
use super::scroll::dispatch_scroll_with_tracking;
use super::scroll_queue::{
    PendingScroll, SWIPE_SCROLL_DEBOUNCE, SWIPE_SCROLL_MAX_DELTA, SWIPE_WHEEL_PX_SCALE,
    ScrollGesture, ScrollQueueState, coalesced_swipe_scroll,
};
use super::stop_for_phone;
use crate::phone::{DirectInput, ScrollPhase};
use agent_screen_model::phone::{PhoneInfo, PhonePlatform, PhoneRoute, ScrollDirection};
use agent_screen_model::phone_caps::WheelMode;
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};

type Sent = Vec<(u32, ScrollPhase, f64)>;

fn scroll(phase: ScrollPhase, dy: f64) -> DirectInput {
    DirectInput::Scroll {
        x: 10.0,
        y: 20.0,
        dx: 0.0,
        dy,
        phase,
    }
}

/// Dispatch `input` through the tracker, recording what it sends.
fn track(
    state: &Mutex<ScrollQueueState<u32>>,
    generation: u64,
    input: DirectInput,
    resolve: impl FnOnce() -> Result<u32, String>,
    sent: &mut Sent,
) -> Result<(), String> {
    dispatch_scroll_with_tracking(state, generation, input, resolve, |t, i| {
        if let DirectInput::Scroll { phase, dy, .. } = i {
            sent.push((t, phase, dy));
        }
        Ok(())
    })
}

/// Dispatch `input` through the tracker, which must not send it.
fn track_silent(
    state: &Mutex<ScrollQueueState<u32>>,
    generation: u64,
    input: DirectInput,
    resolve: impl FnOnce() -> Result<u32, String>,
) -> Result<(), String> {
    dispatch_scroll_with_tracking(state, generation, input, resolve, |_, _| {
        panic!("must not send")
    })
}

#[test]
fn scroll_gesture_resolves_once_per_trackpad_gesture() {
    let state: Mutex<ScrollQueueState<u32>> = Mutex::new(ScrollQueueState::default());
    let mut lookups = 0usize;
    let mut sent = Sent::new();

    let began = || {
        assert!(
            state.try_lock().is_some(),
            "resolve_live must not hold lock"
        );
        Ok(77u32)
    };
    track(&state, 0, scroll(ScrollPhase::Began, 0.0), began, &mut sent).unwrap();
    lookups += 1;
    for dy in [4.0, 6.0] {
        let again = || Err("must not re-lookup during active gesture".into());
        track(
            &state,
            0,
            scroll(ScrollPhase::Changed, dy),
            again,
            &mut sent,
        )
        .unwrap();
    }
    let again = || Err("must not re-lookup on Ended".into());
    track(&state, 0, scroll(ScrollPhase::Ended, 0.0), again, &mut sent).unwrap();
    assert_eq!(
        sent,
        vec![
            (77, ScrollPhase::Began, 0.0),
            (77, ScrollPhase::Changed, 4.0),
            (77, ScrollPhase::Changed, 6.0),
            (77, ScrollPhase::Ended, 0.0),
        ]
    );

    let err = track_silent(&state, 0, scroll(ScrollPhase::Began, 0.0), || {
        lookups += 1;
        Err("ambiguous".into())
    })
    .unwrap_err();
    assert_eq!(err, "ambiguous");
    for phase in [ScrollPhase::Changed, ScrollPhase::Ended] {
        track_silent(&state, 0, scroll(phase, 10.0), || {
            lookups += 1;
            Ok(88u32)
        })
        .unwrap();
    }
    assert_eq!(lookups, 2);
    assert!(state.lock().active.is_none());

    let discrete = || {
        lookups += 1;
        Ok(99u32)
    };
    track(
        &state,
        0,
        scroll(ScrollPhase::Changed, -12.0),
        discrete,
        &mut sent,
    )
    .unwrap();
    assert_eq!(lookups, 3);
    assert_eq!(sent.last(), Some(&(99, ScrollPhase::Changed, -12.0)));
}

#[test]
fn scroll_gesture_drops_stale_events_after_disconnect_bumps_generation() {
    let state: Mutex<ScrollQueueState<u32>> = Mutex::new(ScrollQueueState::default());
    track_silent(&state, 0, scroll(ScrollPhase::Began, 0.0), || {
        state.lock().clear_and_bump();
        Ok(55u32)
    })
    .unwrap();
    assert!(state.lock().active.is_none());
    let gen1 = state.lock().generation;
    let mut sent = Sent::new();
    track(
        &state,
        gen1,
        scroll(ScrollPhase::Began, 0.0),
        || Ok(66u32),
        &mut sent,
    )
    .unwrap();
    track_silent(&state, 0, scroll(ScrollPhase::Changed, 5.0), || {
        panic!("stale Changed must not resolve")
    })
    .unwrap();
    track_silent(&state, 0, scroll(ScrollPhase::Ended, 0.0), || {
        panic!("stale Ended must not resolve")
    })
    .unwrap();
    assert_eq!(state.lock().active, Some(ScrollGesture::Active(66)));

    let gen_before_fail = state.lock().generation;
    state.lock().active = None;
    for phase in [ScrollPhase::Changed, ScrollPhase::None] {
        let g_now = state.lock().generation;
        track_silent(&state, g_now, scroll(phase, -4.0), || {
            state.lock().clear_and_bump();
            Err("stale lookup failure after disconnect".into())
        })
        .unwrap();
    }
    assert!(state.lock().generation > gen_before_fail);
}

#[test]
#[expect(
    clippy::float_cmp,
    reason = "exact pixel coordinates and input deltas are part of this test"
)]
fn live_scroll_queue_coalesces_backlog() {
    let info = PhoneInfo {
        id: "ios-sim:udid-1".into(),
        platform: PhonePlatform::IosSimulator,
        route: PhoneRoute::IosSimulator,
        name: "iPhone 16 (Simulator)".into(),
        serial: "udid-1".into(),
        os_version: Some("iOS 18.2".into()),
        screen_size: (1179, 2556),
        available: true,
        status_note: None,
        is_physical: false,
    };
    let mk = |phase: ScrollPhase, dx: f64, dy: f64| PendingScroll {
        info: info.clone(),
        x: 10.0,
        y: 20.0,
        dx,
        dy,
        phase,
        on_done: None,
    };
    let mut q: ScrollQueueState<u32> = ScrollQueueState::default();
    q.push(mk(ScrollPhase::Began, 0.0, 0.0), WheelMode::Live);
    q.push(mk(ScrollPhase::Changed, 1.0, -5.0), WheelMode::Live);
    q.push(mk(ScrollPhase::Changed, 2.0, -7.0), WheelMode::Live);
    q.push(mk(ScrollPhase::Changed, 3.0, -8.0), WheelMode::Live);
    q.push(mk(ScrollPhase::Ended, 0.0, 0.0), WheelMode::Live);
    assert_eq!(q.items.len(), 3);
    assert_eq!(q.items[0].phase, ScrollPhase::Began);
    assert_eq!(q.items[1].phase, ScrollPhase::Changed);
    assert_eq!((q.items[1].dx, q.items[1].dy), (6.0, -20.0));
    assert_eq!(q.items[2].phase, ScrollPhase::Ended);

    q.push(mk(ScrollPhase::Began, 0.0, 0.0), WheelMode::Live);
    assert_eq!(q.items.len(), 1);
    assert_eq!(q.items[0].phase, ScrollPhase::Began);

    let _started = q.items.pop_front().unwrap();
    q.push(mk(ScrollPhase::Changed, 0.0, -4.0), WheelMode::Live);
    q.push(mk(ScrollPhase::Ended, 0.0, 0.0), WheelMode::Live);
    q.push(mk(ScrollPhase::Began, 0.0, 0.0), WheelMode::Live);
    assert_eq!(q.items.len(), 2);
    assert_eq!(q.items[0].phase, ScrollPhase::Ended);
    assert_eq!(q.items[1].phase, ScrollPhase::Began);

    q.push(mk(ScrollPhase::Changed, 0.0, -3.0), WheelMode::Live);
    q.push(mk(ScrollPhase::Ended, 0.0, 0.0), WheelMode::Live);
    assert_eq!(q.items.len(), 4);
    q.push(mk(ScrollPhase::Changed, 0.0, -9.0), WheelMode::Live);
    assert_eq!(q.items.len(), 2);
    assert_eq!(q.items[0].phase, ScrollPhase::Ended);
    assert_eq!(q.items[1].phase, ScrollPhase::Changed);
    assert_eq!(q.items[1].dy, -9.0);
}

#[test]
fn viewer_input_queue_coalesces_drags_and_types_while_preserving_down_and_up() {
    let info = PhoneInfo {
        id: "ios-usb:udid-1".into(),
        platform: PhonePlatform::IosUsb,
        route: PhoneRoute::IosWda,
        name: "iPhone".into(),
        serial: "udid-1".into(),
        os_version: None,
        screen_size: (1179, 2556),
        available: true,
        status_note: None,
        is_physical: true,
    };
    let mut q = ViewerInputQueue::default();
    q.push_job(Box::new(|| {}));
    q.push_drag(info.clone(), 10.0, 20.0, None);
    q.push_drag(info.clone(), 15.0, 30.0, None);
    q.push_drag(info.clone(), 25.0, 45.0, None);
    q.push_job(Box::new(|| {}));
    assert_eq!(q.items.len(), 3);
    assert!(matches!(q.pop_front(), Some(ViewerQueueItem::Job(_))));
    match q.pop_front() {
        Some(ViewerQueueItem::Drag { x, y, .. }) => assert_eq!((x, y), (25.0, 45.0)),
        _ => panic!("expected coalesced Drag"),
    }
    assert!(matches!(q.pop_front(), Some(ViewerQueueItem::Job(_))));

    q.push_type(info.clone(), "h".into(), false, None);
    q.push_type(info.clone(), "i".into(), false, None);
    q.push_type(info.clone(), "!".into(), false, None);
    q.push_type(info, "?".into(), true, None);
    assert_eq!(q.items.len(), 2);
    match q.pop_front() {
        Some(ViewerQueueItem::Type {
            text, screenshot, ..
        }) => {
            assert_eq!(text, "hi!");
            assert!(!screenshot);
        }
        _ => panic!("expected batched Type"),
    }
    match q.pop_front() {
        Some(ViewerQueueItem::Type {
            text, screenshot, ..
        }) => {
            assert_eq!(text, "?");
            assert!(screenshot);
        }
        _ => panic!("expected screenshot Type"),
    }
}

#[test]
fn coalesced_swipe_scroll_maps_accumulated_deltas_to_direction_and_clamped_amount() {
    assert_eq!(coalesced_swipe_scroll(0.1, -0.2), None);
    assert_eq!(
        coalesced_swipe_scroll(0.0, -2.6),
        Some((ScrollDirection::Down, 3))
    );
    assert_eq!(
        coalesced_swipe_scroll(0.0, 0.4),
        Some((ScrollDirection::Up, 1))
    );
    assert_eq!(
        coalesced_swipe_scroll(0.0, -45.0),
        Some((ScrollDirection::Down, 6))
    );
    assert_eq!(
        coalesced_swipe_scroll(-4.2, 1.0),
        Some((ScrollDirection::Right, 4))
    );
    assert_eq!(
        coalesced_swipe_scroll(3.8, -0.5),
        Some((ScrollDirection::Left, 4))
    );
}

#[test]
#[expect(
    clippy::float_cmp,
    reason = "exact pixel coordinates and input deltas are part of this test"
)]
fn swipe_scroll_queue_scales_pixels_debounces_caps_reverses_and_drops_post_ended_momentum() {
    let info = PhoneInfo {
        id: "ios-usb:udid-scroll".into(),
        platform: PhonePlatform::IosUsb,
        route: PhoneRoute::IosWda,
        name: "iPhone".into(),
        serial: "udid-scroll".into(),
        os_version: None,
        screen_size: (1179, 2556),
        available: true,
        status_note: None,
        is_physical: true,
    };
    // Raw pixel inputs (scaled by SWIPE_WHEEL_PX_SCALE = 18.0 inside push_swipe).
    let mk_scaled = |phase: ScrollPhase, dx_units: f64, dy_units: f64| PendingScroll {
        info: info.clone(),
        x: 500.0,
        y: 1200.0,
        dx: dx_units * SWIPE_WHEEL_PX_SCALE,
        dy: dy_units * SWIPE_WHEEL_PX_SCALE,
        phase,
        on_done: None,
    };

    let mut q: ScrollQueueState<u32> = ScrollQueueState::default();
    let t0 = Instant::now();

    // Sub-threshold Changed pixel jitter (< 0.15 * 18 = 2.7 px) is dropped.
    q.push_at(
        mk_scaled(ScrollPhase::Changed, 0.05, -0.10),
        WheelMode::Swipe,
        t0,
    );
    assert!(q.items.is_empty());

    // 1. Began + rapid Changed ticks coalesce into ONE capped burst with 40ms debounce.
    q.push_at(
        mk_scaled(ScrollPhase::Began, 0.0, -0.5),
        WheelMode::Swipe,
        t0,
    );
    assert_eq!(q.items.len(), 1);
    assert_eq!(q.swipe_debounce_until, Some(t0 + SWIPE_SCROLL_DEBOUNCE));
    q.push_at(
        mk_scaled(ScrollPhase::Changed, 0.0, -4.0),
        WheelMode::Swipe,
        t0 + Duration::from_millis(10),
    );
    q.push_at(
        mk_scaled(ScrollPhase::Changed, 0.0, -10.0),
        WheelMode::Swipe,
        t0 + Duration::from_millis(20),
    );
    assert_eq!(q.items.len(), 1);
    assert_eq!(q.items[0].dy, -SWIPE_SCROLL_MAX_DELTA);
    assert_eq!(q.swipe_debounce_until, Some(t0 + SWIPE_SCROLL_DEBOUNCE));

    // 2. Reversing scroll direction replaces stale queued delta instead of dragging old momentum.
    q.push_at(
        mk_scaled(ScrollPhase::Changed, 0.0, 2.0),
        WheelMode::Swipe,
        t0 + Duration::from_millis(25),
    );
    assert_eq!(q.items.len(), 1);
    assert_eq!(q.items[0].dy, 2.0);

    // 3. Ended flushes debounce immediately and suppresses post-Ended macOS momentum ticks.
    let t_end = t0 + Duration::from_millis(30);
    q.push_at(
        mk_scaled(ScrollPhase::Ended, 0.0, 0.0),
        WheelMode::Swipe,
        t_end,
    );
    assert_eq!(q.items.len(), 1);
    assert_eq!(q.swipe_debounce_until, None);
    let flushed = q.items.pop_front().unwrap();
    assert_eq!(flushed.dy, 2.0);

    // Momentum ticks within cooldown are ignored.
    q.push_at(
        mk_scaled(ScrollPhase::Changed, 0.0, 3.0),
        WheelMode::Swipe,
        t_end + Duration::from_millis(100),
    );
    assert!(q.items.is_empty());

    // A fresh Began immediately cancels momentum cooldown and starts a new burst.
    let t_new = t_end + Duration::from_millis(120);
    q.push_at(
        mk_scaled(ScrollPhase::Began, 0.0, 0.0),
        WheelMode::Swipe,
        t_new,
    );
    assert!(q.items.is_empty());
    q.push_at(
        mk_scaled(ScrollPhase::Changed, 0.0, -2.5),
        WheelMode::Swipe,
        t_new + Duration::from_millis(5),
    );
    assert_eq!(q.items.len(), 1);
    assert_eq!(q.items[0].dy, -2.5);

    // 4. Clearing drops queued scrolls and bumps generation.
    let gen_before = q.generation;
    q.clear_and_bump();
    assert!(q.items.is_empty());
    assert_eq!(q.swipe_debounce_until, None);
    assert!(q.generation > gen_before);
}

#[test]
fn stop_for_phone_reaps_worker_threads_cleanly() {
    let pid = format!("test-reap-worker-{}", std::process::id());
    let (tx, rx) = std::sync::mpsc::channel();
    enqueue_viewer_job(&pid, move || {
        tx.send(()).expect("test receiver alive");
    });
    rx.recv_timeout(Duration::from_secs(2)).unwrap();

    let weak = {
        let map = viewer_queues();
        Arc::downgrade(map.get(&pid).expect("worker registered"))
    };
    stop_for_phone(&pid);
    assert!(!viewer_queues().contains_key(&pid));

    let deadline = Instant::now() + Duration::from_secs(2);
    while weak.strong_count() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        weak.strong_count(),
        0,
        "worker thread must exit and drop its Arc after stop_for_phone"
    );
}
