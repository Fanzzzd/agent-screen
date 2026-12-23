use super::*;
use crate::new_window::Owner;

fn spec(display_id: DisplayId, lifetime: u64, name: &str, path: Option<&str>) -> LaunchSpec {
    LaunchSpec {
        display_id,
        display_lifetime: lifetime,
        session_key: Some(format!("s-{display_id}")),
        app: LaunchApp {
            name: name.into(),
            path: path.map(String::from),
            bundle_id: None,
            pid: None,
        },
        target: None,
        mode: LaunchMode::Pending,
        requested_args_or_env: false,
    }
}

fn test_identity(pid: i32) -> ProcessIdentity {
    ProcessIdentity {
        pid,
        start_time_us: Some(10_000_000 + u64::try_from(pid).unwrap_or(0)),
        pid_version: Some(1),
        bundle_id: None,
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
        live_process: Some(test_identity(pid)),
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
fn typed_outcome_tags_and_legacy_classification_round_trip() {
    let all = [
        (LaunchOutcomeKind::Launched, "launched", true),
        (LaunchOutcomeKind::Unsupported, "unsupported", true),
        (
            LaunchOutcomeKind::RequestedPending,
            "requested_pending",
            false,
        ),
        (LaunchOutcomeKind::TimedOut, "timed_out", true),
        (LaunchOutcomeKind::UserIntervened, "user_intervened", true),
        (LaunchOutcomeKind::Failed, "failed", true),
    ];
    for (kind, tag, terminal) in all {
        assert_eq!(kind.as_str(), tag);
        assert_eq!(LaunchOutcomeKind::from_tag(tag), Some(kind));
        assert_eq!(kind.is_terminal(), terminal);
    }
    assert_eq!(LaunchOutcomeKind::from_tag("unknown"), None);

    // Legacy classification preserves every wire reason accurately.
    assert_eq!(
        LaunchOutcomeKind::from_legacy_reply(true, None),
        LaunchOutcomeKind::Launched
    );
    assert_eq!(
        LaunchOutcomeKind::from_legacy_reply(true, Some("already_running")),
        LaunchOutcomeKind::Launched
    );
    for reason in [
        "no_new_window",
        "menus_unreadable",
        "opened_as_tab",
        "existing_window",
        "reopen_needs_consent",
    ] {
        assert_eq!(
            LaunchOutcomeKind::from_legacy_reply(false, Some(reason)),
            LaunchOutcomeKind::Unsupported,
            "{reason}"
        );
    }
    for reason in [
        "still_starting",
        "still_opening",
        "just_started",
        "app_busy",
        "undescribed_window",
    ] {
        assert_eq!(
            LaunchOutcomeKind::from_legacy_reply(false, Some(reason)),
            LaunchOutcomeKind::RequestedPending,
            "{reason}"
        );
    }
    for reason in ["reopen_failed", "settle_timeout", "timed_out"] {
        assert_eq!(
            LaunchOutcomeKind::from_legacy_reply(false, Some(reason)),
            LaunchOutcomeKind::TimedOut,
            "{reason}"
        );
    }
    for reason in [
        "user_intervened",
        "display_takeover",
        "user_acted_in_app",
        "window_taken_back",
    ] {
        assert_eq!(
            LaunchOutcomeKind::from_legacy_reply(false, Some(reason)),
            LaunchOutcomeKind::UserIntervened,
            "{reason}"
        );
    }
    assert_eq!(
        LaunchOutcomeKind::from_legacy_reply(false, Some("failed")),
        LaunchOutcomeKind::Failed
    );
}

#[test]
fn launched_unsupported_and_pending_outcomes_are_explicit_and_immutable() {
    let mut coord = LaunchCoordinator::new();

    // 1. Launched
    let id1 = coord
        .try_begin(spec(1, 1, "Safari", Some("/Applications/Safari.app")), 100)
        .unwrap();
    coord
        .bind_process(
            id1,
            501,
            Some("com.apple.Safari".into()),
            false,
            LaunchMode::ColdStart,
        )
        .unwrap();
    coord
        .finish_launched(
            id1,
            LaunchedKind::NewWindow,
            Some(9001),
            Some(501),
            Some(30_100),
            500,
        )
        .unwrap();
    assert_eq!(
        coord.get(id1).unwrap().outcome_kind(),
        Some(LaunchOutcomeKind::Launched)
    );
    assert_eq!(
        coord.finish_failed(id1, FailureKind::Other, "overwrite", 600),
        Err(LaunchTransitionError::AlreadyTerminal {
            id: id1,
            current: LaunchOutcomeKind::Launched,
        })
    );

    // 2. Unsupported
    let id2 = coord
        .try_begin(
            spec(
                1,
                1,
                "Calculator",
                Some("/System/Applications/Calculator.app"),
            ),
            700,
        )
        .unwrap();
    coord
        .finish_unsupported(id2, UnsupportedReason::NoNewWindow, 800)
        .unwrap();
    assert_eq!(
        coord.get(id2).unwrap().outcome_kind(),
        Some(LaunchOutcomeKind::Unsupported)
    );
    assert_eq!(
        coord.finish_launched(id2, LaunchedKind::NewWindow, Some(1), None, None, 900),
        Err(LaunchTransitionError::AlreadyTerminal {
            id: id2,
            current: LaunchOutcomeKind::Unsupported,
        })
    );

    // 3. RequestedPending (with late watch stays active until settled)
    let id3 = coord
        .try_begin(spec(1, 1, "WeCom", Some("/Applications/WeCom.app")), 1_000)
        .unwrap();
    coord
        .bind_process(
            id3,
            503,
            Some("com.tencent.WeWorkMac".into()),
            false,
            LaunchMode::ColdStart,
        )
        .unwrap();
    coord
        .finish_pending(id3, PendingReason::StillStarting, Some(31_000), None)
        .unwrap();
    coord.release_execution_slot(id3);
    assert_eq!(
        coord.get(id3).unwrap().outcome_kind(),
        Some(LaunchOutcomeKind::RequestedPending)
    );
    assert_eq!(coord.active_len(), 1);
    assert!(
        !coord.has_in_flight_for_path("/Applications/WeCom.app"),
        "pending watch releases bundle slot once execution ends"
    );
}

#[test]
fn timed_out_user_intervened_and_failed_outcomes_are_explicit_and_immutable() {
    let mut coord = LaunchCoordinator::new();

    // 4. TimedOut
    let id4 = coord
        .try_begin(
            spec(1, 1, "TextEdit", Some("/System/Applications/TextEdit.app")),
            2_000,
        )
        .unwrap();
    coord
        .bind_process(id4, 504, None, true, LaunchMode::RunningApp)
        .unwrap();
    coord
        .finish_timed_out(id4, TimeoutStage::SettleWindow, Some(5_000), 4_500)
        .unwrap();
    assert_eq!(
        coord.get(id4).unwrap().outcome_kind(),
        Some(LaunchOutcomeKind::TimedOut)
    );
    assert_eq!(
        coord.finish_failed(id4, FailureKind::Other, "late err", 4_600),
        Err(LaunchTransitionError::AlreadyTerminal {
            id: id4,
            current: LaunchOutcomeKind::TimedOut,
        })
    );

    // 5. UserIntervened
    let id5 = coord
        .try_begin(
            spec(1, 1, "Notes", Some("/System/Applications/Notes.app")),
            5_000,
        )
        .unwrap();
    coord
        .finish_user_intervened(id5, UserIntervention::DisplayTakeover, 5_100)
        .unwrap();
    assert_eq!(
        coord.get(id5).unwrap().outcome_kind(),
        Some(LaunchOutcomeKind::UserIntervened)
    );
    assert_eq!(
        coord.user_intervention(id5),
        Some(UserIntervention::DisplayTakeover)
    );

    // 6. Failed (empty reason rejected)
    let id6 = coord
        .try_begin(
            spec(1, 1, "Broken", Some("/Applications/Broken.app")),
            6_000,
        )
        .unwrap();
    assert_eq!(
        coord.finish_failed(id6, FailureKind::OpenFailed, "   ", 6_100),
        Err(LaunchTransitionError::EmptyFailureReason)
    );
    coord
        .finish_failed(
            id6,
            FailureKind::OpenFailed,
            "open returned exit code 1",
            6_100,
        )
        .unwrap();
    assert_eq!(
        coord.get(id6).unwrap().outcome_kind(),
        Some(LaunchOutcomeKind::Failed)
    );
}

#[test]
fn concurrent_duplicate_bundle_slots_serialize_and_release_on_pending_or_finish() {
    let mut coord = LaunchCoordinator::new();
    let id1 = coord
        .try_begin(spec(7, 1, "Safari", Some("/Applications/Safari.app/")), 10)
        .unwrap();
    assert!(coord.has_in_flight());
    assert!(coord.has_in_flight_for_path("/applications/safari.app"));

    // Concurrent launch of the same bundle (different casing/slash) sees SlotBusy.
    assert_eq!(
        coord.try_begin(spec(8, 2, "Safari", Some("/applications/safari.app")), 20),
        Err(BeginError::SlotBusy {
            holder: id1,
            display_id: 7,
        })
    );
    // A different bundle can launch concurrently.
    let other = coord
        .try_begin(
            spec(8, 2, "Notes", Some("/System/Applications/Notes.app")),
            20,
        )
        .unwrap();
    assert_eq!(coord.active_len(), 2);

    // Moving id1 to RequestedPending does NOT release its bundle slot until
    // the async launch execution calls release_execution_slot(id1).
    coord
        .finish_pending(id1, PendingReason::StillStarting, Some(30_010), None)
        .unwrap();
    assert!(coord.has_in_flight_for_path("/Applications/Safari.app"));
    coord.release_execution_slot(id1);
    assert!(!coord.has_in_flight_for_path("/Applications/Safari.app"));
    let id2 = coord
        .try_begin(spec(8, 2, "Safari", Some("/Applications/Safari.app")), 30)
        .unwrap();
    assert_ne!(id1, id2);
    assert_eq!(coord.active_len(), 3);

    coord
        .finish_launched(
            other,
            LaunchedKind::NewWindow,
            Some(10),
            Some(100),
            None,
            40,
        )
        .unwrap();
    coord.release_execution_slot(other);
    coord
        .finish_launched(id2, LaunchedKind::NewWindow, Some(20), Some(200), None, 50)
        .unwrap();
    coord.release_execution_slot(id2);
    assert_eq!(coord.active_len(), 1);
    assert!(coord.get(id1).is_some());
}

#[test]
fn active_in_flight_and_pending_requests_are_never_evicted_by_bounded_settled_history() {
    let mut coord = LaunchCoordinator::new();
    let in_flight = coord
        .try_begin(spec(1, 1, "SlowApp", Some("/Applications/SlowApp.app")), 0)
        .unwrap();
    let pending = coord
        .try_begin(spec(1, 1, "WeCom", Some("/Applications/WeCom.app")), 1)
        .unwrap();
    coord
        .bind_process(pending, 777, None, false, LaunchMode::ColdStart)
        .unwrap();
    coord
        .finish_pending(pending, PendingReason::StillStarting, Some(100_000), None)
        .unwrap();
    coord.release_execution_slot(pending);

    // Churn far more than KEEP settled requests.
    let mut first_settled = None;
    let mut last_settled = None;
    for i in 0..(KEEP * 3) {
        let now = 10 + i as u64;
        let path = format!("/Applications/App{i}.app");
        let id = coord
            .try_begin(spec(2, 1, "App", Some(&path)), now)
            .unwrap();
        let wid = u32::try_from(i + 1).unwrap();
        let pid = i32::try_from(i).unwrap();
        coord
            .finish_launched(
                id,
                LaunchedKind::NewWindow,
                Some(wid),
                Some(pid),
                None,
                now + 1,
            )
            .unwrap();
        coord.release_execution_slot(id);
        if first_settled.is_none() {
            first_settled = Some(id);
        }
        last_settled = Some(id);
    }

    assert_eq!(coord.settled_len(), KEEP);
    assert_eq!(coord.active_len(), 2);
    assert!(
        coord.get(in_flight).is_some(),
        "in-flight request must never be evicted"
    );
    assert!(
        coord.get(pending).is_some(),
        "pending request must never be evicted"
    );
    assert!(
        coord.get(first_settled.unwrap()).is_none(),
        "oldest settled request is evicted"
    );
    assert!(
        coord.get(last_settled.unwrap()).is_some(),
        "newest settled request is retained"
    );
}

#[test]
fn late_window_correlation_accepts_pending_and_timed_out_within_adr_0007_and_rejects_violations() {
    let mut coord = LaunchCoordinator::new();

    // Pending cold start: accepted within deadline, promotes to Launched { late_adopted: true }.
    let cold = coord
        .try_begin(spec(7, 10, "WeCom", Some("/Applications/WeCom.app")), 1_000)
        .unwrap();
    coord
        .bind_process(cold, 900, None, false, LaunchMode::ColdStart)
        .unwrap();
    coord
        .bind_process_identity(cold, test_identity(900))
        .unwrap();
    coord
        .finish_pending(cold, PendingReason::StillStarting, Some(31_000), None)
        .unwrap();

    // Rejected when user acted (ADR 0007 -> Owner::Unknown because agent && user).
    let mut user_probe = probe(7, 10, 900, 500, 5_000);
    user_probe.user_acted = true;
    assert_eq!(
        coord.evaluate_late_window(cold, &user_probe),
        LateWindowVerdict::Reject(LateWindowRejection::Adr0007OwnerNotAgent(Owner::Unknown))
    );

    // Rejected when another display may have opened the window.
    let mut other_probe = probe(7, 10, 900, 500, 5_000);
    other_probe.other_display_active = true;
    assert_eq!(
        coord.evaluate_late_window(cold, &other_probe),
        LateWindowVerdict::Reject(LateWindowRejection::Adr0007OwnerNotAgent(Owner::Unknown))
    );

    // Rejected on wrong display lifetime (Spare reused handle 7 with lifetime 11).
    assert_eq!(
        coord.evaluate_late_window(cold, &probe(7, 11, 900, 500, 5_000)),
        LateWindowVerdict::Reject(LateWindowRejection::LifetimeMismatch)
    );

    assert!(matches!(
        coord.evaluate_late_window(cold, &probe(7, 10, 900, 500, 31_000)),
        LateWindowVerdict::Accept { launch_id, .. } if launch_id == cold
    ));
    assert_eq!(
        coord.evaluate_late_window(cold, &probe(7, 10, 900, 500, 31_001)),
        LateWindowVerdict::Reject(LateWindowRejection::Expired)
    );

    // Accepted within deadline under clean ADR 0007 conditions.
    assert_eq!(
        coord.evaluate_late_window(cold, &probe(7, 10, 900, 500, 5_000)),
        LateWindowVerdict::Accept {
            launch_id: cold,
            display_id: 7,
            display_lifetime: 10,
            mode: LaunchMode::ColdStart,
            from_timed_out: false,
        }
    );
    coord.confirm_late_window(cold, 500, 5_050).unwrap();
    assert_eq!(
        coord.get(cold).unwrap().outcome(),
        Some(&LaunchOutcome::Launched {
            kind: LaunchedKind::NewWindow,
            window_id: Some(500),
            pid: Some(900),
            late_adopted: true,
        })
    );
    // Cold start can still adopt a second startup window (e.g. main window after splash)
    // within COLD_START until user intervention or expiry.
    assert_eq!(
        coord.evaluate_late_window(cold, &probe(7, 10, 900, 501, 8_000)),
        LateWindowVerdict::Accept {
            launch_id: cold,
            display_id: 7,
            display_lifetime: 10,
            mode: LaunchMode::ColdStart,
            from_timed_out: false,
        }
    );

    // TimedOut settle window within ADR 0007 grace accepts at most ONE late window.
    let timed = coord
        .try_begin(
            spec(9, 2, "TextEdit", Some("/System/Applications/TextEdit.app")),
            2_000,
        )
        .unwrap();
    coord
        .bind_process(timed, 901, None, true, LaunchMode::RunningApp)
        .unwrap();
    coord
        .bind_process_identity(timed, test_identity(901))
        .unwrap();
    coord
        .finish_timed_out(timed, TimeoutStage::SettleWindow, Some(5_000), 4_000)
        .unwrap();
    assert_eq!(
        coord.evaluate_late_window(timed, &probe(9, 2, 901, 600, 4_500)),
        LateWindowVerdict::Accept {
            launch_id: timed,
            display_id: 9,
            display_lifetime: 2,
            mode: LaunchMode::RunningApp,
            from_timed_out: true,
        }
    );
    coord.confirm_late_window(timed, 600, 4_550).unwrap();
    // Terminal TimedOut outcome stays immutable, while window limit blocks any second window.
    assert_eq!(
        coord.get(timed).unwrap().outcome_kind(),
        Some(LaunchOutcomeKind::TimedOut)
    );
    assert_eq!(
        coord.evaluate_late_window(timed, &probe(9, 2, 901, 601, 4_600)),
        LateWindowVerdict::Reject(LateWindowRejection::WindowLimitReached)
    );
}

#[test]
fn user_intervention_and_display_end_permanently_block_late_windows() {
    let mut coord = LaunchCoordinator::new();

    // Takeover during active pending watch converts to UserIntervened and rejects late windows.
    let id1 = coord
        .try_begin(spec(7, 1, "WeCom", Some("/Applications/WeCom.app")), 1_000)
        .unwrap();
    coord
        .bind_process(id1, 300, None, false, LaunchMode::ColdStart)
        .unwrap();
    coord
        .finish_pending(id1, PendingReason::StillStarting, Some(31_000), None)
        .unwrap();
    assert_eq!(
        coord.note_user_intervened_display(7, 1, UserIntervention::DisplayTakeover, 2_000),
        1
    );
    assert_eq!(
        coord.get(id1).unwrap().outcome_kind(),
        Some(LaunchOutcomeKind::UserIntervened)
    );
    assert_eq!(coord.active_len(), 0);
    assert_eq!(
        coord.evaluate_late_window(id1, &probe(7, 1, 300, 700, 3_000)),
        LateWindowVerdict::Reject(LateWindowRejection::UserIntervened(
            UserIntervention::DisplayTakeover
        ))
    );

    // Take Back after a ColdStart already reached Launched preserves Launched outcome
    // while permanently revoking late-window adoption.
    let id2 = coord
        .try_begin(
            spec(8, 1, "WeChat", Some("/Applications/WeChat.app")),
            4_000,
        )
        .unwrap();
    coord
        .bind_process(id2, 400, None, false, LaunchMode::ColdStart)
        .unwrap();
    coord
        .finish_launched(
            id2,
            LaunchedKind::NewWindow,
            Some(800),
            Some(400),
            Some(34_000),
            4_500,
        )
        .unwrap();
    assert_eq!(
        coord.note_user_intervened_app(8, 1, 400, UserIntervention::WindowTakenBack, 5_000),
        1
    );
    assert_eq!(
        coord.get(id2).unwrap().outcome_kind(),
        Some(LaunchOutcomeKind::Launched),
        "terminal Launched outcome remains immutable"
    );
    assert_eq!(
        coord.evaluate_late_window(id2, &probe(8, 1, 400, 801, 6_000)),
        LateWindowVerdict::Reject(LateWindowRejection::UserIntervened(
            UserIntervention::WindowTakenBack
        ))
    );

    // Display ended blocks late windows too.
    let id3 = coord
        .try_begin(
            spec(9, 1, "Safari", Some("/Applications/Safari.app")),
            7_000,
        )
        .unwrap();
    coord
        .bind_process(id3, 401, None, false, LaunchMode::ColdStart)
        .unwrap();
    coord
        .finish_pending(id3, PendingReason::StillStarting, Some(37_000), None)
        .unwrap();
    assert_eq!(coord.note_display_ended(9, 1, 8_000), 1);
    assert_eq!(
        coord.get(id3).unwrap().outcome_kind(),
        Some(LaunchOutcomeKind::Failed)
    );
    assert_eq!(
        coord.evaluate_late_window(id3, &probe(9, 1, 401, 901, 8_500)),
        LateWindowVerdict::Reject(LateWindowRejection::DisplayEnded)
    );
}

#[test]
fn document_and_reopen_only_windows_enforce_strict_matching_and_expiry() {
    let mut coord = LaunchCoordinator::new();

    // Document watch deduplicates per (pid, document) and requires document_matches == Some(true).
    let doc_id = coord
        .try_begin(
            spec(5, 3, "TextEdit", Some("/System/Applications/TextEdit.app")),
            1_000,
        )
        .unwrap();
    coord
        .bind_process(doc_id, 600, None, true, LaunchMode::RunningApp)
        .unwrap();
    coord
        .bind_process_identity(doc_id, test_identity(600))
        .unwrap();
    coord
        .bind_document(doc_id, Some("/tmp/report.txt".into()))
        .unwrap();
    coord
        .finish_pending(doc_id, PendingReason::StillOpening, Some(31_000), Some(1))
        .unwrap();
    assert!(coord.is_watching_document(600, "/tmp/report.txt", 5_000));
    assert!(!coord.is_watching_document(600, "/tmp/other.txt", 5_000));
    assert!(!coord.is_watching_document(600, "/tmp/report.txt", 31_001));

    let mut wrong_doc = probe(5, 3, 600, 12, 5_000);
    wrong_doc.document_matches = Some(false);
    assert_eq!(
        coord.evaluate_late_window(doc_id, &wrong_doc),
        LateWindowVerdict::Reject(LateWindowRejection::DocumentMismatch)
    );
    let mut right_doc = probe(5, 3, 600, 12, 5_000);
    right_doc.document_matches = Some(true);
    assert!(matches!(
        coord.evaluate_late_window(doc_id, &right_doc),
        LateWindowVerdict::Accept { launch_id, .. } if launch_id == doc_id
    ));

    // Expire pending watches past deadline.
    let expired = coord.expire_pending(31_001);
    assert_eq!(expired, vec![doc_id]);
    assert_eq!(coord.active_len(), 0);
    assert_eq!(
        coord.get(doc_id).unwrap().outcome(),
        Some(&LaunchOutcome::TimedOut {
            stage: TimeoutStage::LateWindowExpired,
        })
    );

    // Reopen with only_window rejects any other window id.
    let reopen_id = coord
        .try_begin(
            spec(5, 3, "WeChat", Some("/Applications/WeChat.app")),
            40_000,
        )
        .unwrap();
    coord
        .bind_process(
            reopen_id,
            601,
            None,
            true,
            LaunchMode::Reopen {
                only_window: Some(806),
            },
        )
        .unwrap();
    coord
        .bind_process_identity(reopen_id, test_identity(601))
        .unwrap();
    coord
        .finish_timed_out(
            reopen_id,
            TimeoutStage::ReopenExhausted,
            Some(43_000),
            41_000,
        )
        .unwrap();
    assert_eq!(
        coord.evaluate_late_window(reopen_id, &probe(5, 3, 601, 807, 42_000)),
        LateWindowVerdict::Reject(LateWindowRejection::WindowMismatch)
    );
    assert!(matches!(
        coord.evaluate_late_window(reopen_id, &probe(5, 3, 601, 806, 42_000)),
        LateWindowVerdict::Accept {
            from_timed_out: true,
            ..
        }
    ));
}

#[test]
fn taking_back_a_window_revokes_both_launches_of_the_same_process() {
    let mut c = LaunchCoordinator::new();
    let app = spec(7, 1, "Safari", Some("/Applications/Safari.app"));
    let old = c.try_begin(app.clone(), 1_000).unwrap();
    c.bind_process_checked(
        old,
        700,
        None,
        Some(test_identity(700)),
        false,
        LaunchMode::ColdStart,
    )
    .unwrap();
    c.finish_pending(old, PendingReason::StillStarting, Some(31_000), None)
        .unwrap();
    c.release_execution_slot(old);
    let new = c.try_begin(app, 2_000).unwrap();
    c.bind_process_checked(
        new,
        700,
        None,
        Some(test_identity(700)),
        true,
        LaunchMode::RunningApp,
    )
    .unwrap();
    let mut take_back = c.clone();
    assert!(matches!(
        c.evaluate_late_window(old, &probe(7, 1, 700, 999, 2_100)),
        LateWindowVerdict::Accept { launch_id, .. } if launch_id == old
    ));
    assert!(c.note_user_intervened(new, UserIntervention::UserActedInApp, 2_500));
    c.release_execution_slot(new);
    let p = probe(7, 1, 700, 999, 8_000);
    assert_eq!(
        c.evaluate_late_window(new, &p),
        LateWindowVerdict::Reject(LateWindowRejection::UserIntervened(
            UserIntervention::UserActedInApp
        ))
    );

    let active = LateWindowProbe {
        user_acted: true,
        ..p.clone()
    };
    assert!(matches!(
        c.evaluate_late_window(old, &active),
        LateWindowVerdict::Reject(LateWindowRejection::Adr0007OwnerNotAgent(_))
    ));
    take_back.note_user_intervened_app(7, 1, 700, UserIntervention::WindowTakenBack, 2_500);
    for id in [old, new] {
        assert_eq!(
            take_back.evaluate_late_window(id, &p),
            LateWindowVerdict::Reject(LateWindowRejection::UserIntervened(
                UserIntervention::WindowTakenBack
            ))
        );
    }
}
