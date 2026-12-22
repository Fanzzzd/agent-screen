use super::*;
use crate::mac::app_turn::hold;
use crate::mac::input::Forwarder;
use agent_screen_model::takeover_end::Takeover;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[test]
fn text_that_stops_partway_says_that_some_went_out() {
    let stop = || ControlError::not_found("no window there");
    assert_eq!(typed_partly(0, 5, stop()).sent, Some(false));
    assert_eq!(typed_partly(3, 5, stop()).sent, Some(true));
    let some_went_out = typed_partly(0, 5, stop().with_sent(true));
    assert_eq!(some_went_out.sent, Some(true));
}

// Name no process on this Mac: a panel's service and its host.
const NOBODY: [i32; 2] = [i32::MAX - 22, i32::MAX - 23];

#[test]
fn a_stopped_run_leaves_the_wait_for_another_sessions_turn_at_once() {
    for taken_over in [false, true] {
        let display = Forwarder::for_display(81);
        let stop = RunStop::default();
        let run = display.clone().for_run(Some(&stop));
        let other = hold(NOBODY[0], 82, What::Keys).unwrap();
        let started = Instant::now();
        let waits = std::thread::spawn(move || hold_unless_stopped(NOBODY, 81, &run).err());
        std::thread::sleep(Duration::from_millis(120));
        assert!(!waits.is_finished(), "the other session has the turn");
        if taken_over {
            display.takeover(Takeover { on: true, epoch: 1 });
        } else {
            stop.ended.store(true, Ordering::Release);
        }
        let end = waits.join().unwrap();
        assert_eq!(end, Some(Stop::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(other);
        // Before any input, so its request waits again or is over, and
        // never `app_busy`.
        let error = turns_refused(end.unwrap(), 81, "the keys", |_| unreachable!());
        assert_eq!((error.code, error.sent), ("takeover", Some(false)));
    }
}

#[test]
fn a_run_that_goes_on_gets_the_turns_once_they_are_free() {
    let pids = [i32::MAX - 32, i32::MAX - 33];
    let run = Forwarder::for_display(83).for_run(Some(&RunStop::default()));
    let other = hold(pids[0], 84, What::Keys).unwrap();
    let waits = std::thread::spawn(move || hold_unless_stopped(pids, 83, &run).map(|h| h.len()));
    std::thread::sleep(Duration::from_millis(60));
    drop(other);
    assert_eq!(waits.join().unwrap(), Ok(2));
}
