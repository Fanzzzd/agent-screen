//! Focused regression tests for Launch Coordinator ownership, ADR 0007
//! document matching, execution-slot isolation, PID-reuse protection,
//! hidden-recovery confirmation, and Linux post-scan outcome resolution.

use super::*;
use crate::new_window::Owner;

fn spec(display_id: DisplayId, lifetime: u64, name: &str, path: &str) -> LaunchSpec {
    LaunchSpec {
        display_id,
        display_lifetime: lifetime,
        session_key: Some(format!("s-{display_id}")),
        app: LaunchApp {
            name: name.into(),
            path: Some(path.into()),
            bundle_id: None,
            pid: None,
        },
        target: None,
        mode: LaunchMode::Pending,
        requested_args_or_env: false,
    }
}

fn identity(pid: i32, start_time_us: u64, pid_version: u32, bundle_id: &str) -> ProcessIdentity {
    ProcessIdentity {
        pid,
        start_time_us: Some(start_time_us),
        pid_version: Some(pid_version),
        bundle_id: Some(bundle_id.into()),
    }
}

fn probe(
    display_id: DisplayId,
    lifetime: u64,
    pid: i32,
    window_id: u32,
    now_ms: u64,
) -> LateWindowProbe {
    LateWindowProbe {
        display_id,
        display_lifetime: lifetime,
        display_live: true,
        display_takeover: false,
        pid,
        live_process: None,
        window_id,
        now_ms,
        user_acted: false,
        other_display_active: false,
        only_on_display: false,
        is_user_window: false,
        document_matches: None,
        was_pre_existing: false,
    }
}

#[test]
fn matching_document_still_rejects_concurrent_user_or_other_display_activity() {
    let mut coord = LaunchCoordinator::new();
    let id = coord
        .try_begin(
            spec(5, 2, "TextEdit", "/System/Applications/TextEdit.app"),
            1_000,
        )
        .unwrap();
    coord
        .bind_process(id, 600, None, true, LaunchMode::RunningApp)
        .unwrap();
    coord
        .bind_process_identity(id, identity(600, 10_000_000, 1, "com.apple.TextEdit"))
        .unwrap();
    coord
        .bind_document(id, Some("/tmp/shared.txt".into()))
        .unwrap();
    coord
        .finish_pending(id, PendingReason::StillOpening, Some(31_000), Some(1))
        .unwrap();
    coord.release_execution_slot(id);

    // Document matches, but the user acted in the app -> ADR 0007 rejects it.
    let mut user_opened = probe(5, 2, 600, 44, 5_000);
    user_opened.live_process = Some(identity(600, 10_000_000, 1, "com.apple.TextEdit"));
    user_opened.document_matches = Some(true);
    user_opened.user_acted = true;
    assert_eq!(
        coord.evaluate_late_window(id, &user_opened),
        LateWindowVerdict::Reject(LateWindowRejection::Adr0007OwnerNotAgent(Owner::Unknown))
    );

    // Document matches, but another Agent Display is active -> ADR 0007 rejects it.
    let mut other_display = probe(5, 2, 600, 44, 5_000);
    other_display.live_process = Some(identity(600, 10_000_000, 1, "com.apple.TextEdit"));
    other_display.document_matches = Some(true);
    other_display.other_display_active = true;
    assert_eq!(
        coord.evaluate_late_window(id, &other_display),
        LateWindowVerdict::Reject(LateWindowRejection::Adr0007OwnerNotAgent(Owner::Unknown))
    );

    // Document matches with clean ADR 0007 ownership -> accepted.
    let mut clean = probe(5, 2, 600, 44, 5_000);
    clean.live_process = Some(identity(600, 10_000_000, 1, "com.apple.TextEdit"));
    clean.document_matches = Some(true);
    assert!(matches!(
        coord.evaluate_late_window(id, &clean),
        LateWindowVerdict::Accept { launch_id, .. } if launch_id == id
    ));
}

#[test]
fn bundle_slot_stays_held_after_intervention_until_execution_finishes() {
    let mut coord = LaunchCoordinator::new();
    let id1 = coord
        .try_begin(spec(7, 1, "Safari", "/Applications/Safari.app"), 100)
        .unwrap();

    // Asynchronous Takeover settles the outcome to UserIntervened,
    // but the original async launch has not released its execution slot yet.
    assert_eq!(
        coord.note_user_intervened_display(7, 1, UserIntervention::DisplayTakeover, 200),
        1
    );
    assert_eq!(
        coord.get(id1).unwrap().outcome_kind(),
        Some(LaunchOutcomeKind::UserIntervened)
    );
    assert!(coord.is_executing(id1));
    assert!(coord.has_in_flight());
    assert!(coord.has_in_flight_for_path("/Applications/Safari.app"));

    // A second launch of the same bundle is serialized until id1 finishes unwinding.
    assert_eq!(
        coord.try_begin(spec(8, 2, "Safari", "/Applications/Safari.app"), 250),
        Err(BeginError::SlotBusy {
            holder: id1,
            display_id: 7,
        })
    );

    // Resetting for SharedRetry after intervention is rejected at the domain layer.
    assert_eq!(
        coord.reset_for_shared_retry(id1),
        Err(LaunchTransitionError::AlreadyTerminal {
            id: id1,
            current: LaunchOutcomeKind::UserIntervened,
        })
    );

    // Once the LaunchTicket finishes/drops, the bundle slot becomes available.
    coord.release_execution_slot(id1);
    assert!(!coord.is_executing(id1));
    assert!(!coord.has_in_flight());
    assert!(!coord.has_in_flight_for_path("/Applications/Safari.app"));
    let id2 = coord
        .try_begin(spec(8, 2, "Safari", "/Applications/Safari.app"), 300)
        .unwrap();
    assert_ne!(id1, id2);
}

#[test]
fn pid_reuse_or_mismatched_live_process_identity_is_rejected() {
    let mut coord = LaunchCoordinator::new();
    let id = coord
        .try_begin(spec(3, 1, "WeCom", "/Applications/WeCom.app"), 1_000)
        .unwrap();
    coord
        .bind_process(
            id,
            888,
            Some("com.tencent.WeWorkMac".into()),
            false,
            LaunchMode::ColdStart,
        )
        .unwrap();
    coord
        .bind_process_identity(id, identity(888, 10_000_000, 7, "com.tencent.WeWorkMac"))
        .unwrap();
    coord
        .finish_pending(id, PendingReason::StillStarting, Some(31_000), None)
        .unwrap();
    coord.release_execution_slot(id);

    // Missing live process (exited) fails closed.
    let exited = probe(3, 1, 888, 500, 5_000);
    assert_eq!(
        coord.evaluate_late_window(id, &exited),
        LateWindowVerdict::Reject(LateWindowRejection::ProcessExited)
    );

    // Recycled PID with different start time is rejected.
    let mut recycled_time = probe(3, 1, 888, 500, 5_000);
    recycled_time.live_process = Some(identity(888, 99_999_999, 7, "com.tencent.WeWorkMac"));
    assert_eq!(
        coord.evaluate_late_window(id, &recycled_time),
        LateWindowVerdict::Reject(LateWindowRejection::ProcessIdentityMismatch)
    );

    // Recycled PID with different pid_version is rejected.
    let mut recycled_ver = probe(3, 1, 888, 500, 5_000);
    recycled_ver.live_process = Some(identity(888, 10_000_000, 8, "com.tencent.WeWorkMac"));
    assert_eq!(
        coord.evaluate_late_window(id, &recycled_ver),
        LateWindowVerdict::Reject(LateWindowRejection::ProcessIdentityMismatch)
    );

    // Recycled PID belonging to another bundle is rejected.
    let mut wrong_bundle = probe(3, 1, 888, 500, 5_000);
    wrong_bundle.live_process = Some(identity(888, 10_000_000, 7, "com.apple.Terminal"));
    assert_eq!(
        coord.evaluate_late_window(id, &wrong_bundle),
        LateWindowVerdict::Reject(LateWindowRejection::ProcessIdentityMismatch)
    );

    // Exact matching live process identity is accepted.
    let mut exact = probe(3, 1, 888, 500, 5_000);
    exact.live_process = Some(identity(888, 10_000_000, 7, "com.tencent.WeWorkMac"));
    assert!(matches!(
        coord.evaluate_late_window(id, &exact),
        LateWindowVerdict::Accept { launch_id, .. } if launch_id == id
    ));
}

#[test]
fn confirmed_hidden_recovery_cannot_be_overwritten_by_late_expiry() {
    let mut coord = LaunchCoordinator::new();
    let id = coord
        .try_begin(spec(4, 1, "WeCom", "/Applications/WeCom.app"), 1_000)
        .unwrap();
    coord
        .bind_process(id, 420, None, false, LaunchMode::ColdStart)
        .unwrap();
    coord
        .bind_process_identity(id, identity(420, 20_000_000, 2, "com.tencent.WeWorkMac"))
        .unwrap();
    coord
        .finish_pending(id, PendingReason::StillStarting, Some(31_000), None)
        .unwrap();
    coord.release_execution_slot(id);

    // Hidden recovery extends deadline for its grace placement and confirms placed window.
    coord.extend_late_window_deadline(id, 33_500).unwrap();
    let mut recovery_probe = probe(4, 1, 420, 701, 31_200);
    recovery_probe.live_process = Some(identity(420, 20_000_000, 2, "com.tencent.WeWorkMac"));
    assert!(matches!(
        coord.evaluate_late_window(id, &recovery_probe),
        LateWindowVerdict::Accept { launch_id, .. } if launch_id == id
    ));
    coord.confirm_late_window(id, 701, 31_250).unwrap();
    assert_eq!(
        coord.get(id).unwrap().outcome(),
        Some(&LaunchOutcome::Launched {
            kind: LaunchedKind::NewWindow,
            window_id: Some(701),
            pid: Some(420),
            late_adopted: true,
        })
    );

    // Subsequent expire_pending_request returns false and preserves Launched.
    assert!(!coord.expire_pending_request(id, 35_000));
    assert_eq!(
        coord.get(id).unwrap().outcome_kind(),
        Some(LaunchOutcomeKind::Launched)
    );
}

#[test]
fn polled_launch_recheck_rejects_mapped_window_on_takeover_or_display_closure() {
    assert_eq!(
        resolve_polled_launch(true, false, false),
        (LaunchOutcomeKind::Launched, None, None)
    );
    assert_eq!(
        resolve_polled_launch(false, false, false),
        (
            LaunchOutcomeKind::RequestedPending,
            Some("still_starting"),
            None
        )
    );
    // Takeover arriving during the async scan overrides a mapped window.
    assert_eq!(
        resolve_polled_launch(true, false, true),
        (
            LaunchOutcomeKind::UserIntervened,
            Some("user_intervened"),
            Some(UserIntervention::DisplayTakeover),
        )
    );
    // Display closure takes highest precedence even if a window mapped or Takeover is set.
    assert_eq!(
        resolve_polled_launch(true, true, false),
        (LaunchOutcomeKind::Failed, Some("failed"), None)
    );
    assert_eq!(
        resolve_polled_launch(true, true, true),
        (LaunchOutcomeKind::Failed, Some("failed"), None)
    );
}

#[test]
fn settled_requests_with_live_late_watches_are_never_evicted_before_expiry() {
    let mut coord = LaunchCoordinator::new();
    let cold_id = coord
        .try_begin(spec(1, 1, "WeCom", "/Applications/WeCom.app"), 1_000)
        .unwrap();
    coord
        .bind_process(cold_id, 555, None, false, LaunchMode::ColdStart)
        .unwrap();
    coord
        .bind_process_identity(
            cold_id,
            identity(555, 30_000_000, 3, "com.tencent.WeWorkMac"),
        )
        .unwrap();
    coord
        .finish_launched(
            cold_id,
            LaunchedKind::NewWindow,
            Some(100),
            Some(555),
            Some(31_000),
            1_200,
        )
        .unwrap();
    coord.release_execution_slot(cold_id);

    // Churn far more than KEEP finished launches while cold_id's 30s watch is live.
    for i in 0..(KEEP * 2) {
        let now = 2_000 + i as u64;
        let path = format!("/Applications/Churn{i}.app");
        let id = coord.try_begin(spec(2, 1, "Churn", &path), now).unwrap();
        coord
            .finish_launched(id, LaunchedKind::NewWindow, Some(1), Some(2), None, now + 1)
            .unwrap();
        coord.release_execution_slot(id);
    }

    // cold_id MUST still be retained and eligible for a late main window!
    assert!(
        coord.get(cold_id).is_some(),
        "settled cold-start request with live late watch must never be evicted"
    );
    let mut late_probe = probe(1, 1, 555, 101, 5_000);
    late_probe.live_process = Some(identity(555, 30_000_000, 3, "com.tencent.WeWorkMac"));
    assert!(matches!(
        coord.evaluate_late_window(cold_id, &late_probe),
        LateWindowVerdict::Accept { launch_id, .. } if launch_id == cold_id
    ));

    // Once its deadline has passed, the next settled churn trims it down to KEEP.
    let after_expiry = coord
        .try_begin(spec(2, 1, "After", "/Applications/After.app"), 40_000)
        .unwrap();
    coord
        .finish_launched(
            after_expiry,
            LaunchedKind::NewWindow,
            Some(2),
            Some(3),
            None,
            40_001,
        )
        .unwrap();
    coord.release_execution_slot(after_expiry);
    assert!(coord.get(cold_id).is_none());
    assert_eq!(coord.settled_len(), KEEP);
}

#[test]
fn missing_original_process_identity_fails_closed_for_late_placement() {
    let mut coord = LaunchCoordinator::new();
    let id = coord
        .try_begin(spec(6, 1, "WeCom", "/Applications/WeCom.app"), 1_000)
        .unwrap();
    // Simulate failed initial OS process identity capture: PID bound, but no ProcessIdentity.
    coord
        .bind_process(
            id,
            777,
            Some("com.tencent.WeWorkMac".into()),
            false,
            LaunchMode::ColdStart,
        )
        .unwrap();
    coord
        .finish_pending(id, PendingReason::StillStarting, Some(31_000), None)
        .unwrap();
    coord.release_execution_slot(id);

    // Even with a valid live_process matching PID and bundle, missing original
    // ProcessIdentity must fail closed (never falling back to PID-only matching).
    let mut with_live = probe(6, 1, 777, 510, 5_000);
    with_live.live_process = Some(identity(777, 40_000_000, 9, "com.tencent.WeWorkMac"));
    assert_eq!(
        coord.evaluate_late_window(id, &with_live),
        LateWindowVerdict::Reject(LateWindowRejection::ProcessIdentityUnavailable)
    );

    // Missing live_process also fails closed.
    let without_live = probe(6, 1, 777, 510, 5_000);
    assert_eq!(
        coord.evaluate_late_window(id, &without_live),
        LateWindowVerdict::Reject(LateWindowRejection::ProcessIdentityUnavailable)
    );

    // A bound identity lacking any kernel incarnation discriminator also fails closed.
    let no_disc = coord
        .try_begin(spec(6, 1, "Notes", "/System/Applications/Notes.app"), 2_000)
        .unwrap();
    coord
        .bind_process(
            no_disc,
            778,
            Some("com.apple.Notes".into()),
            false,
            LaunchMode::ColdStart,
        )
        .unwrap();
    let weak = ProcessIdentity {
        pid: 778,
        start_time_us: None,
        pid_version: None,
        bundle_id: Some("com.apple.Notes".into()),
    };
    coord.bind_process_identity(no_disc, weak.clone()).unwrap();
    coord
        .finish_pending(no_disc, PendingReason::StillStarting, Some(32_000), None)
        .unwrap();
    coord.release_execution_slot(no_disc);
    let mut weak_probe = probe(6, 1, 778, 511, 5_000);
    weak_probe.live_process = Some(weak);
    assert_eq!(
        coord.evaluate_late_window(no_disc, &weak_probe),
        LateWindowVerdict::Reject(LateWindowRejection::ProcessIdentityMismatch)
    );
}

#[test]
fn mismatched_process_rebinding_is_rejected_without_overwriting_identity() {
    let mut coord = LaunchCoordinator::new();
    let id = coord
        .try_begin(
            spec(3, 1, "TextEdit", "/System/Applications/TextEdit.app"),
            1_000,
        )
        .unwrap();
    let orig = identity(500, 10_000_000, 4, "com.apple.TextEdit");
    coord
        .bind_process_checked(
            id,
            500,
            Some("com.apple.TextEdit".into()),
            Some(orig.clone()),
            true,
            LaunchMode::RunningApp,
        )
        .unwrap();

    // Same incarnation rebinding succeeds and preserves the original identity.
    coord
        .bind_process_checked(
            id,
            500,
            Some("com.apple.TextEdit".into()),
            Some(orig.clone()),
            true,
            LaunchMode::RunningApp,
        )
        .unwrap();
    assert_eq!(
        coord.get(id).unwrap().process_identity.as_ref(),
        Some(&orig)
    );

    // Different PID is rejected without overwriting.
    let diff_pid = identity(501, 10_000_000, 4, "com.apple.TextEdit");
    assert_eq!(
        coord.bind_process_checked(
            id,
            501,
            Some("com.apple.TextEdit".into()),
            Some(diff_pid.clone()),
            true,
            LaunchMode::RunningApp,
        ),
        Err(LaunchTransitionError::ProcessRebindMismatch { id })
    );
    assert_eq!(
        coord.bind_process_identity(id, diff_pid),
        Err(LaunchTransitionError::ProcessRebindMismatch { id })
    );

    // Same PID with different kernel start_time_us or pid_version (restarted/recycled app) is rejected.
    let restarted = identity(500, 99_999_999, 4, "com.apple.TextEdit");
    assert_eq!(
        coord.bind_process_checked(
            id,
            500,
            Some("com.apple.TextEdit".into()),
            Some(restarted.clone()),
            true,
            LaunchMode::RunningApp,
        ),
        Err(LaunchTransitionError::ProcessRebindMismatch { id })
    );
    assert_eq!(
        coord.bind_process_identity(id, restarted),
        Err(LaunchTransitionError::ProcessRebindMismatch { id })
    );

    let new_ver = identity(500, 10_000_000, 5, "com.apple.TextEdit");
    assert_eq!(
        coord.bind_process_identity(id, new_ver),
        Err(LaunchTransitionError::ProcessRebindMismatch { id })
    );

    // Different bundle ID is rejected without overwriting.
    let wrong_bundle = identity(500, 10_000_000, 4, "com.apple.Terminal");
    assert_eq!(
        coord.bind_process_checked(
            id,
            500,
            Some("com.apple.Terminal".into()),
            Some(wrong_bundle.clone()),
            true,
            LaunchMode::RunningApp,
        ),
        Err(LaunchTransitionError::ProcessRebindMismatch { id })
    );
    assert_eq!(
        coord.bind_process_identity(id, wrong_bundle),
        Err(LaunchTransitionError::ProcessRebindMismatch { id })
    );

    // Missing live identity on rebind is also rejected without clearing the original identity.
    assert_eq!(
        coord.bind_process_checked(
            id,
            500,
            Some("com.apple.TextEdit".into()),
            None,
            true,
            LaunchMode::RunningApp,
        ),
        Err(LaunchTransitionError::ProcessRebindMismatch { id })
    );

    // Original PID, bundle, and ProcessIdentity remain intact after all rejected attempts.
    let req = coord.get(id).unwrap();
    assert_eq!(req.app.pid, Some(500));
    assert_eq!(req.app.bundle_id.as_deref(), Some("com.apple.TextEdit"));
    assert_eq!(req.process_identity.as_ref(), Some(&orig));
}

#[test]
fn failed_initial_identity_cannot_backfill_while_shared_retry_reset_allows_rebind() {
    let mut coord = LaunchCoordinator::new();
    let id = coord
        .try_begin(
            spec(3, 1, "TextEdit", "/System/Applications/TextEdit.app"),
            1_000,
        )
        .unwrap();
    let orig = identity(500, 10_000_000, 4, "com.apple.TextEdit");
    coord
        .bind_process_checked(
            id,
            500,
            Some("com.apple.TextEdit".into()),
            Some(orig),
            true,
            LaunchMode::RunningApp,
        )
        .unwrap();

    // Initial failed identity capture cannot be backfilled by a later rebinding.
    let missing = coord
        .try_begin(spec(4, 1, "Notes", "/System/Applications/Notes.app"), 2_000)
        .unwrap();
    coord
        .bind_process_checked(
            missing,
            600,
            Some("com.apple.Notes".into()),
            None,
            true,
            LaunchMode::RunningApp,
        )
        .unwrap();
    assert_eq!(
        coord.bind_process_checked(
            missing,
            600,
            Some("com.apple.Notes".into()),
            Some(identity(600, 20_000_000, 1, "com.apple.Notes")),
            true,
            LaunchMode::RunningApp,
        ),
        Err(LaunchTransitionError::ProcessRebindMismatch { id: missing })
    );
    assert!(coord.get(missing).unwrap().process_identity.is_none());

    // After explicit reset_for_shared_retry, binding a new process incarnation is permitted.
    coord.reset_for_shared_retry(id).unwrap();
    let shared_proc = identity(800, 30_000_000, 2, "com.apple.TextEdit");
    coord
        .bind_process_checked(
            id,
            800,
            Some("com.apple.TextEdit".into()),
            Some(shared_proc.clone()),
            true,
            LaunchMode::RunningApp,
        )
        .unwrap();
    assert_eq!(
        coord.get(id).unwrap().process_identity.as_ref(),
        Some(&shared_proc)
    );
}

/// Launch app `pid` cold on `(display, lifetime)`, answered with window 1,
/// its late windows awaited until 30 s.
fn cold_started(c: &mut LaunchCoordinator, at: (DisplayId, u64), pid: i32, name: &str) -> LaunchId {
    let id = c
        .try_begin(spec(at.0, at.1, name, &format!("/A/{name}.app")), 0)
        .unwrap();
    c.bind_process_checked(
        id,
        pid,
        Some("a.b".into()),
        Some(identity(pid, 9, 1, "a.b")),
        false,
        LaunchMode::ColdStart,
    )
    .unwrap();
    c.finish_launched(
        id,
        LaunchedKind::NewWindow,
        Some(1),
        Some(pid),
        Some(30_000),
        1000,
    )
    .unwrap();
    id
}

#[test]
fn a_cold_start_is_watched_on_the_display_its_app_went_on_to() {
    let mut c = LaunchCoordinator::default();
    let late = |display, lifetime, now_ms| LateWindowProbe {
        live_process: Some(identity(500, 9, 1, "a.b")),
        ..probe(display, lifetime, 500, 2, now_ms)
    };
    let id = cold_started(&mut c, (7, 70), 500, "Moves");
    let other = cold_started(&mut c, (7, 70), 600, "Stays");
    assert_eq!(c.hand_on_cold_starts(500, (7, 70), (8, 80)), [id]);
    assert!(matches!(
        c.evaluate_late_window(id, &late(8, 80, 29_000)),
        LateWindowVerdict::Accept { display_id: 8, .. }
    ));
    assert_eq!(
        c.evaluate_late_window(id, &late(7, 70, 2000)),
        LateWindowVerdict::Reject(LateWindowRejection::LifetimeMismatch),
        "nothing goes back to the first display"
    );
    assert!(matches!(
        c.evaluate_late_window(id, &late(8, 80, 30_001)),
        LateWindowVerdict::Reject(_)
    ));
    // The first display's end is nothing to it now; the second's ends it.
    c.note_display_ended(7, 70, 3000);
    assert!(!c.get(id).unwrap().is_late_window_revoked());
    assert!(c.get(other).unwrap().is_late_window_revoked());
    c.note_display_ended(8, 80, 4000);
    assert!(c.get(id).unwrap().is_late_window_revoked());
    assert!(c.hand_on_cold_starts(500, (8, 80), (9, 90)).is_empty());
}

#[test]
fn only_a_live_cold_start_of_the_app_goes_on() {
    let mut c = LaunchCoordinator::default();
    let in_flight = c.try_begin(spec(7, 70, "A", "/A/A.app"), 0).unwrap();
    c.bind_process(in_flight, 500, None, false, LaunchMode::ColdStart)
        .unwrap();
    let running = c.try_begin(spec(7, 70, "B", "/A/B.app"), 0).unwrap();
    c.bind_process(running, 500, None, true, LaunchMode::RunningApp)
        .unwrap();
    let done = Some(1);
    c.finish_launched(running, LaunchedKind::NewWindow, done, Some(500), None, 1)
        .unwrap();
    // An earlier life of the display.
    let earlier = cold_started(&mut c, (7, 69), 500, "C");
    assert!(c.hand_on_cold_starts(500, (7, 70), (8, 80)).is_empty());
    for id in [in_flight, running, earlier] {
        assert_eq!(c.get(id).unwrap().display_id, 7);
    }
}

/// macOS found no app for the running process, so its bundle id is unread.
#[test]
fn an_unread_bundle_id_is_no_other_process() {
    let bound = identity(500, 10_000_000, 4, "com.apple.TextEdit");
    let unread = |pid_version| ProcessIdentity {
        bundle_id: None,
        ..identity(500, 10_000_000, pid_version, "")
    };
    assert!(bound.matches_live(&unread(4)));
    assert!(!bound.matches_live(&unread(5)));
    let no_version = ProcessIdentity {
        pid_version: None,
        ..bound.clone()
    };
    assert!(!no_version.matches_live(&unread(4)));
    assert!(!bound.matches_live(&identity(500, 10_000_000, 4, "com.apple.Terminal")));

    let mut coord = LaunchCoordinator::new();
    let textedit = spec(3, 1, "TextEdit", "/System/Applications/TextEdit.app");
    let id = coord.try_begin(textedit, 1_000).unwrap();
    let mut bind = |live: ProcessIdentity| {
        let bundle_id = live.bundle_id.clone();
        coord.bind_process_checked(id, 500, bundle_id, Some(live), true, LaunchMode::RunningApp)
    };
    bind(bound.clone()).unwrap();
    bind(unread(4)).unwrap();
    assert!(bind(unread(5)).is_err());
    let request = coord.get(id).unwrap();
    assert_eq!(request.app.bundle_id, bound.bundle_id);
    assert_eq!(request.process_identity, Some(bound));
}
