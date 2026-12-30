use super::privacy::{ApplyOutcome, PrivacyMode, PrivacyTracker, WorkerDispatch};
use super::state::{PromoteError, Shared};
use std::sync::mpsc;

#[test]
fn privacy_tracker_applies_blackout_and_restores_on_clean_takeover() {
    let tracker = PrivacyTracker::new();
    assert_eq!(
        tracker.try_attach_recording(1, 1, false, 0),
        Ok(WorkerDispatch::None)
    );

    assert_eq!(tracker.set_takeover(1, true), WorkerDispatch::Spawn);
    assert!(tracker.is_active(1));
    let mut applied = Vec::new();
    let mut failed = Vec::new();
    tracker.drain(
        1,
        |id, token, mode| {
            applied.push((id, token, mode));
            ApplyOutcome::Applied
        },
        |id, token, reason| failed.push((id, token, reason.to_string())),
    );
    assert_eq!(applied, vec![(1, 1, PrivacyMode::Blackout)]);
    assert!(failed.is_empty());

    assert_eq!(tracker.set_takeover(1, true), WorkerDispatch::None);

    assert_eq!(tracker.set_takeover(1, false), WorkerDispatch::Spawn);
    tracker.drain(
        1,
        |id, token, mode| {
            applied.push((id, token, mode));
            ApplyOutcome::Applied
        },
        |id, token, reason| failed.push((id, token, reason.to_string())),
    );
    assert_eq!(
        applied,
        vec![(1, 1, PrivacyMode::Blackout), (1, 1, PrivacyMode::Restore)]
    );
    assert!(failed.is_empty());
    assert!(tracker.detach_recording(1, 1).is_none());
    assert_eq!(tracker.entry_count(), 0);
}

#[test]
fn privacy_tracker_fails_closed_on_rapid_toggle_before_blackout_and_filter_error() {
    let tracker = PrivacyTracker::new();
    assert_eq!(
        tracker.try_attach_recording(2, 1, false, 0),
        Ok(WorkerDispatch::None)
    );
    assert_eq!(tracker.set_takeover(2, true), WorkerDispatch::Spawn);
    assert_eq!(tracker.set_takeover(2, false), WorkerDispatch::None);
    let mut applied = Vec::new();
    let mut failed = Vec::new();
    tracker.drain(
        2,
        |id, token, mode| {
            applied.push((id, token, mode));
            ApplyOutcome::Applied
        },
        |id, token, reason| failed.push((id, token, reason.to_string())),
    );
    assert!(applied.is_empty());
    assert_eq!(failed.len(), 1);
    assert!(tracker.detach_recording(2, 1).is_some());
    assert_eq!(tracker.entry_count(), 0);

    assert_eq!(tracker.set_takeover(3, true), WorkerDispatch::Spawn);
    assert_eq!(tracker.set_takeover(3, false), WorkerDispatch::None);
    tracker.drain(
        3,
        |_, _, _| ApplyOutcome::Applied,
        |_, _, _| panic!("no recording active"),
    );
    assert_eq!(tracker.entry_count(), 0);

    assert_eq!(
        tracker.try_attach_recording(4, 1, false, 0),
        Ok(WorkerDispatch::None)
    );
    assert_eq!(tracker.set_takeover(4, true), WorkerDispatch::Spawn);
    let mut failed = Vec::new();
    tracker.drain(
        4,
        |_, _, _| ApplyOutcome::Failed("SCStream refused filter".into()),
        |id, token, reason| failed.push((id, token, reason.to_string())),
    );
    assert_eq!(failed.len(), 1);
    assert!(failed[0].2.contains("SCStream refused filter"));
    assert!(tracker.detach_recording(4, 1).is_some());
    assert!(tracker.is_active(4), "Takeover remains active on display 4");
    tracker.clear_display(4);
    assert_eq!(tracker.entry_count(), 0);
}

#[test]
fn privacy_tracker_handles_mid_apply_startup_race_spawn_failure_and_clear() {
    let tracker = PrivacyTracker::new();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let applied = parking_lot::Mutex::new(Vec::new());
    let failed = parking_lot::Mutex::new(Vec::new());

    assert_eq!(
        tracker.try_attach_recording(7, 1, false, 0),
        Ok(WorkerDispatch::None)
    );
    assert_eq!(tracker.set_takeover(7, true), WorkerDispatch::Spawn);
    let (tracker_ref, applied_ref, failed_ref) = (&tracker, &applied, &failed);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            tracker_ref.drain(
                7,
                |id, token, mode| {
                    applied_ref.lock().push((id, token, mode));
                    if mode == PrivacyMode::Blackout {
                        entered_tx.send(()).ok();
                        release_rx.recv().ok();
                    }
                    ApplyOutcome::Applied
                },
                |id, token, reason| failed_ref.lock().push((id, token, reason.to_string())),
            );
        });
        entered_rx.recv().unwrap();
        assert_eq!(tracker.set_takeover(7, false), WorkerDispatch::None);
        release_tx.send(()).ok();
    });
    assert_eq!(*applied.lock(), vec![(7, 1, PrivacyMode::Blackout)]);
    assert_eq!(failed.lock().len(), 1);
    assert!(tracker.detach_recording(7, 1).is_some());
    assert_eq!(tracker.entry_count(), 0);

    assert_eq!(tracker.set_takeover(9, true), WorkerDispatch::Spawn);
    tracker.drain(9, |_, _, _| ApplyOutcome::Applied, |_, _, _| {});
    let snap = tracker.snapshot(9);
    assert_eq!(
        tracker.try_attach_recording(9, 1, true, snap.epoch),
        Ok(WorkerDispatch::None)
    );
    assert!(tracker.detach_recording(9, 1).is_none());

    assert!(tracker.try_attach_recording(9, 2, false, 0).is_err());
    assert!(tracker.detach_recording(9, 2).is_none());
    tracker.clear_display(9);
    assert!(!tracker.is_active(9));
    assert_eq!(tracker.entry_count(), 0);

    assert_eq!(
        tracker.try_attach_recording(11, 1, false, 0),
        Ok(WorkerDispatch::None)
    );
    assert_eq!(tracker.set_takeover(11, true), WorkerDispatch::Spawn);
    let abort_reasons = tracker.abort_worker(11);
    assert!(matches!(abort_reasons.as_slice(), [(1, _)]));
    assert!(tracker.detach_recording(11, 1).is_some());
    tracker.clear_display(11);
    assert_eq!(tracker.entry_count(), 0);
}

#[test]
fn registry_and_privacy_serialize_startup_publish_and_take_interleavings() {
    let shared: Shared<u32> = Shared::new();
    let tracker = PrivacyTracker::new();
    let ticket = shared.reserve(21).unwrap();
    let tok21 = ticket.token;
    let snap0 = tracker.snapshot(21);
    assert!(!snap0.active);
    assert_eq!(tracker.set_takeover(21, true), WorkerDispatch::Spawn);
    tracker.drain(21, |_, _, _| ApplyOutcome::Applied, |_, _, _| {});
    assert_eq!(tracker.set_takeover(21, false), WorkerDispatch::Spawn);
    tracker.drain(21, |_, _, _| ApplyOutcome::Applied, |_, _, _| {});
    assert_eq!(tracker.entry_count(), 0, "detached idle entry pruned");
    assert_ne!(tracker.snapshot(21).epoch, snap0.epoch);

    let rejected = ticket.promote_under_lock(99, |_| {
        tracker.try_attach_recording(21, tok21, false, snap0.epoch)
    });
    assert!(matches!(rejected, Err(PromoteError::Rejected { .. })));
    assert!(
        shared
            .take_under_lock(21, |tok| tracker.detach_recording(21, tok))
            .is_none()
    );
    drop(ticket);
    assert_eq!(tracker.entry_count(), 0);

    let ticket = shared.reserve(22).unwrap();
    let tok22 = ticket.token;
    let epoch_b = tracker.snapshot(22).epoch;
    assert_eq!(
        ticket
            .promote_under_lock(100, |_| tracker
                .try_attach_recording(22, tok22, false, epoch_b))
            .unwrap(),
        WorkerDispatch::None
    );
    drop(ticket);
    assert_eq!(tracker.set_takeover(22, true), WorkerDispatch::Spawn);
    let mut finishing = shared
        .take_under_lock(22, |tok| tracker.detach_recording(22, tok))
        .expect("active recording taken");
    assert!(
        finishing.take_privacy_failure().is_some(),
        "atomic take+detach during BlackoutPending must report compromise"
    );
    let mut fail_closed_calls = 0usize;
    tracker.drain(
        22,
        |id, tok, _| match shared.with_active_token(id, tok, |_| ()) {
            Some(()) => ApplyOutcome::Applied,
            None => ApplyOutcome::Failed("no active recording target".into()),
        },
        |_, _, _| fail_closed_calls += 1,
    );
    assert_eq!(fail_closed_calls, 0);
    drop(finishing);
    tracker.clear_display(22);

    let epoch_c = tracker.snapshot(23).epoch;
    assert_eq!(
        tracker.try_attach_recording(23, 1, false, epoch_c),
        Ok(WorkerDispatch::None)
    );
    assert_eq!(tracker.set_takeover(23, true), WorkerDispatch::Spawn);
    let mut failed = Vec::new();
    tracker.drain(
        23,
        |id, tok, _| match shared.with_active_token(id, tok, |_| ()) {
            Some(()) => ApplyOutcome::Applied,
            None => ApplyOutcome::Failed("no active recording target".into()),
        },
        |_, _, reason| failed.push(reason.to_string()),
    );
    assert_eq!(failed.len(), 1);
    assert!(tracker.detach_recording(23, 1).is_some());
    tracker.clear_display(23);
}

#[test]
fn partial_restore_failure_fails_closed_and_subsequent_takeover_stop_discards() {
    let shared: Shared<u32> = Shared::new();
    let tracker = PrivacyTracker::new();
    let ticket = shared.reserve(31).unwrap();
    let tok = ticket.token;
    let epoch0 = tracker.snapshot(31).epoch;
    assert_eq!(
        ticket
            .promote_under_lock(1, |_| tracker.try_attach_recording(31, tok, false, epoch0))
            .unwrap(),
        WorkerDispatch::None
    );
    drop(ticket);

    assert_eq!(tracker.set_takeover(31, true), WorkerDispatch::Spawn);
    tracker.drain(31, |_, _, _| ApplyOutcome::Applied, |_, _, _| {});

    assert_eq!(tracker.set_takeover(31, false), WorkerDispatch::Spawn);
    let mut failed = Vec::new();
    tracker.drain(
        31,
        |_, _, mode| {
            assert_eq!(mode, PrivacyMode::Restore);
            ApplyOutcome::Failed("sound restore failed".into())
        },
        |_, _, reason| failed.push(reason.to_string()),
    );
    assert_eq!(failed.len(), 1);
    assert!(failed[0].contains("sound restore failed"));

    assert_eq!(tracker.set_takeover(31, true), WorkerDispatch::Spawn);
    let mut finishing = shared
        .take_under_lock(31, |tok| tracker.detach_recording(31, tok))
        .expect("active recording taken");
    assert!(
        finishing.take_privacy_failure().is_some(),
        "partial restore compromise must survive Takeover 2 and discard media"
    );
    drop(finishing);
    tracker.clear_display(31);
}

#[test]
fn takeover_resuming_during_restore_fails_closed_on_stop_or_native_change() {
    let shared: Shared<u32> = Shared::new();
    let tracker = PrivacyTracker::new();

    let ticket = shared.reserve(32).unwrap();
    let tok_a = ticket.token;
    let epoch_a = tracker.snapshot(32).epoch;
    ticket
        .promote_under_lock(1, |_| {
            tracker.try_attach_recording(32, tok_a, false, epoch_a)
        })
        .unwrap();
    drop(ticket);
    assert_eq!(tracker.set_takeover(32, true), WorkerDispatch::Spawn);
    tracker.drain(32, |_, _, _| ApplyOutcome::Applied, |_, _, _| {});

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    assert_eq!(tracker.set_takeover(32, false), WorkerDispatch::Spawn);
    let (shared_ref, tracker_ref) = (&shared, &tracker);
    let stop_failure = parking_lot::Mutex::new(None);
    let stop_failure_ref = &stop_failure;
    std::thread::scope(|scope| {
        scope.spawn(move || {
            tracker_ref.drain(
                32,
                |_, _, mode| {
                    if mode == PrivacyMode::Restore {
                        entered_tx.send(()).ok();
                        release_rx.recv().ok();
                    }
                    ApplyOutcome::Applied
                },
                |_, _, _| {},
            );
        });
        entered_rx.recv().unwrap();
        assert_eq!(tracker_ref.set_takeover(32, true), WorkerDispatch::None);
        let mut finishing = shared_ref
            .take_under_lock(32, |tok| tracker_ref.detach_recording(32, tok))
            .expect("active recording taken");
        *stop_failure_ref.lock() = finishing.take_privacy_failure();
        release_tx.send(()).ok();
        drop(finishing);
    });
    assert!(
        stop_failure.lock().is_some(),
        "stopping during Takeover 2 while restore was in flight must discard media"
    );
    tracker.clear_display(32);

    let ticket = shared.reserve(33).unwrap();
    let tok_b = ticket.token;
    let epoch_b = tracker.snapshot(33).epoch;
    ticket
        .promote_under_lock(2, |_| {
            tracker.try_attach_recording(33, tok_b, false, epoch_b)
        })
        .unwrap();
    drop(ticket);
    assert_eq!(tracker.set_takeover(33, true), WorkerDispatch::Spawn);
    tracker.drain(33, |_, _, _| ApplyOutcome::Applied, |_, _, _| {});

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let failed = parking_lot::Mutex::new(Vec::new());
    assert_eq!(tracker.set_takeover(33, false), WorkerDispatch::Spawn);
    let failed_ref = &failed;
    std::thread::scope(|scope| {
        scope.spawn(move || {
            tracker_ref.drain(
                33,
                |_, _, mode| {
                    if mode == PrivacyMode::Restore {
                        entered_tx.send(()).ok();
                        release_rx.recv().ok();
                    }
                    ApplyOutcome::Applied
                },
                |_, _, reason| failed_ref.lock().push(reason.to_string()),
            );
        });
        entered_rx.recv().unwrap();
        assert_eq!(tracker_ref.set_takeover(33, true), WorkerDispatch::None);
        release_tx.send(()).ok();
    });
    assert_eq!(failed.lock().len(), 1);
    let mut finishing = shared
        .take_under_lock(33, |tok| tracker.detach_recording(33, tok))
        .expect("active recording taken");
    assert!(
        finishing.take_privacy_failure().is_some(),
        "superseded native restore must fail closed"
    );
    drop(finishing);
    tracker.clear_display(33);
}

#[test]
fn skipped_restore_keeps_blackout_pending_until_subsequent_takeover_confirms() {
    let shared: Shared<u32> = Shared::new();
    let tracker = PrivacyTracker::new();
    let (shared_ref, tracker_ref) = (&shared, &tracker);

    let ticket = shared.reserve(34).unwrap();
    let tok = ticket.token;
    let epoch_c = tracker.snapshot(34).epoch;
    ticket
        .promote_under_lock(3, |_| tracker.try_attach_recording(34, tok, false, epoch_c))
        .unwrap();
    drop(ticket);
    assert_eq!(tracker.set_takeover(34, true), WorkerDispatch::Spawn);
    tracker.drain(34, |_, _, _| ApplyOutcome::Applied, |_, _, _| {});

    let (restore_tx, restore_rx) = mpsc::channel();
    let (blackout_tx, blackout_rx) = mpsc::channel();
    let (release_restore_tx, release_restore_rx) = mpsc::channel();
    let (release_blackout_tx, release_blackout_rx) = mpsc::channel();
    assert_eq!(tracker.set_takeover(34, false), WorkerDispatch::Spawn);
    let stop_failure_c = parking_lot::Mutex::new(None);
    let stop_failure_c_ref = &stop_failure_c;
    std::thread::scope(|scope| {
        scope.spawn(move || {
            tracker_ref.drain(
                34,
                |_, _, mode| match mode {
                    PrivacyMode::Restore => {
                        restore_tx.send(()).ok();
                        release_restore_rx.recv().ok();
                        ApplyOutcome::RestoreSkippedUnchanged
                    }
                    PrivacyMode::Refresh => unreachable!("no refresh was asked for"),
                    PrivacyMode::Blackout => {
                        blackout_tx.send(()).ok();
                        release_blackout_rx.recv().ok();
                        ApplyOutcome::Applied
                    }
                },
                |_, _, _| {},
            );
        });
        restore_rx.recv().unwrap();
        assert_eq!(tracker_ref.set_takeover(34, true), WorkerDispatch::None);
        release_restore_tx.send(()).ok();
        blackout_rx.recv().unwrap();
        let mut finishing = shared_ref
            .take_under_lock(34, |tok| tracker_ref.detach_recording(34, tok))
            .expect("active recording taken");
        *stop_failure_c_ref.lock() = finishing.take_privacy_failure();
        release_blackout_tx.send(()).ok();
        drop(finishing);
    });
    assert!(
        stop_failure_c.lock().is_some(),
        "stopping before Takeover 2 blackout confirms after skipped restore must still discard"
    );
    tracker.clear_display(34);
}

#[test]
fn sound_polling_stays_gated_after_skipped_video_restore_until_coordinated_restore() {
    let shared: Shared<u32> = Shared::new();
    let tracker = PrivacyTracker::new();

    assert!(!tracker.allows_sound_polling(35));
    let ticket = shared.reserve(35).unwrap();
    let tok35 = ticket.token;
    let epoch0 = tracker.snapshot(35).epoch;
    assert_eq!(
        ticket
            .promote_under_lock(1, |_| tracker
                .try_attach_recording(35, tok35, false, epoch0))
            .unwrap(),
        WorkerDispatch::None
    );
    drop(ticket);
    assert!(tracker.allows_sound_polling(35));

    assert_eq!(tracker.set_takeover(35, true), WorkerDispatch::Spawn);
    assert!(!tracker.allows_sound_polling(35));
    tracker.drain(35, |_, _, _| ApplyOutcome::Applied, |_, _, _| {});
    assert!(!tracker.allows_sound_polling(35));

    assert_eq!(tracker.set_takeover(35, false), WorkerDispatch::Spawn);
    assert!(!tracker.allows_sound_polling(35));

    let mut saw_polling_during_restore = false;
    tracker.drain(
        35,
        |_, _, mode| {
            assert_eq!(mode, PrivacyMode::Restore);
            saw_polling_during_restore = tracker.allows_sound_polling(35);
            ApplyOutcome::RestoreSkippedUnchanged
        },
        |_, _, _| panic!("skipped restore keeps both streams safely redacted"),
    );
    assert!(!saw_polling_during_restore);
    assert!(
        !tracker.allows_sound_polling(35),
        "independent audio polling must remain gated after skipped video restore"
    );

    assert_eq!(tracker.set_takeover(35, true), WorkerDispatch::Spawn);
    assert!(!tracker.allows_sound_polling(35));
    let mut finishing = shared
        .take_under_lock(35, |tok| tracker.detach_recording(35, tok))
        .expect("active recording taken");
    assert!(finishing.take_privacy_failure().is_none());
    drop(finishing);
    tracker.clear_display(35);

    let ticket = shared.reserve(36).unwrap();
    let tok36 = ticket.token;
    assert_eq!(tracker.set_takeover(36, true), WorkerDispatch::Spawn);
    tracker.drain(36, |_, _, _| ApplyOutcome::Applied, |_, _, _| {});
    let epoch_redacted = tracker.snapshot(36).epoch;
    assert_eq!(tracker.set_takeover(36, false), WorkerDispatch::Spawn);
    tracker.drain(36, |_, _, _| ApplyOutcome::Applied, |_, _, _| {});
    let dispatch = ticket
        .promote_under_lock(2, |_| {
            tracker.try_attach_recording(36, tok36, true, epoch_redacted)
        })
        .unwrap();
    drop(ticket);
    assert_eq!(dispatch, WorkerDispatch::Spawn);
    assert!(
        !tracker.allows_sound_polling(36),
        "recording started redacted must gate sound polling until restore completes"
    );
    tracker.drain(
        36,
        |_, _, mode| {
            assert_eq!(mode, PrivacyMode::Restore);
            assert!(!tracker.allows_sound_polling(36));
            ApplyOutcome::Applied
        },
        |_, _, _| panic!("clean restore must not fail closed"),
    );
    assert!(tracker.allows_sound_polling(36));
    let mut finishing = shared
        .take_under_lock(36, |tok| tracker.detach_recording(36, tok))
        .expect("active recording taken");
    assert!(finishing.take_privacy_failure().is_none());
    drop(finishing);
    assert!(!tracker.allows_sound_polling(36));
}

#[test]
fn stale_restore_from_stopped_recording_never_compromises_successor() {
    let shared: Shared<u32> = Shared::new();
    let tracker = PrivacyTracker::new();
    let (shared_ref, tracker_ref) = (&shared, &tracker);

    let ticket1 = shared.reserve(37).unwrap();
    let tok1 = ticket1.token;
    let epoch1 = tracker.snapshot(37).epoch;
    ticket1
        .promote_under_lock(1, |_| tracker.try_attach_recording(37, tok1, false, epoch1))
        .unwrap();
    drop(ticket1);
    assert_eq!(tracker.set_takeover(37, true), WorkerDispatch::Spawn);
    tracker.drain(37, |_, _, _| ApplyOutcome::Applied, |_, _, _| {});

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let failed = parking_lot::Mutex::new(Vec::new());
    let failed_ref = &failed;
    assert_eq!(tracker.set_takeover(37, false), WorkerDispatch::Spawn);

    std::thread::scope(|scope| {
        scope.spawn(move || {
            tracker_ref.drain(
                37,
                |_, token, mode| {
                    assert_eq!(token, tok1);
                    assert_eq!(mode, PrivacyMode::Restore);
                    entered_tx.send(()).ok();
                    release_rx.recv().ok();
                    ApplyOutcome::Applied
                },
                |_, token, reason| failed_ref.lock().push((token, reason.to_string())),
            );
        });
        entered_rx.recv().unwrap();

        let mut old = shared_ref
            .take_under_lock(37, |tok| tracker_ref.detach_recording(37, tok))
            .expect("first recording taken");
        assert!(old.take_privacy_failure().is_none());
        drop(old);

        let ticket2 = shared_ref.reserve(37).unwrap();
        let tok2 = ticket2.token;
        assert_ne!(tok2, tok1);
        let epoch2 = tracker_ref.snapshot(37).epoch;
        assert_eq!(
            ticket2
                .promote_under_lock(2, |_| {
                    tracker_ref.try_attach_recording(37, tok2, false, epoch2)
                })
                .unwrap(),
            WorkerDispatch::None
        );
        drop(ticket2);

        release_tx.send(()).ok();
    });

    assert!(failed.lock().is_empty(), "successor must not fail closed");
    assert!(tracker.allows_sound_polling(37));
    let mut successor = shared
        .take_under_lock(37, |tok| tracker.detach_recording(37, tok))
        .expect("successor still active");
    assert!(successor.take_privacy_failure().is_none());
    drop(successor);
    assert_eq!(tracker.entry_count(), 0);
}

#[test]
fn stale_restore_hands_worker_to_successor_takeover_blackout() {
    let shared: Shared<u32> = Shared::new();
    let tracker = PrivacyTracker::new();
    let (shared_ref, tracker_ref) = (&shared, &tracker);

    let ticket1 = shared.reserve(38).unwrap();
    let tok1 = ticket1.token;
    let epoch1 = tracker.snapshot(38).epoch;
    ticket1
        .promote_under_lock(1, |_| tracker.try_attach_recording(38, tok1, false, epoch1))
        .unwrap();
    drop(ticket1);
    assert_eq!(tracker.set_takeover(38, true), WorkerDispatch::Spawn);
    tracker.drain(38, |_, _, _| ApplyOutcome::Applied, |_, _, _| {});

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let seen = parking_lot::Mutex::new(Vec::new());
    let seen_ref = &seen;
    let failed2 = parking_lot::Mutex::new(Vec::new());
    let failed2_ref = &failed2;
    assert_eq!(tracker.set_takeover(38, false), WorkerDispatch::Spawn);

    let tok2_slot = parking_lot::Mutex::new(0u64);
    let tok2_ref = &tok2_slot;
    std::thread::scope(|scope| {
        scope.spawn(move || {
            tracker_ref.drain(
                38,
                |id, token, mode| {
                    seen_ref.lock().push((token, mode));
                    if token == tok1 && mode == PrivacyMode::Restore {
                        entered_tx.send(()).ok();
                        release_rx.recv().ok();
                    }
                    match shared_ref.with_active_token(id, token, |_| ()) {
                        Some(()) => ApplyOutcome::Applied,
                        None => ApplyOutcome::Failed("stale predecessor target".into()),
                    }
                },
                |_, token, reason| failed2_ref.lock().push((token, reason.to_string())),
            );
        });
        entered_rx.recv().unwrap();

        let mut old = shared_ref
            .take_under_lock(38, |tok| tracker_ref.detach_recording(38, tok))
            .expect("first recording taken");
        assert!(old.take_privacy_failure().is_none());
        drop(old);

        let ticket2 = shared_ref.reserve(38).unwrap();
        let tok2 = ticket2.token;
        *tok2_ref.lock() = tok2;
        let epoch2 = tracker_ref.snapshot(38).epoch;
        assert_eq!(
            ticket2
                .promote_under_lock(2, |_| {
                    tracker_ref.try_attach_recording(38, tok2, false, epoch2)
                })
                .unwrap(),
            WorkerDispatch::None
        );
        drop(ticket2);

        assert_eq!(tracker_ref.set_takeover(38, true), WorkerDispatch::None);
        release_tx.send(()).ok();
    });

    let tok2 = *tok2_slot.lock();
    assert_eq!(
        *seen.lock(),
        vec![(tok1, PrivacyMode::Restore), (tok2, PrivacyMode::Blackout)]
    );
    assert!(failed2.lock().is_empty());
    let mut successor = shared
        .take_under_lock(38, |tok| tracker.detach_recording(38, tok))
        .expect("successor still active");
    assert!(successor.take_privacy_failure().is_none());
    drop(successor);
    tracker.clear_display(38);
}

#[test]
fn a_refresh_reaches_only_a_recording_with_its_normal_filter() {
    let tracker = PrivacyTracker::new();
    let drain = |expected: &[PrivacyMode]| {
        let mut applied = Vec::new();
        tracker.drain(
            9,
            |_, _, mode| {
                applied.push(mode);
                ApplyOutcome::Applied
            },
            |_, _, reason| panic!("{reason}"),
        );
        assert_eq!(applied, expected);
    };
    assert_eq!(tracker.refresh(9, 1), WorkerDispatch::None);
    tracker.try_attach_recording(9, 1, false, 0).unwrap();
    assert_eq!(tracker.refresh(9, 1), WorkerDispatch::Spawn);
    assert_eq!(tracker.refresh(9, 1), WorkerDispatch::None);
    assert!(tracker.allows_sound_polling(9));
    drain(&[PrivacyMode::Refresh]);

    assert_eq!(tracker.set_takeover(9, true), WorkerDispatch::Spawn);
    assert_eq!(tracker.refresh(9, 1), WorkerDispatch::None);
    drain(&[PrivacyMode::Blackout]);
    assert_eq!(tracker.refresh(9, 1), WorkerDispatch::None);
    assert_eq!(tracker.set_takeover(9, false), WorkerDispatch::Spawn);
    assert_eq!(tracker.refresh(9, 1), WorkerDispatch::None);
    drain(&[PrivacyMode::Restore]);

    // One asked for before Takeover leaves it to the restore.
    assert_eq!(tracker.refresh(9, 1), WorkerDispatch::Spawn);
    assert_eq!(tracker.set_takeover(9, true), WorkerDispatch::None);
    drain(&[PrivacyMode::Blackout]);
    assert!(tracker.detach_recording(9, 1).is_none());
}

#[test]
fn takeover_during_a_refresh_waits_for_the_blackout_after_it() {
    for (outcome, expected, kept) in [
        (
            ApplyOutcome::Applied,
            &[PrivacyMode::Refresh, PrivacyMode::Blackout][..],
            true,
        ),
        // macOS may apply the refreshed filter after the blackout.
        (
            ApplyOutcome::Failed("no answer".into()),
            &[PrivacyMode::Refresh],
            false,
        ),
    ] {
        let tracker = PrivacyTracker::new();
        tracker.try_attach_recording(9, 1, false, 0).unwrap();
        assert_eq!(tracker.refresh(9, 1), WorkerDispatch::Spawn);
        let (mut applied, mut failed) = (Vec::new(), Vec::new());
        tracker.drain(
            9,
            |_, _, mode| {
                applied.push(mode);
                if mode == PrivacyMode::Blackout {
                    return ApplyOutcome::Applied;
                }
                assert_eq!(tracker.set_takeover(9, true), WorkerDispatch::None);
                outcome.clone()
            },
            |_, _, reason| failed.push(reason.to_string()),
        );
        assert_eq!(applied, expected);
        assert_eq!(failed.is_empty(), kept, "{failed:?}");
        assert_eq!(tracker.detach_recording(9, 1).is_none(), kept);
    }
}

#[test]
fn takeover_discards_a_recording_whose_refresh_got_no_answer() {
    let tracker = PrivacyTracker::new();
    tracker.try_attach_recording(9, 1, false, 0).unwrap();
    assert_eq!(tracker.refresh(9, 1), WorkerDispatch::Spawn);
    tracker.drain(
        9,
        |_, _, _| ApplyOutcome::Failed("no answer".into()),
        |_, _, reason| panic!("{reason}"),
    );
    // The recording goes on, but asks for no more filters.
    assert!(tracker.compromise_reason(9, 1).is_none());
    assert_eq!(tracker.refresh(9, 1), WorkerDispatch::None);

    assert_eq!(tracker.set_takeover(9, true), WorkerDispatch::Spawn);
    let mut failed = 0;
    tracker.drain(
        9,
        |_, _, _| panic!("no blackout can be trusted"),
        |_, _, _| failed += 1,
    );
    assert_eq!(failed, 1);
    assert!(tracker.detach_recording(9, 1).is_some());
}
