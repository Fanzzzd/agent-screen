use super::completion::{
    CallbackHandle, MUX_SHUTDOWN_RESERVE, wait_for_terminal_with, writer_deadline_from,
};
use super::state::Shared;
use super::{PartialFiles, SHUTDOWN_WAIT, sanitize_action};
use agent_screen_model::model::DisplayId;
use agent_screen_model::recording_playback::{Size, Support, Timeline, metadata, timeline_end};
use serde_json::{Map, Value, json};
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
fn callback_state_releases_sender_on_timeout_and_unlinks_only_on_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("partial.mov");
    fs_err::write(&file, b"partial").unwrap();

    let (sink, handle, rx) = CallbackHandle::new();
    assert!(!handle.arm_delete(&file));
    assert!(file.exists(), "must not unlink before terminal callback");

    // Timeout releases our channel sender so `rx` immediately disconnects,
    // yet leaves `delete_on_terminal` armed and the file untouched.
    handle.release_sender();
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    assert!(file.exists(), "must still not unlink on timeout");

    // A late terminal callback unlinks the partial file cleanly.
    sink.complete(Ok(()));
    assert!(!file.exists(), "late terminal callback must unlink file");

    // Dropping the delegate's `CallbackSink` while teardown still holds
    // `CallbackHandle` must immediately disconnect `rx` (unstarted output).
    let (unstarted_sink, _handle_alive, unstarted_rx) = CallbackHandle::new();
    drop(unstarted_sink);
    assert!(matches!(
        unstarted_rx.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));

    // On normal terminal completion, the armed file is already unlinked
    // BEFORE `rx` observes `Ok(())`.
    let file2 = dir.path().join("partial2.mov");
    fs_err::write(&file2, b"partial2").unwrap();
    let (sink2, handle2, rx2) = CallbackHandle::new();
    assert!(!handle2.arm_delete(&file2));
    sink2.complete(Ok(()));
    assert!(rx2.try_recv().is_ok());
    assert!(
        !file2.exists(),
        "file must already be unlinked when rx observes terminal signal"
    );

    // Dropping the last `CallbackSink` after `release_sender()` (e.g.
    // delegate deallocating after the 30 s cleanup watcher already exited)
    // must still unlink any armed partial file via `CallbackSinkInner::drop`.
    let file3 = dir.path().join("partial3.mov");
    fs_err::write(&file3, b"partial3").unwrap();
    let (sink3, handle3, _rx3) = CallbackHandle::new();
    assert!(!handle3.arm_delete(&file3));
    handle3.release_sender();
    assert!(file3.exists());
    drop(sink3);
    assert!(
        !file3.exists(),
        "dropping last CallbackSink must unlink armed file even after watcher timeout"
    );
}

#[test]
fn wait_for_terminal_extends_past_interactive_wait_during_shutdown() {
    let (sink, _handle, rx) = CallbackHandle::new();
    let shutdown = Instant::now() + Duration::from_secs(2);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(80));
        sink.complete(Ok(()));
    });
    let outcome = wait_for_terminal_with(&rx, Duration::from_millis(15), || Some(shutdown));
    assert!(matches!(outcome, Ok(Ok(()))));

    // Already-queued completion is collected even at an expired deadline.
    let (sink2, _handle2, rx2) = CallbackHandle::new();
    sink2.complete(Ok(()));
    let past = Instant::now()
        .checked_sub(Duration::from_millis(1))
        .expect("monotonic clock exceeds 1ms");
    let outcome2 = wait_for_terminal_with(&rx2, Duration::ZERO, || Some(past));
    assert!(matches!(outcome2, Ok(Ok(()))));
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

fn params(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn timeline_cases(s: &str) -> [(&'static str, Value, Value); 18] {
    [
        (
            "click",
            json!({"x": 120, "y": 240, "button": "left", "count": 2, "realInput": true, "purpose": s}),
            json!({"action": "click", "x": 120, "y": 240, "button": "left", "count": 2, "realInput": true}),
        ),
        (
            "mouseDown",
            json!({"x": 10, "y": 20, "button": "left", "realInput": false, "purpose": s}),
            json!({"action": "mouseDown", "x": 10, "y": 20, "button": "left", "realInput": false}),
        ),
        (
            "mouseUp",
            json!({"x": 10, "y": 20, "realInput": false, "purpose": s}),
            json!({"action": "mouseUp", "x": 10, "y": 20, "realInput": false}),
        ),
        (
            "move",
            json!({"x": 30, "y": 40, "purpose": s}),
            json!({"action": "move", "x": 30, "y": 40}),
        ),
        (
            "drag",
            json!({"fromX": 1, "fromY": 2, "toX": 3, "toY": 4, "button": "left", "realInput": true, "purpose": s}),
            json!({"action": "drag", "fromX": 1, "fromY": 2, "toX": 3, "toY": 4, "button": "left", "realInput": true}),
        ),
        (
            "scroll",
            json!({"x": 10, "y": 20, "deltaX": 0, "deltaY": -5, "direction": "down", "amount": 5, "purpose": s}),
            json!({"action": "scroll", "x": 10, "y": 20, "deltaX": 0, "deltaY": -5, "direction": "down", "amount": 5}),
        ),
        (
            "type",
            json!({"text": format!("密码{s}"), "viaInputMethod": true, "inputSource": s, "purpose": s}),
            json!({"action": "type", "chars": 2 + s.chars().count(), "viaInputMethod": true}),
        ),
        (
            "key",
            json!({"keys": s, "key": s, "count": 1, "repeat": 2, "viaInputMethod": true, "purpose": s}),
            json!({"action": "key", "count": 1, "repeat": 2, "viaInputMethod": true}),
        ),
        (
            "holdKey",
            json!({"keys": s, "duration": 0.5, "seconds": 0.5, "purpose": s}),
            json!({"action": "holdKey", "duration": 0.5, "seconds": 0.5}),
        ),
        (
            "elementAction",
            json!({"windowId": 7, "element": 3, "action": "set_value", "value": s, "realInput": false, "purpose": s}),
            json!({"action": "elementAction", "windowId": 7, "element": 3, "operation": "set_value", "realInput": false, "chars": s.chars().count()}),
        ),
        (
            "launchApp",
            json!({"app": "Google Chrome", "open": format!("https://example.test/?token={s}"), "url": s, "args": [s], "arguments": [s], "environment": {"SECRET": s}, "path": s}),
            json!({"action": "launchApp", "app": "Google Chrome"}),
        ),
        (
            "placeWindow",
            json!({"windowId": 9, "app": "TextEdit", "x": 10, "y": 20, "width": 600, "height": 400, "userInstruction": s, "purpose": s}),
            json!({"action": "placeWindow", "windowId": 9, "app": "TextEdit", "x": 10, "y": 20, "width": 600, "height": 400}),
        ),
        (
            "requestHelp",
            json!({"reason": s, "steps": [s], "words": s, "answers": true}),
            json!({"action": "requestHelp", "answers": true}),
        ),
        (
            "withdrawHelp",
            json!({"reason": s}),
            json!({"action": "withdrawHelp"}),
        ),
        (
            "requestControl",
            json!({"control": "takeover", "reason": s, "resume": s, "userInstruction": s}),
            json!({"action": "requestControl", "control": "takeover"}),
        ),
        (
            "withdrawControlRequest",
            json!({"reason": s}),
            json!({"action": "withdrawControlRequest"}),
        ),
        (
            "windowAccess",
            json!({"action": "grant", "all": false, "windowId": 5, "userInstruction": s, "apps": [s]}),
            json!({"action": "windowAccess", "operation": "grant", "all": false, "windowId": 5}),
        ),
        (
            "futureUnknownAction",
            json!({"text": s, "x": 10, "reason": s}),
            json!({"action": "futureUnknownAction"}),
        ),
    ]
}

#[test]
fn timeline_sanitizer_allowlists_safe_fields_and_strips_all_secrets() {
    let s = "SECRET_OTP_7391_SENTINEL";
    let size = Size {
        width: 1280.0,
        height: 800.0,
    };
    let mut lines = vec![metadata(size, size, 1.0, "hvc1").to_string()];
    for (action, raw, expected) in timeline_cases(s) {
        let out = sanitize_action(action, &params(raw));
        let line = out.to_string();
        assert!(!line.contains(s), "{action} leaked sentinel: {line}");
        assert_eq!(out, expected, "{action}");
        lines.push(line);
    }
    lines.push(timeline_end(2.0, true).to_string());
    assert_eq!(
        Timeline::parse(Some(&lines.join("\n"))).support,
        Support::Ready
    );

    assert_eq!(
        sanitize_action("click", &params(json!({"x": s, "y": 10, "realInput": s}))),
        json!({"action": "click", "y": 10})
    );
    assert_eq!(
        sanitize_action(
            "type",
            &params(json!({"text": "ab", "viaInputMethod": false}))
        ),
        json!({"action": "type", "chars": 2})
    );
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
    use super::completion::{LateVideoState, SoundHandoff, finalize_late_video};
    use super::privacy_runtime::{PrivacyDetachGuard, is_attached, test_attach_token};
    use super::sound::StoppedSound;
    use parking_lot::{Condvar, Mutex};
    use std::io::BufWriter;
    use std::sync::Arc;

    // Case 1: video completes late while sound is still Pending -> privacy
    // guard MUST stay attached until sound stops, and audio is NEVER merged.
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
    let privacy_failure = Arc::new(Mutex::new(None));

    let id = 9102;
    let tok = 91021;
    test_attach_token(id, tok);
    let state = LateVideoState {
        guard: super::RECORDINGS.track_in_flight(),
        detach: PrivacyDetachGuard::new(id, tok),
        privacy_failure,
        finished: video_rx,
        cb_handle: video_cb,
        video: video.clone(),
        writer,
        seconds: 1.5,
        timeline_failed: false,
        sound_handoff: Some(slot),
    };

    let worker = std::thread::spawn(move || {
        finalize_late_video(state, Duration::from_secs(2));
    });
    video_sink.complete(Ok(()));
    std::thread::sleep(Duration::from_millis(40));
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
    assert_eq!(
        fs_err::read(&video).unwrap(),
        b"original-video-bytes",
        "audio must never be merged into video after a video stop timeout"
    );

    // Case 2: compromised during deferred wait -> both video and sound deleted.
    let video2 = dir.path().join("late_compromised.mp4");
    let sound2 = dir.path().join(".late_compromised.sound.mov");
    let timeline2 = dir.path().join("late_compromised.timeline.jsonl");
    fs_err::write(&video2, b"sensitive-video").unwrap();
    fs_err::write(&sound2, b"sensitive-audio").unwrap();
    let writer2 = BufWriter::new(fs_err::File::create(&timeline2).unwrap().into_file());

    let (video_sink2, video_cb2, video_rx2) = CallbackHandle::new();
    let (sound_sink2, sound_cb2, sound_rx2) = CallbackHandle::new();
    sound_sink2.complete(Ok(()));
    let slot2 = Arc::new((
        Mutex::new(SoundHandoff::Ready(StoppedSound::for_test(
            sound2.clone(),
            sound_rx2,
            sound_cb2,
            true,
        ))),
        Condvar::new(),
    ));
    let tok2 = 91022;
    test_attach_token(id, tok2);
    video_sink2.complete(Ok(()));
    finalize_late_video(
        LateVideoState {
            guard: super::RECORDINGS.track_in_flight(),
            detach: PrivacyDetachGuard::new(id, tok2),
            privacy_failure: Arc::new(Mutex::new(Some("Takeover during deferred stop".into()))),
            finished: video_rx2,
            cb_handle: video_cb2,
            video: video2.clone(),
            writer: writer2,
            seconds: 2.0,
            timeline_failed: false,
            sound_handoff: Some(slot2),
        },
        Duration::from_secs(1),
    );
    assert!(
        !video2.exists(),
        "compromised deferred video must be deleted"
    );
    assert!(
        !sound2.exists(),
        "compromised deferred sound must be deleted"
    );
    assert!(!is_attached(id, tok2));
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
