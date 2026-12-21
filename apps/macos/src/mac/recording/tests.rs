use super::completion::{CallbackHandle, MUX_SHUTDOWN_RESERVE, writer_deadline_from};
use super::state::Shared;
use super::{PartialFiles, SHUTDOWN_WAIT};
use agent_screen_model::model::DisplayId;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const BUSY: &str = "display is already being recorded; stop that recording first";

#[test]
fn overlapping_start_is_rejected_while_starting_and_active() {
    let all: Shared<&str> = Shared::new();
    let first = all.reserve(1).unwrap();
    assert_eq!(all.reserve(1).err().as_deref(), Some(BUSY));
    assert!(all.is_recording(1));
    assert!(all.reserve(2).is_ok(), "another display is free");
    first.promote("one").unwrap();
    assert_eq!(all.reserve(1).err().as_deref(), Some(BUSY));
    assert_eq!(all.with_active(1, |r| *r), Some("one"));
}

#[test]
fn failed_start_frees_its_slot() {
    let all: Shared<&str> = Shared::new();
    {
        let _failed = all.reserve(1).unwrap();
        assert!(all.is_recording(1));
    }
    assert!(!all.is_recording(1));
    assert!(!all.any_active());
    let again = all.reserve(1).unwrap();
    again.promote("two").unwrap();
    drop(again);
    let mut active = all.take(1).unwrap();
    assert_eq!(active.take_recording(), "two");
}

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
fn stop_while_starting_cancels_and_holds_slot_until_cleanup_drops_ticket() {
    let all: Shared<&str> = Shared::new();
    let ticket = all.reserve(1).unwrap();
    assert!(!ticket.is_cancelled());
    // The display ends: `take` cancels the starting slot without taking anything.
    assert!(all.take(1).is_none());
    assert!(ticket.is_cancelled());
    assert!(all.is_recording(1), "slot stays held while start cleans up");
    assert!(all.any_active());
    let torn_down = AtomicUsize::new(0);
    if let Err(recording) = ticket.promote("late") {
        assert_eq!(recording, "late");
        // Still in_flight while teardown runs.
        assert!(!all.wait_idle(Duration::from_millis(10)));
        torn_down.fetch_add(1, Ordering::SeqCst);
    }
    assert_eq!(torn_down.load(Ordering::SeqCst), 1);
    drop(ticket);
    assert!(!all.is_recording(1), "no orphan stays active after cleanup");
    assert!(!all.any_active());
    assert!(all.wait_idle(Duration::from_millis(10)));
    // A new start may follow once cleanup is done.
    assert!(all.reserve(1).is_ok());
}

#[test]
fn owned_take_never_stops_successor_on_reused_display_id() {
    let all: Shared<&str> = Shared::new();
    let t1 = all.reserve(1).unwrap();
    t1.promote("first").unwrap();
    drop(t1);
    // Display ends: main thread takes ownership of "first" synchronously.
    let mut first_pending = all.take(1).unwrap();
    assert!(all.take(1).is_none(), "second end call is a no-op");
    // Display ID 1 is reused and starts a successor recording while "first" is still finalizing.
    let t2 = all.reserve(1).unwrap();
    t2.promote("second").unwrap();
    drop(t2);
    // "first" finishes in the background without touching "second".
    assert_eq!(first_pending.take_recording(), "first");
    drop(first_pending);
    assert_eq!(all.with_active(1, |r| *r), Some("second"));
}

#[test]
fn quit_waits_for_already_finishing_recording_and_any_active_stays_true() {
    let all: Shared<&str> = Shared::new();
    let ticket = all.reserve(1).unwrap();
    ticket.promote("one").unwrap();
    drop(ticket);
    // Manual stop / end_display takes the recording before Quit begins.
    let finishing = all.take(1).unwrap();
    assert!(!all.is_recording(1));
    assert!(
        all.any_active(),
        "Quit must hold while finish() is in flight"
    );
    // Quit calls begin_shutdown() + wait_idle().
    assert!(all.begin_shutdown().is_empty());
    assert!(!all.wait_idle(Duration::from_millis(20)));
    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(finishing);
        });
        assert!(all.wait_idle(Duration::from_secs(5)));
    });
    assert!(!all.any_active());
}

#[test]
fn stop_all_drains_cancels_blocks_and_repeats() {
    let all: Shared<&str> = Shared::new();
    let active = all.reserve(1).unwrap();
    active.promote("one").unwrap();
    drop(active);
    let second = all.reserve(2).unwrap();
    second.promote("two").unwrap();
    drop(second);
    let starting = all.reserve(3).unwrap();

    let mut taken: Vec<(DisplayId, &str)> = all
        .begin_shutdown()
        .into_iter()
        .map(|mut f| (f.id, f.take_recording()))
        .collect();
    taken.sort_unstable();
    assert_eq!(taken, vec![(1, "one"), (2, "two")]);
    assert!(all.reserve(4).is_err(), "no start after shutdown begins");
    assert!(all.with_active(1, |_| ()).is_none());
    assert!(starting.is_cancelled());
    assert!(
        !all.wait_idle(Duration::from_millis(20)),
        "a start is still in flight"
    );
    assert!(starting.promote("late").is_err(), "the start is cancelled");
    drop(starting);
    assert!(all.wait_idle(Duration::from_millis(20)));
    assert!(!all.any_active());
    // A second call, as `on_app_quit` makes, finds nothing and is quick.
    assert!(all.begin_shutdown().is_empty());
    assert!(all.wait_idle(Duration::from_millis(20)));
}

#[test]
fn wait_idle_wakes_when_the_start_ends() {
    let all: Shared<&str> = Shared::new();
    let ticket = all.reserve(1).unwrap();
    assert!(all.begin_shutdown().is_empty());
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            assert!(ticket.promote("late").is_err());
            drop(ticket);
        });
        assert!(all.wait_idle(Duration::from_secs(5)));
    });
}

#[test]
fn timer_only_stops_the_recording_it_was_made_for() {
    let all: Shared<&str> = Shared::new();
    let old = all.reserve(1).unwrap();
    old.promote("old").unwrap();
    let old_token = old.token;
    drop(old);
    let mut taken_old = all.take(1).unwrap();
    assert_eq!(taken_old.take_recording(), "old");
    drop(taken_old);
    let new = all.reserve(1).unwrap();
    new.promote("new").unwrap();
    let new_token = new.token;
    drop(new);
    assert_ne!(old_token, new_token);
    assert!(all.take_token(1, old_token).is_none(), "stale timer");
    assert!(all.is_recording(1));
    let mut taken_new = all.take_token(1, new_token).unwrap();
    assert_eq!(taken_new.take_recording(), "new");
    drop(taken_new);
    assert!(!all.is_recording(1));
}

#[test]
fn shutdown_deadline_is_shared_and_never_blocked_by_active_io_or_deferred_cleanup() {
    let all: Shared<&str> = Shared::new();
    let t = all.reserve(1).unwrap();
    t.promote("one").unwrap();
    drop(t);

    // 1. A stalled `with_active` callback (e.g. native duration read or
    // buffered timeline write) must NOT hold the registry lock or block
    // `begin_shutdown_with` / `wait_idle_until`.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let all_ref = &all;
    std::thread::scope(|scope| {
        scope.spawn(move || {
            all_ref.with_active(1, |_| {
                entered_tx.send(()).ok();
                release_rx.recv().ok();
            });
        });
        entered_rx.recv().unwrap();
        let (taken, deadline) = all.begin_shutdown_with(Duration::from_millis(40));
        assert_eq!(taken.len(), 1);
        // First shutdown wait times out cleanly while the recording is held.
        assert!(!all.wait_idle_until(deadline));
        // Second shutdown call (e.g. `on_app_quit` after terminate timed out)
        // shares the exact same expired deadline and returns immediately.
        let second_start = Instant::now();
        let (taken2, deadline2) = all.begin_shutdown_with(Duration::from_secs(180));
        assert!(taken2.is_empty());
        assert_eq!(deadline2, deadline);
        assert!(!all.wait_idle_until(deadline2));
        assert!(second_start.elapsed() < Duration::from_millis(50));

        release_tx.send(()).ok();
        drop(taken);
    });
    assert!(all.wait_idle(Duration::from_millis(50)));

    // 2. A deferred cleanup watcher's `InFlightGuard` keeps `any_active()`
    // true and holds `wait_idle` until it finishes.
    let guard = all.track_in_flight();
    assert!(all.any_active());
    assert!(!all.wait_idle(Duration::from_millis(15)));
    drop(guard);
    assert!(!all.any_active());
    assert!(all.wait_idle(Duration::from_millis(15)));
}

#[test]
fn in_flight_guard_refuses_release_during_active_shutdown_and_reserves_mux_budget() {
    let all: Shared<&str> = Shared::new();
    let guard = all.track_in_flight();
    let (_active, dl) = all.begin_shutdown_with(SHUTDOWN_WAIT);
    let writer_dl = writer_deadline_from(dl, true);
    assert!(
        dl.saturating_duration_since(writer_dl) >= MUX_SHUTDOWN_RESERVE,
        "writer shutdown deadline must reserve >= MUX_SHUTDOWN_RESERVE for audio muxing"
    );
    // Active shutdown prevents the watcher from dropping `in_flight` on timeout.
    let kept = match guard.finish_unless_shutting_down() {
        Ok(()) => panic!("must not release in_flight while shutdown deadline is active"),
        Err((g, got_dl)) => {
            assert_eq!(got_dl, dl);
            g
        }
    };
    assert!(all.any_active());
    drop(kept);
    assert!(!all.any_active());

    // Without shutdown, `finish_unless_shutting_down` releases cleanly.
    let all2: Shared<&str> = Shared::new();
    let g2 = all2.track_in_flight();
    assert!(g2.finish_unless_shutting_down().is_ok());
    assert!(!all2.any_active());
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
