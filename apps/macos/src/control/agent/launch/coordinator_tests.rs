use super::Launched;
use super::coordinator::{LaunchTicket, build_launch_reply_value};
use crate::core::DroppedLaunch;
use crate::mac::windows;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::launch::{
    FailureKind, LateWindowProbe, LateWindowRejection, LateWindowVerdict, LaunchApp,
    LaunchCoordinator, LaunchId, LaunchMode, LaunchOutcomeKind, LaunchSpec, PendingReason,
    UserIntervention,
};
use agent_screen_model::placement::Holder;
use parking_lot::Mutex;
use serde_json::json;
use std::sync::Arc;

fn sample_window(window_id: u32, pid: i32) -> windows::Window {
    windows::Window {
        target: WindowTarget { pid, window_id },
        app: "Safari".into(),
        title: "Home".into(),
        bounds: Rect::new(100.0, 40.0, 900.0, 700.0),
        layer: 0,
        off_display: false,
    }
}

#[test]
fn build_launch_reply_value_emits_typed_outcomes_while_preserving_legacy_fields() {
    // 1. Confirmed launched window keeps window, wasRunning, reason, pid, bundleId, appNote.
    let mut placed = Launched::placed(sample_window(42, 500), false, None, Some(500));
    placed.launch_id = Some(LaunchId(7));
    let reply = build_launch_reply_value(
        placed,
        1.0,
        Some("com.apple.Safari"),
        Some(json!({ "text": "tip" })),
        Some(500),
    );
    assert_eq!(reply["outcome"], json!("launched"));
    assert_eq!(reply["launchId"], json!(7));
    assert_eq!(reply["wasRunning"], json!(false));
    assert_eq!(reply["window"]["windowId"], json!(42));
    assert_eq!(reply["bundleId"], json!("com.apple.Safari"));
    assert_eq!(reply["appNote"]["text"], json!("tip"));
    assert_eq!(reply["pid"], json!(500));
    assert!(reply.get("pendingLateWindow").is_none());
    assert!(reply.get("intervention").is_none());

    // 2. Unsupported running app keeps reason + windowsOn alongside typed outcome.
    let mut unsup = Launched::without_window(true, "no_new_window");
    unsup.launch_id = Some(LaunchId(8));
    unsup.windows_on = vec![("Agent Screen 1".into(), Holder::Unheld)];
    let reply = build_launch_reply_value(unsup, 1.0, None, None, None);
    assert_eq!(reply["outcome"], json!("unsupported"));
    assert_eq!(reply["reason"], json!("no_new_window"));
    assert_eq!(reply["launchId"], json!(8));
    assert_eq!(reply["windowsOn"][0]["display"], json!("Agent Screen 1"));

    // 3. RequestedPending cold start surfaces pendingLateWindow.
    let mut pending = Launched::with_outcome(
        false,
        LaunchOutcomeKind::RequestedPending,
        Some("still_starting"),
    );
    pending.launch_id = Some(LaunchId(9));
    pending.pending_late_window = true;
    let reply = build_launch_reply_value(pending, 1.0, None, None, Some(501));
    assert_eq!(reply["outcome"], json!("requested_pending"));
    assert_eq!(reply["reason"], json!("still_starting"));
    assert_eq!(reply["pendingLateWindow"], json!(true));
    assert_eq!(reply["pid"], json!(501));

    // 4. TimedOut settle window reports typed timed_out.
    let mut timed =
        Launched::with_outcome(true, LaunchOutcomeKind::TimedOut, Some("settle_timeout"));
    timed.launch_id = Some(LaunchId(10));
    let reply = build_launch_reply_value(timed, 1.0, None, None, None);
    assert_eq!(reply["outcome"], json!("timed_out"));
    assert_eq!(reply["reason"], json!("settle_timeout"));

    // 5. UserIntervened surfaces both typed outcome and intervention cause.
    let mut intervened = Launched::user_intervened(true, UserIntervention::DisplayTakeover);
    intervened.launch_id = Some(LaunchId(11));
    let reply = build_launch_reply_value(intervened, 1.0, None, None, None);
    assert_eq!(reply["outcome"], json!("user_intervened"));
    assert_eq!(reply["reason"], json!("user_intervened"));
    assert_eq!(reply["intervention"], json!("display_takeover"));

    // 6. Failed reply surfaces typed failed outcome.
    let mut failed = Launched::with_outcome(false, LaunchOutcomeKind::Failed, Some("failed"));
    failed.launch_id = Some(LaunchId(12));
    let reply = build_launch_reply_value(failed, 1.0, None, None, None);
    assert_eq!(reply["outcome"], json!("failed"));
    assert_eq!(reply["launchId"], json!(12));
}

#[test]
fn dropped_launch_ticket_queues_cleanup_and_reclaims_bundle_slot() {
    let mut coord = LaunchCoordinator::new();
    let spec = LaunchSpec {
        display_id: 7,
        display_lifetime: 1,
        session_key: Some("s1".into()),
        app: LaunchApp {
            name: "Safari".into(),
            path: Some("/Applications/Safari.app".into()),
            bundle_id: Some("com.apple.Safari".into()),
            pid: None,
        },
        target: None,
        mode: LaunchMode::Pending,
        requested_args_or_env: false,
    };
    let id = coord.try_begin(spec.clone(), 100).unwrap();
    let dropped: Arc<Mutex<Vec<DroppedLaunch>>> = Arc::default();
    {
        let mut ticket = LaunchTicket::for_test(id, 1, Arc::clone(&dropped));
        ticket.set_paused_pids(vec![444]);
        // Drop without disarming (simulating mid-await cancellation).
    }

    let queued: Vec<DroppedLaunch> = dropped.lock().drain(..).collect();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].id, id);
    assert_eq!(queued[0].paused_pids, vec![444]);

    // Applying the drained cancellation releases the bundle slot for the next launch.
    coord
        .finish_failed(id, FailureKind::Cancelled, "cancelled", 200)
        .unwrap();
    assert!(!coord.has_in_flight());
    let next_id = coord.try_begin(spec, 210).unwrap();
    assert_ne!(next_id, id);
}

#[test]
fn late_window_rejects_after_user_intervention_or_lifetime_reuse() {
    let mut coord = LaunchCoordinator::new();
    let id = coord
        .try_begin(
            LaunchSpec {
                display_id: 3,
                display_lifetime: 10,
                session_key: Some("s1".into()),
                app: LaunchApp {
                    name: "WeCom".into(),
                    path: Some("/Applications/WeCom.app".into()),
                    bundle_id: Some("com.tencent.WeWorkMac".into()),
                    pid: None,
                },
                target: None,
                mode: LaunchMode::ColdStart,
                requested_args_or_env: false,
            },
            1_000,
        )
        .unwrap();
    coord
        .bind_process(id, 888, None, false, LaunchMode::ColdStart)
        .unwrap();
    coord
        .finish_pending(id, PendingReason::StillStarting, Some(31_000), None)
        .unwrap();

    // Wrong display lifetime (Spare reused display id 3 with lifetime 11) is rejected.
    let reused_probe = LateWindowProbe {
        display_id: 3,
        display_lifetime: 11,
        display_live: true,
        display_takeover: false,
        pid: 888,
        window_id: 500,
        now_ms: 5_000,
        user_acted: false,
        other_display_active: false,
        only_on_display: false,
        is_user_window: false,
        document_matches: None,
        was_pre_existing: false,
    };
    assert_eq!(
        coord.evaluate_late_window(id, &reused_probe),
        LateWindowVerdict::Reject(LateWindowRejection::LifetimeMismatch)
    );

    // User intervention during pending watch rejects even a clean matching probe.
    coord.note_user_intervened(id, UserIntervention::UserActedInApp, 6_000);
    let clean_probe = LateWindowProbe {
        display_lifetime: 10,
        now_ms: 7_000,
        ..reused_probe
    };
    assert_eq!(
        coord.evaluate_late_window(id, &clean_probe),
        LateWindowVerdict::Reject(LateWindowRejection::UserIntervened(
            UserIntervention::UserActedInApp
        ))
    );
}
