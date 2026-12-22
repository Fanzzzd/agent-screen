use super::*;
use crate::mac::app_turn::hold;
use crate::mac::ime::{BorrowOutcome, Typed};
use crate::mac::input::Forwarder;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::app_turn::What;
use agent_screen_model::takeover_end::Takeover;
use std::sync::atomic::Ordering;

#[test]
fn a_withdrawal_cancels_a_borrow_that_still_puts_the_users_app_back() {
    let display = Forwarder::for_display(85);
    let stop = RunStop::default();
    let cancel = cancel(&display.clone().for_run(Some(&stop)));
    let now = || ((cancel.cancelled)(), (cancel.taken_over)());
    assert_eq!(now(), (false, false));
    stop.ended.store(true, Ordering::Release);
    assert_eq!(now(), (true, false));
    display.takeover(Takeover { on: true, epoch: 1 });
    assert_eq!(now(), (true, true));
}

#[test]
fn a_borrow_a_takeover_cut_stays_cut_once_the_user_hands_the_display_back() {
    let display = Forwarder::for_display(88);
    let queued = display
        .clone()
        .for_run(Some(&display.run_stop(Arc::default())));
    let direct = display.clone();
    let borrows = [queued, direct].map(|input| cancel(&input.until_takeover()));
    let now = || {
        borrows
            .each_ref()
            .map(|c| ((c.cancelled)(), (c.taken_over)()))
    };
    assert_eq!(now(), [(false, false); 2]);
    display.takeover(Takeover { on: true, epoch: 1 });
    display.takeover(Takeover {
        on: false,
        epoch: 2,
    });
    assert_eq!(now(), [(true, true); 2]);
    // The next borrow has nothing to do with that Takeover.
    let next = cancel(&display.until_takeover());
    assert!(!(next.cancelled)() && !(next.taken_over)());
}

#[test]
fn a_run_that_ends_while_its_wake_click_waits_for_the_turn_sends_none() {
    // Names no process on this Mac.
    let target = WindowTarget {
        pid: i32::MAX - 34,
        window_id: u32::MAX - 2,
    };
    for taken_over in [false, true] {
        let display = Forwarder::for_display(86);
        let stop = RunStop::default();
        let run = display.clone().for_run(Some(&stop));
        let bounds = Rect::default();
        let other = hold(target.pid, 87, What::Keys).unwrap();
        let started = Instant::now();
        let wake = waker(run.clone(), target, move || Some(bounds));
        let wakes = std::thread::spawn(move || wake(Arc::new(|| false)));
        std::thread::sleep(Duration::from_millis(120));
        assert!(!wakes.is_finished(), "the other session has the turn");
        if taken_over {
            display.takeover(Takeover { on: true, epoch: 1 });
        } else {
            stop.ended.store(true, Ordering::Release);
        }
        wakes.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(other);
        waker(run, target, || unreachable!())(Arc::new(|| false));
    }
}

#[test]
fn a_cancelled_borrow_says_whether_a_key_went_out() {
    let sent = |typed, stopped| {
        let outcome = BorrowOutcome {
            typed,
            restored: true,
        };
        let error = borrow_reply(Ok(outcome), 86, 5, stopped).err().unwrap();
        (error.code, error.sent)
    };
    assert_eq!(sent(Typed::Cancelled(0), false), ("takeover", Some(false)));
    assert_eq!(sent(Typed::Cancelled(3), false), ("takeover", Some(true)));
    assert_eq!(sent(Typed::All, true), ("takeover", Some(true)));
}
