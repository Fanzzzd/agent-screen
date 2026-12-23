use super::coordinator::{LaunchTicket, reconcile_launch_result};
use super::reply::build_launch_reply_value;
use super::{AwayDisplay, Launched};
use crate::control::server::ControlError;
use crate::core::{DroppedLaunch, LaunchAuth};
use crate::mac::windows;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::launch::{
    FailureKind, LateWindowProbe, LateWindowRejection, LateWindowVerdict, LaunchApp,
    LaunchCoordinator, LaunchId, LaunchMode, LaunchOutcomeKind, LaunchSpec, PendingReason,
    ProcessIdentity, UserIntervention,
};
use agent_screen_model::new_window::{Follow, Next, next};
use agent_screen_model::placement::Holder;
use parking_lot::Mutex;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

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

fn safari_spec(display_id: u32, lifetime: u64) -> LaunchSpec {
    LaunchSpec {
        display_id,
        display_lifetime: lifetime,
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

    // 2. Unsupported reply keeps windowsOn and reason.
    let mut unsupported = Launched::without_window(true, "no_new_window");
    unsupported.launch_id = Some(LaunchId(8));
    unsupported.windows_on = vec![AwayDisplay {
        label: "Agent Screen 1".into(),
        holder: Holder::Unheld,
        hosted_panels_only: false,
    }];
    let reply = build_launch_reply_value(unsupported, 1.0, None, None, None);
    assert_eq!(reply["outcome"], json!("unsupported"));
    assert_eq!(reply["reason"], json!("no_new_window"));
    assert_eq!(reply["launchId"], json!(8));
    assert_eq!(reply["windowsOn"][0]["holder"], json!("unheld"));
    assert!(reply["windowsOn"][0].get("hostedPanelsOnly").is_none());

    // 3. RequestedPending with late-window correlation flag.
    let mut pending = Launched::with_outcome(
        false,
        LaunchOutcomeKind::RequestedPending,
        Some("still_starting"),
    );
    pending.launch_id = Some(LaunchId(9));
    pending.pending_late_window = true;
    let reply = build_launch_reply_value(pending, 1.0, None, None, None);
    assert_eq!(reply["outcome"], json!("requested_pending"));
    assert_eq!(reply["reason"], json!("still_starting"));
    assert_eq!(reply["pendingLateWindow"], json!(true));

    // 4. TimedOut reply.
    let mut timed_out =
        Launched::with_outcome(true, LaunchOutcomeKind::TimedOut, Some("settle_timeout"));
    timed_out.launch_id = Some(LaunchId(10));
    let reply = build_launch_reply_value(timed_out, 1.0, None, None, None);
    assert_eq!(reply["outcome"], json!("timed_out"));
    assert_eq!(reply["reason"], json!("settle_timeout"));
    assert!(reply.get("pendingLateWindow").is_none());

    // 5. UserIntervened reply surfaces explicit intervention reason.
    let mut intervened = Launched::user_intervened(false, UserIntervention::DisplayTakeover);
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
fn build_launch_reply_value_marks_hosted_panel_only_displays() {
    let mut panel_only = Launched::without_window(true, "no_new_window");
    panel_only.windows_on = vec![AwayDisplay {
        label: "Agent Screen 1".into(),
        holder: Holder::Review,
        hosted_panels_only: true,
    }];
    let reply = build_launch_reply_value(panel_only, 1.0, None, None, None);
    assert_eq!(reply["windowsOn"][0]["display"], json!("Agent Screen 1"));
    assert_eq!(reply["windowsOn"][0]["holder"], json!("review"));
    assert_eq!(reply["windowsOn"][0]["hostedPanelsOnly"], json!(true));
}

#[test]
fn dropped_launch_ticket_queues_cleanup_and_reclaims_bundle_slot_only_after_release() {
    let mut coord = LaunchCoordinator::new();
    let spec = safari_spec(7, 1);
    let id = coord.try_begin(spec.clone(), 100).unwrap();
    let dropped: Arc<Mutex<Vec<DroppedLaunch>>> = Arc::default();
    let auth = Arc::new(LaunchAuth::new(
        Instant::now(),
        Arc::new(AtomicBool::new(true)),
    ));
    {
        let mut ticket = LaunchTicket::new(id, 7, 1, Arc::clone(&dropped), auth.clone());
        ticket.set_paused_pids(vec![444]);
        // Drop without disarming (simulating mid-await cancellation).
    }

    assert!(!auth.is_valid());
    let queued: Vec<DroppedLaunch> = dropped.lock().drain(..).collect();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].id, id);
    assert_eq!(queued[0].paused_pids, vec![444]);

    // Settling the outcome alone keeps the execution slot held until release_execution_slot runs.
    coord
        .finish_failed(id, FailureKind::Cancelled, "cancelled", 200)
        .unwrap();
    assert!(coord.has_in_flight());
    assert!(coord.try_begin(spec.clone(), 205).is_err());

    coord.release_execution_slot(id);
    assert!(!coord.has_in_flight());
    let next_id = coord.try_begin(spec, 210).unwrap();
    assert_ne!(next_id, id);
    let next = Arc::new(LaunchAuth::new(
        Instant::now(),
        Arc::new(AtomicBool::new(true)),
    ));
    LaunchTicket::new(next_id, 7, 1, dropped.clone(), next.clone()).disarm();
    assert!(next.is_valid());
    assert!(dropped.lock().is_empty());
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
    coord.release_execution_slot(id);

    // Wrong display lifetime (Spare reused display id 3 with lifetime 11) is rejected.
    let reused_probe = LateWindowProbe {
        display_id: 3,
        display_lifetime: 11,
        display_live: true,
        display_takeover: false,
        pid: 888,
        live_process: None,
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

#[test]
fn reconcile_overrides_placed_window_when_intervention_or_display_end_occurred() {
    let mut coord = LaunchCoordinator::new();
    let id = coord.try_begin(safari_spec(7, 1), 100).unwrap();
    // Takeover occurred while placement or page loading was finishing.
    coord.note_user_intervened_display(7, 1, UserIntervention::DisplayTakeover, 200);

    let placed = Ok(Launched::placed(
        sample_window(99, 500),
        false,
        None,
        Some(500),
    ));
    let reconciled = reconcile_launch_result(
        &mut coord,
        id,
        true,
        true,
        250,
        ControlError::ended_for("display 7 ended", true),
        placed,
    )
    .unwrap();
    assert_eq!(reconciled.outcome, LaunchOutcomeKind::UserIntervened);
    assert_eq!(reconciled.reason, Some("user_intervened"));
    assert_eq!(
        reconciled.intervention,
        Some(UserIntervention::DisplayTakeover)
    );
    assert!(reconciled.window.is_none());
    assert!(!reconciled.pending_late_window);

    // Display ending during placement rejects an otherwise Ok(Launched::placed) reply.
    coord.release_execution_slot(id);
    let id2 = coord.try_begin(safari_spec(7, 2), 300).unwrap();
    let ended = reconcile_launch_result(
        &mut coord,
        id2,
        false,
        false,
        350,
        ControlError::ended_for("display 7 ended", true),
        Ok(Launched::placed(
            sample_window(100, 501),
            false,
            None,
            Some(501),
        )),
    );
    assert!(matches!(ended, Err(err) if err.code == "ended_current_session"));
    assert_eq!(
        coord.get(id2).unwrap().outcome_kind(),
        Some(LaunchOutcomeKind::Failed)
    );
}

#[test]
fn launch_auth_revokes_on_display_end_revocation_deadline_and_pid_reuse() {
    let live_flag = Arc::new(AtomicBool::new(true));
    let started_at = Instant::now()
        .checked_sub(Duration::from_millis(500))
        .unwrap();
    let auth = LaunchAuth::new(started_at, Arc::clone(&live_flag));
    assert!(auth.is_valid());

    // Live process identity verification rejects recycled PID / mismatched bundle.
    let bound = ProcessIdentity {
        pid: 700,
        start_time_us: Some(123_456),
        pid_version: Some(4),
        bundle_id: Some("com.apple.Safari".into()),
    };
    // Missing original ProcessIdentity fails closed.
    auth.set_process_identity(None);
    assert!(!auth.matches_live_process(Some(&bound)));
    assert!(!auth.matches_live_process(None));

    auth.set_process_identity(Some(&bound));
    assert!(auth.matches_live_process(Some(&bound)));
    assert!(!auth.matches_live_process(None));
    assert!(!auth.matches_live_process(Some(&ProcessIdentity {
        start_time_us: Some(999_999),
        ..bound.clone()
    })));
    assert!(!auth.matches_live_process(Some(&ProcessIdentity {
        bundle_id: Some("com.apple.Terminal".into()),
        ..bound
    })));

    // Deadline expiry invalidates immediately.
    auth.set_deadline_ms(Some(100));
    assert!(!auth.is_valid());
    auth.set_deadline_ms(Some(60_000));
    assert!(auth.is_valid());

    // Original display lifetime ending invalidates immediately.
    live_flag.store(false, Ordering::Release);
    assert!(!auth.is_valid());
    live_flag.store(true, Ordering::Release);
    assert!(auth.is_valid());

    // Explicit coordinator revocation (Takeover / Take Back) is sticky.
    auth.revoke();
    assert!(!auth.is_valid());
}

#[test]
fn exact_follow_policy_never_switches_to_sibling_same_pid_window() {
    let sibling = WindowTarget {
        pid: 888,
        window_id: 902,
    };
    assert_eq!(next(Follow::Exact, true, Some(sibling)), Next::Stop);
    assert_eq!(
        next(Follow::App, true, Some(sibling)),
        Next::Switch(sibling)
    );
}

#[test]
fn fallback_and_initial_placement_guard_rejects_missing_or_recycled_process_identity() {
    let live_flag = Arc::new(AtomicBool::new(true));
    let started_at = Instant::now();
    let auth = LaunchAuth::new(started_at, live_flag);
    let bound = ProcessIdentity {
        pid: 701,
        start_time_us: Some(500_000),
        pid_version: Some(11),
        bundle_id: Some("com.apple.TextEdit".into()),
    };

    // Without a captured ProcessIdentity, live-process-checked move guards fail closed.
    assert!(!auth.check_move_guard(false, false, |_| Some(bound.clone())));
    assert!(!auth.check_move_guard(false, false, |_| None));

    // Once bound, matching live incarnation passes while exited or recycled PIDs fail closed.
    auth.set_process_identity(Some(&bound));
    assert!(auth.check_move_guard(false, false, |_| Some(bound.clone())));
    assert!(!auth.check_move_guard(false, false, |_| None));
    assert!(!auth.check_move_guard(false, false, |_| {
        Some(ProcessIdentity {
            start_time_us: Some(999_999),
            ..bound.clone()
        })
    }));
    assert!(!auth.check_move_guard(false, false, |_| {
        Some(ProcessIdentity {
            pid_version: Some(12),
            ..bound.clone()
        })
    }));
    assert!(!auth.check_move_guard(false, false, |_| {
        Some(ProcessIdentity {
            bundle_id: Some("com.apple.Terminal".into()),
            ..bound.clone()
        })
    }));
    // User activity or forwarder stop also blocks even when live identity matches.
    assert!(!auth.check_move_guard(true, false, |_| Some(bound.clone())));
    assert!(!auth.check_move_guard(false, true, |_| Some(bound.clone())));
    assert!(!auth.check_move_guard(false, false, |_| {
        auth.revoke();
        Some(bound)
    }));
}
