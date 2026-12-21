use super::PartialFiles;
use super::completion::CallbackHandle;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[test]
fn partial_files_go_unless_kept() {
    let dir = tempfile::tempdir().unwrap();
    let (gone_tl, gone_mp4, kept) = (
        dir.path().join("gone.jsonl"),
        dir.path().join("gone.mp4"),
        dir.path().join("kept"),
    );
    fs_err::write(&gone_tl, "x").unwrap();
    fs_err::write(&gone_mp4, "x").unwrap();
    fs_err::write(&kept, "x").unwrap();
    drop(PartialFiles(vec![gone_tl.clone(), gone_mp4.clone()]));
    let mut files = PartialFiles(vec![kept.clone()]);
    files.keep();
    drop(files);
    assert!(!gone_tl.exists());
    assert!(!gone_mp4.exists());
    assert!(kept.exists());
}

#[test]
fn pre_start_privacy_registration_and_immediate_unlink_on_epoch_rejection() {
    use super::privacy::{ApplyOutcome, PrivacyMode, PrivacyTracker, WorkerDispatch};
    use super::privacy_runtime::discard_compromised_file;

    let tracker = PrivacyTracker::new();
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("epoch_reject.mp4");
    let sound = dir.path().join(".epoch_reject.sound.mov");
    fs_err::write(&video, b"raw-video").unwrap();
    fs_err::write(&sound, b"raw-sound").unwrap();
    let (sink, cb_handle, _rx) = CallbackHandle::new();

    // Epoch advances when Takeover fires before capture starts: pre-start
    // attachment rejects and files are armed+unlinked immediately before any
    // writer termination wait.
    let epoch_before = tracker.snapshot(9101).epoch;
    assert_eq!(tracker.set_takeover(9101, true), WorkerDispatch::Spawn);
    tracker.drain(9101, |_, _, _| ApplyOutcome::Applied, |_, _, _| {});
    let rejected = tracker.try_attach_recording(9101, 1, false, epoch_before);
    assert!(rejected.is_err());
    discard_compromised_file(&video, &cb_handle);
    super::discard(&sound);
    assert!(
        !video.exists(),
        "video must unlink immediately on epoch rejection"
    );
    assert!(
        !sound.exists(),
        "sound must unlink immediately on epoch rejection"
    );

    // Late delegate completion after recreation still cleans the file.
    fs_err::write(&video, b"late-writer").unwrap();
    sink.complete(Ok(()));
    assert!(!video.exists());

    // Registering BEFORE video capture starts lets a Takeover occurring during
    // sound startup (before promotion) immediately black out the recording.
    assert_eq!(tracker.set_takeover(9101, false), WorkerDispatch::Spawn);
    tracker.drain(9101, |_, _, _| ApplyOutcome::Applied, |_, _, _| {});
    let epoch_clean = tracker.snapshot(9101).epoch;
    assert_eq!(
        tracker.try_attach_recording(9101, 2, false, epoch_clean),
        Ok(WorkerDispatch::None)
    );
    assert!(tracker.is_attached(9101, 2));
    assert_eq!(tracker.set_takeover(9101, true), WorkerDispatch::Spawn);
    let mut seen = Vec::new();
    tracker.drain(
        9101,
        |_, tok, mode| {
            seen.push((tok, mode));
            ApplyOutcome::Applied
        },
        |_, _, _| panic!("pre-registered recording should black out cleanly"),
    );
    assert_eq!(seen, vec![(2, PrivacyMode::Blackout)]);
    assert!(tracker.detach_recording(9101, 2).is_none());
    tracker.clear_display(9101);
}

#[test]
fn deferred_video_timeout_keeps_privacy_guard_alive_and_never_merges_audio() {
    use super::completion::SoundHandoff;
    use super::late::{LateVideoState, finalize_late_video};
    use super::privacy_runtime::{PrivacyDetachGuard, is_attached, test_attach_token};
    use super::sound::StoppedSound;
    use parking_lot::{Condvar, Mutex};
    use std::io::BufWriter;
    use std::sync::Arc;

    // Video completes late while sound is still Pending -> timed-out video is
    // unlinked immediately, privacy guard MUST stay attached until sound stops,
    // and audio is discarded (never merged).
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("late_ok.mp4");
    let sound = dir.path().join(".late_ok.sound.mov");
    let timeline = dir.path().join("late_ok.timeline.jsonl");
    fs_err::write(&video, b"original-video-bytes").unwrap();
    fs_err::write(&sound, b"unprotected-audio-bytes").unwrap();
    let writer = BufWriter::new(fs_err::File::create(&timeline).unwrap().into_file());

    let (video_sink, video_cb, video_rx) = CallbackHandle::new();
    let (sound_sink, sound_cb, sound_rx) = CallbackHandle::new();
    let slot = Arc::new((Mutex::new(SoundHandoff::Pending), Condvar::new()));
    let worker_slot = slot.clone();

    let id = 9102;
    let tok = 91021;
    test_attach_token(id, tok);
    let state = LateVideoState {
        guard: super::RECORDINGS.track_in_flight(),
        detach: PrivacyDetachGuard::new(id, tok),
        finished: video_rx,
        cb_handle: video_cb,
        video: video.clone(),
        writer,
        seconds: 1.5,
        sound_handoff: Some(slot),
        sound_discard: Some(super::privacy_runtime::MediaDiscard::new(
            sound.clone(),
            sound_cb.clone(),
        )),
    };

    let worker = std::thread::spawn(move || {
        finalize_late_video(state, Duration::from_secs(2));
    });
    video_sink.complete(Ok(()));
    std::thread::sleep(Duration::from_millis(40));
    assert!(
        !video.exists(),
        "timed-out video must be unlinked immediately without waiting for sound"
    );
    assert!(
        is_attached(id, tok),
        "privacy guard must stay attached across deferred timeout until sound stops"
    );

    sound_sink.complete(Ok(()));
    {
        let (lock, cv) = &*worker_slot;
        *lock.lock() = SoundHandoff::Ready(StoppedSound::for_test(
            sound.clone(),
            sound_rx,
            sound_cb,
            true,
        ));
        cv.notify_all();
    }
    worker.join().unwrap();

    assert!(!is_attached(id, tok), "privacy detaches once sound stopped");
    assert!(
        !sound.exists(),
        "temporary sound must be discarded, never merged"
    );
    assert!(!video.exists(), "timed-out video stays discarded");
}

#[test]
fn stop_failure_keeps_privacy_attached_and_marks_compromised() {
    use super::completion::{SoundStopStatus, StopConfirmation, evaluate_stop_confirmation};
    use super::privacy::{PrivacyTracker, WorkerDispatch};

    assert_eq!(
        evaluate_stop_confirmation(false, false, SoundStopStatus::Confirmed),
        StopConfirmation::FailClosedKeepAttached
    );
    assert_eq!(
        evaluate_stop_confirmation(true, true, SoundStopStatus::Unconfirmed),
        StopConfirmation::FailClosedKeepAttached
    );
    assert_eq!(
        evaluate_stop_confirmation(true, false, SoundStopStatus::Pending),
        StopConfirmation::KeepAttachedPendingSound
    );
    assert_eq!(
        evaluate_stop_confirmation(false, true, SoundStopStatus::Confirmed),
        StopConfirmation::DetachNow
    );
    assert_eq!(
        evaluate_stop_confirmation(true, false, SoundStopStatus::Confirmed),
        StopConfirmation::DetachNow
    );

    let tracker = PrivacyTracker::new();
    assert_eq!(
        tracker.try_attach_recording(9103, 1, false, 0),
        Ok(WorkerDispatch::None)
    );
    assert!(tracker.mark_compromised(9103, 1, "capture stop failed".into()));
    assert!(
        tracker.is_attached(9103, 1),
        "privacy tracking must remain attached fail-closed when capture stop fails"
    );
    assert_eq!(
        tracker.compromise_reason(9103, 1).as_deref(),
        Some("capture stop failed")
    );
    assert!(tracker.detach_recording(9103, 1).is_some());
}

#[test]
fn fail_closed_arms_and_unlinks_both_files_before_stop_stream() {
    use super::privacy_runtime::{discard_compromised_file, fail_closed_order};

    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("order.mp4");
    let sound = dir.path().join(".order.sound.mov");
    fs_err::write(&video, b"video").unwrap();
    fs_err::write(&sound, b"sound").unwrap();
    let (_vs, video_cb, _vrx) = CallbackHandle::new();
    let (_ss, sound_cb, _srx) = CallbackHandle::new();

    let events = std::cell::RefCell::new(Vec::new());
    fail_closed_order(
        || {
            discard_compromised_file(&video, &video_cb);
            events.borrow_mut().push("unlink_video");
            discard_compromised_file(&sound, &sound_cb);
            events.borrow_mut().push("unlink_sound");
        },
        || {
            assert!(
                !video.exists(),
                "video file must already be unlinked BEFORE stop_stream runs"
            );
            assert!(
                !sound.exists(),
                "sound file must already be unlinked BEFORE stop_stream runs"
            );
            events.borrow_mut().push("stop_video");
            events.borrow_mut().push("stop_sound");
        },
    );
    assert_eq!(
        *events.borrow(),
        vec!["unlink_video", "unlink_sound", "stop_video", "stop_sound"]
    );
}

#[test]
fn mark_compromised_does_not_wake_wait_for_blackout_until_unlink_finishes() {
    use super::privacy::{PrivacyTracker, WorkerDispatch};
    use super::privacy_runtime::discard_compromised_file;

    let tracker = PrivacyTracker::new();
    let id = 9104;
    let tok = 1;
    assert_eq!(
        tracker.try_attach_recording(id, tok, false, 0),
        Ok(WorkerDispatch::None)
    );
    assert_eq!(tracker.set_takeover(id, true), WorkerDispatch::Spawn);

    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("takeover_order.mp4");
    let sound = dir.path().join(".takeover_order.sound.mov");
    fs_err::write(&video, b"video").unwrap();
    fs_err::write(&sound, b"sound").unwrap();
    let (_vs, video_cb, _vrx) = CallbackHandle::new();
    let (_ss, sound_cb, _srx) = CallbackHandle::new();

    let (woke_tx, woke_rx) = mpsc::channel();
    let tracker_ref = &tracker;
    let video_ref = &video;
    let sound_ref = &sound;
    std::thread::scope(|scope| {
        scope.spawn(move || {
            tracker_ref.wait_for_blackout(id, Duration::from_secs(2), |_, _, _| {
                panic!("wait_for_blackout should wake from mark_fail_closed_handled, not timeout");
            });
            woke_tx
                .send((!video_ref.exists(), !sound_ref.exists()))
                .ok();
        });

        std::thread::sleep(Duration::from_millis(20));
        assert!(tracker.mark_compromised(id, tok, "capture stop failed".into()));
        assert!(
            woke_rx.recv_timeout(Duration::from_millis(40)).is_err(),
            "mark_compromised must NOT wake wait_for_blackout before files are unlinked"
        );
        assert!(video.exists() && sound.exists());

        discard_compromised_file(&video, &video_cb);
        discard_compromised_file(&sound, &sound_cb);
        tracker.mark_fail_closed_handled(id, tok);

        let (video_gone, sound_gone) = woke_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(
            video_gone,
            "video must already be unlinked when Takeover wakes"
        );
        assert!(
            sound_gone,
            "sound must already be unlinked when Takeover wakes"
        );
    });
    assert!(tracker.detach_recording(id, tok).is_some());
    tracker.clear_display(id);
}

#[test]
fn timed_out_video_and_sound_files_unlink_immediately_before_deferred_cleanup() {
    use super::late::{LateVideoState, finalize_late_video};
    use super::privacy_runtime::{PrivacyDetachGuard, test_attach_token, test_clear_display};
    use super::sound::{StoppedSound, finish_sound_with_wait};
    use std::io::BufWriter;

    let dir = tempfile::tempdir().unwrap();

    // 1. Timed-out video unlinks BEFORE the up-to-30 s deferred wait finishes.
    let video = dir.path().join("timeout_video.mp4");
    let timeline = dir.path().join("timeout_video.timeline.jsonl");
    fs_err::write(&video, b"late-video-bytes").unwrap();
    let writer = BufWriter::new(fs_err::File::create(&timeline).unwrap().into_file());
    let (video_sink, video_cb, video_rx) = CallbackHandle::new();
    let id = 9105;
    let tok = 91051;
    test_attach_token(id, tok);
    let state = LateVideoState {
        guard: super::RECORDINGS.track_in_flight(),
        detach: PrivacyDetachGuard::new(id, tok),
        finished: video_rx,
        cb_handle: video_cb,
        video: video.clone(),
        writer,
        seconds: 1.0,
        sound_handoff: None,
        sound_discard: None,
    };
    let worker = std::thread::spawn(move || {
        finalize_late_video(state, Duration::from_secs(2));
    });
    let deadline = Instant::now() + Duration::from_secs(1);
    while video.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !video.exists(),
        "timed-out video must unlink immediately BEFORE deferred delegate completion"
    );
    // Recreating before delegate callback proves delete_on_terminal was also armed.
    fs_err::write(&video, b"recreated-late-video").unwrap();
    video_sink.complete(Ok(()));
    worker.join().unwrap();
    assert!(
        !video.exists(),
        "armed delegate callback must clean recreated video"
    );
    test_clear_display(id, tok);

    // 2. Timed-out sound unlinks immediately BEFORE deferred delegate cleanup finishes.
    let sound = dir.path().join(".timeout_sound.sound.mov");
    fs_err::write(&sound, b"late-sound-bytes").unwrap();
    let (sound_sink, sound_cb, sound_rx) = CallbackHandle::new();
    let stopped = StoppedSound::for_test(sound.clone(), sound_rx, sound_cb, true);
    let (_, _, problem) = finish_sound_with_wait(
        stopped,
        &video,
        None,
        false,
        None,
        Duration::from_millis(15),
    );
    assert!(problem.is_some());
    assert!(
        !sound.exists(),
        "timed-out sound must unlink immediately BEFORE deferred delegate completion"
    );
    fs_err::write(&sound, b"recreated-late-sound").unwrap();
    sound_sink.complete(Ok(()));
    assert!(
        !sound.exists(),
        "armed delegate callback must clean recreated sound"
    );
}

#[test]
fn unconfirmed_sound_stop_during_late_video_cleanup_retains_privacy_fail_closed() {
    use super::completion::SoundHandoff;
    use super::late::{LateVideoState, finalize_late_video, finalize_late_video_with_sound_wait};
    use super::privacy_runtime::{
        PrivacyDetachGuard, compromise_reason, is_attached, test_attach_token, test_clear_display,
    };
    use super::sound::StoppedSound;
    use parking_lot::{Condvar, Mutex};
    use std::io::BufWriter;
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();

    // Case A: hung/abandoned sound worker -> fail closed and retain privacy tracking.
    let video_a = dir.path().join("abandoned_sound.mp4");
    let timeline_a = dir.path().join("abandoned_sound.timeline.jsonl");
    fs_err::write(&video_a, b"video-a").unwrap();
    let writer_a = BufWriter::new(fs_err::File::create(&timeline_a).unwrap().into_file());
    let (video_sink_a, video_cb_a, video_rx_a) = CallbackHandle::new();
    let slot_a = Arc::new((Mutex::new(SoundHandoff::Abandoned(None)), Condvar::new()));
    let id_a = 9106;
    let tok_a = 91061;
    test_attach_token(id_a, tok_a);
    video_sink_a.complete(Ok(()));
    finalize_late_video(
        LateVideoState {
            guard: super::RECORDINGS.track_in_flight(),
            detach: PrivacyDetachGuard::new(id_a, tok_a),
            finished: video_rx_a,
            cb_handle: video_cb_a,
            video: video_a.clone(),
            writer: writer_a,
            seconds: 1.0,
            sound_handoff: Some(slot_a.clone()),
            sound_discard: None,
        },
        Duration::from_secs(1),
    );
    assert!(!video_a.exists());
    assert!(
        is_attached(id_a, tok_a),
        "privacy tracking must remain attached when sound worker is abandoned/hung"
    );
    assert!(compromise_reason(id_a, tok_a).is_some());
    assert!(matches!(
        *slot_a.0.lock(),
        SoundHandoff::Abandoned(Some((9106, 91061)))
    ));
    test_clear_display(id_a, tok_a);

    // Case B: sound worker returned capture_stop_confirmed=false and delegate
    // has not terminated -> retain privacy until sound delegate terminates.
    let video_b = dir.path().join("unconfirmed_sound.mp4");
    let sound_b = dir.path().join(".unconfirmed_sound.sound.mov");
    let timeline_b = dir.path().join("unconfirmed_sound.timeline.jsonl");
    fs_err::write(&video_b, b"video-b").unwrap();
    fs_err::write(&sound_b, b"sound-b").unwrap();
    let writer_b = BufWriter::new(fs_err::File::create(&timeline_b).unwrap().into_file());
    let (video_sink_b, video_cb_b, video_rx_b) = CallbackHandle::new();
    let (sound_sink_b, sound_cb_b, sound_rx_b) = CallbackHandle::new();
    let slot_b = Arc::new((
        Mutex::new(SoundHandoff::Ready(StoppedSound::for_test(
            sound_b.clone(),
            sound_rx_b,
            sound_cb_b,
            false,
        ))),
        Condvar::new(),
    ));
    let id_b = 9107;
    let tok_b = 91071;
    test_attach_token(id_b, tok_b);
    video_sink_b.complete(Ok(()));
    finalize_late_video_with_sound_wait(
        LateVideoState {
            guard: super::RECORDINGS.track_in_flight(),
            detach: PrivacyDetachGuard::new(id_b, tok_b),
            finished: video_rx_b,
            cb_handle: video_cb_b,
            video: video_b.clone(),
            writer: writer_b,
            seconds: 1.0,
            sound_handoff: Some(slot_b),
            sound_discard: None,
        },
        Duration::from_secs(1),
        Duration::from_millis(15),
    );
    assert!(!video_b.exists());
    assert!(!sound_b.exists());
    assert!(
        is_attached(id_b, tok_b),
        "privacy tracking must remain attached until unconfirmed sound delegate terminates"
    );
    assert!(compromise_reason(id_b, tok_b).is_some());
    sound_sink_b.complete(Ok(()));
    let deadline = Instant::now() + Duration::from_secs(1);
    while is_attached(id_b, tok_b) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !is_attached(id_b, tok_b),
        "privacy detaches once the deferred sound delegate confirms termination"
    );
    test_clear_display(id_b, tok_b);
}

fn test_done(video: std::path::PathBuf, timeline: std::path::PathBuf, seconds: f64) -> super::Done {
    super::Done {
        codec: "hvc1",
        video,
        timeline,
        seconds,
        actions: 0,
        problem: None,
        heard: Vec::new(),
        left_out: Vec::new(),
        sound_problem: None,
    }
}

fn run_post_video_bounded(ctx: super::lifecycle::PostVideoStop, msg: &str) -> super::Done {
    let (done_tx, done_rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        done_tx.send(super::lifecycle::finish_post_video(ctx)).ok();
    });
    let done = done_rx.recv_timeout(Duration::from_secs(2)).expect(msg);
    handle.join().unwrap();
    done
}

#[test]
fn discard_for_privacy_with_existing_failure_and_unconfirmed_sound_does_not_deadlock() {
    use super::completion::SoundHandoff;
    use super::lifecycle::PostVideoStop;
    use super::privacy_runtime::{
        MediaDiscard, PrivacyDetachGuard, is_attached, test_attach_target, test_clear_display,
    };
    use super::sound::StoppedSound;
    use parking_lot::{Condvar, Mutex};
    use std::io::BufWriter;
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();

    // Case A: pre-existing `privacy_failure` + video timeout + Abandoned sound.
    // Reenters `fail_closed_privacy` -> `privacy_failure.lock()` without deadlock.
    let video_a = dir.path().join("deadlock_a.mp4");
    let sound_a = dir.path().join(".deadlock_a.sound.mov");
    let timeline_a = dir.path().join("deadlock_a.timeline.jsonl");
    fs_err::write(&video_a, b"video-a").unwrap();
    fs_err::write(&sound_a, b"sound-a").unwrap();
    let writer_a = BufWriter::new(fs_err::File::create(&timeline_a).unwrap().into_file());
    let (video_sink_a, video_cb_a, video_rx_a) = CallbackHandle::new();
    let (_sound_sink_a, sound_cb_a, _sound_rx_a) = CallbackHandle::new();
    let sound_discard_a = MediaDiscard::new(sound_a.clone(), sound_cb_a);
    let privacy_failure_a = Arc::new(Mutex::new(Some("prior Takeover blackout failure".into())));
    let (id_a, tok_a) = (9108, 91081);
    test_attach_target(
        id_a,
        tok_a,
        privacy_failure_a.clone(),
        MediaDiscard::new(video_a.clone(), video_cb_a.clone()),
        Some(sound_discard_a.clone()),
    );
    let slot_a = Arc::new((Mutex::new(SoundHandoff::Abandoned(None)), Condvar::new()));
    let done_a = run_post_video_bounded(
        PostVideoStop {
            id: id_a,
            token: tok_a,
            done: test_done(video_a.clone(), timeline_a, 1.0),
            video_wait: Err(mpsc::RecvTimeoutError::Timeout),
            finished: video_rx_a,
            cb_handle: video_cb_a,
            writer: writer_a,
            video_began: None,
            timeline_failed: false,
            sound_handoff: Some(slot_a),
            sound_discard: Some(sound_discard_a),
            detach: PrivacyDetachGuard::new(id_a, tok_a),
            privacy_failure: privacy_failure_a,
            tracker_failure: None,
        },
        "discard_for_privacy with existing privacy_failure must not deadlock",
    );
    assert_eq!(
        done_a.problem.as_deref(),
        Some("prior Takeover blackout failure")
    );
    assert!(!video_a.exists() && !sound_a.exists());
    assert!(is_attached(id_a, tok_a));
    video_sink_a.complete(Ok(()));
    test_clear_display(id_a, tok_a);

    // Case B: pre-existing `privacy_failure` + unconfirmed sound stop (`!confirmed`).
    let video_b = dir.path().join("deadlock_b.mp4");
    let sound_b = dir.path().join(".deadlock_b.sound.mov");
    let timeline_b = dir.path().join("deadlock_b.timeline.jsonl");
    fs_err::write(&video_b, b"video-b").unwrap();
    fs_err::write(&sound_b, b"sound-b").unwrap();
    let writer_b = BufWriter::new(fs_err::File::create(&timeline_b).unwrap().into_file());
    let (_video_sink_b, video_cb_b, video_rx_b) = CallbackHandle::new();
    let (sound_sink_b, sound_cb_b, sound_rx_b) = CallbackHandle::new();
    sound_sink_b.complete(Ok(()));
    let sound_discard_b = MediaDiscard::new(sound_b.clone(), sound_cb_b.clone());
    let privacy_failure_b = Arc::new(Mutex::new(Some("prior Takeover blackout failure".into())));
    let (id_b, tok_b) = (9109, 91091);
    test_attach_target(
        id_b,
        tok_b,
        privacy_failure_b.clone(),
        MediaDiscard::new(video_b.clone(), video_cb_b.clone()),
        Some(sound_discard_b.clone()),
    );
    let slot_b = Arc::new((
        Mutex::new(SoundHandoff::Ready(StoppedSound::for_test(
            sound_b.clone(),
            sound_rx_b,
            sound_cb_b,
            false,
        ))),
        Condvar::new(),
    ));
    let done_b = run_post_video_bounded(
        PostVideoStop {
            id: id_b,
            token: tok_b,
            done: test_done(video_b.clone(), timeline_b, 1.0),
            video_wait: Ok(Ok(())),
            finished: video_rx_b,
            cb_handle: video_cb_b,
            writer: writer_b,
            video_began: None,
            timeline_failed: false,
            sound_handoff: Some(slot_b),
            sound_discard: Some(sound_discard_b),
            detach: PrivacyDetachGuard::new(id_b, tok_b),
            privacy_failure: privacy_failure_b,
            tracker_failure: None,
        },
        "discard_for_privacy with unconfirmed sound must not deadlock",
    );
    assert!(done_b.problem.is_some());
    assert!(!video_b.exists() && !sound_b.exists());
    test_clear_display(id_b, tok_b);
}

#[test]
fn video_timeout_arms_and_unlinks_both_video_and_pending_sound_before_deferred_wait() {
    use super::completion::SoundHandoff;
    use super::lifecycle::{PostVideoStop, finish_post_video};
    use super::privacy_runtime::{
        MediaDiscard, PrivacyDetachGuard, is_attached, test_attach_token, test_clear_display,
    };
    use super::sound::StoppedSound;
    use parking_lot::{Condvar, Mutex};
    use std::io::BufWriter;
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("timeout_both.mp4");
    let sound = dir.path().join(".timeout_both.sound.mov");
    let timeline = dir.path().join("timeout_both.timeline.jsonl");
    fs_err::write(&video, b"pending-video-bytes").unwrap();
    fs_err::write(&sound, b"pending-sound-bytes").unwrap();
    let writer = BufWriter::new(fs_err::File::create(&timeline).unwrap().into_file());

    let (video_sink, video_cb, video_rx) = CallbackHandle::new();
    let (sound_sink, sound_cb, sound_rx) = CallbackHandle::new();
    let slot = Arc::new((Mutex::new(SoundHandoff::Pending), Condvar::new()));
    let id = 9110;
    let tok = 91101;
    test_attach_token(id, tok);

    let done = finish_post_video(PostVideoStop {
        id,
        token: tok,
        done: test_done(video.clone(), timeline, 2.0),
        video_wait: Err(mpsc::RecvTimeoutError::Timeout),
        finished: video_rx,
        cb_handle: video_cb,
        writer,
        video_began: None,
        timeline_failed: false,
        sound_handoff: Some(slot.clone()),
        sound_discard: Some(MediaDiscard::new(sound.clone(), sound_cb.clone())),
        detach: PrivacyDetachGuard::new(id, tok),
        privacy_failure: Arc::new(Mutex::new(None)),
        tracker_failure: None,
    });
    assert!(done.problem.is_some());
    assert!(
        !video.exists(),
        "timed-out video must already be absent BEFORE the 30 s deferred wait completes"
    );
    assert!(
        !sound.exists(),
        "pending sound must already be absent BEFORE the 30 s deferred wait completes"
    );
    assert!(
        is_attached(id, tok),
        "privacy tracking must remain attached while deferred video and pending sound wait"
    );

    // Recreate both files before firing delegate callbacks to prove BOTH
    // delegates were armed before entering the deferred wait.
    fs_err::write(&video, b"late-video-flush").unwrap();
    fs_err::write(&sound, b"late-sound-flush").unwrap();
    video_sink.complete(Ok(()));
    sound_sink.complete(Ok(()));
    assert!(
        !video.exists(),
        "armed video delegate must unlink recreated video"
    );
    assert!(
        !sound.exists(),
        "armed sound delegate must unlink recreated sound"
    );

    {
        let (lock, cv) = &*slot;
        *lock.lock() = SoundHandoff::Ready(StoppedSound::for_test(sound, sound_rx, sound_cb, true));
        cv.notify_all();
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while is_attached(id, tok) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !is_attached(id, tok),
        "privacy detaches once both deferred video and sound finish cleanly"
    );
    assert!(super::RECORDINGS.wait_idle(Duration::from_secs(2)));
    test_clear_display(id, tok);
}
