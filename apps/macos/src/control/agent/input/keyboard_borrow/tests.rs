use super::super::keyboard::keys_send;
use super::super::sent_by;
use super::*;
use crate::control::agent::queue::front_drive::unsent;
use crate::mac::app_turn::hold;
use crate::mac::ax;
use crate::mac::ime::{BorrowOutcome, Typed};
use crate::mac::input::Forwarder;
use crate::model::{DEFAULT_SIZE, Displays, Rect, WindowTarget};
use crate::numbers::Traffic;
use agent_screen_model::app_turn::What;
use agent_screen_model::ime::MAX_BORROW_KEYS;
use agent_screen_model::input_queue::{Front, FrontMethod, Gate, InputQueue, Status};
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

/// Whether an element read before a Return through the input method may
/// still be acted on, once the Return `ended`.
fn view_holds(ended: &Result<Params, ControlError>) -> bool {
    let traffic = Traffic::default();
    let (mut numbers, named) = ax::chat_field(&traffic);
    let what = keys_send(&[KeyChord::parse("Return").unwrap()]);
    let going = traffic.begin();
    assert!(named.stamp().still().is_err(), "it may go out any time");
    if let Some(what) = sent_by(ended, what) {
        numbers.sent(what);
    }
    drop(going);
    named.stamp().still().is_ok()
}

#[test]
fn a_queued_return_a_takeover_met_in_the_wait_for_quiet_hands_waits_again() {
    let session = crate::model::Owner {
        session_key: "s1".into(),
        client: "Claude".into(),
        title: "Work".into(),
        connection: 1,
    };
    let mut displays = Displays::default();
    let name = "Agent Screen 1".to_string();
    displays.add(7, name, DEFAULT_SIZE, Some(session.clone()), ());
    let mut queue = InputQueue::new(Gate::ASK);
    queue.register(7, &session);
    let owner = queue.owner(7, 1).unwrap();
    let front = Front {
        method: FrontMethod::Key,
        params: json!({ "displayId": 7, "keys": "Return", "viaInputMethod": true }),
        pid: 42,
        app: "Dia".into(),
        look: None,
        element: None,
    };
    let id = queue
        .submit_front(owner, "key Return".into(), "Return in Dia".into(), front)
        .unwrap();
    let mut seat = queue.submitter_seat(id);
    queue.claim_front(id, false, &mut seat).unwrap();
    assert!(still_the_agents(displays.get(7), 7).is_ok());

    let _ = displays.begin_takeover(7);
    queue.takeover(7, true);
    let refused = still_the_agents(displays.get(7), 7).map(|()| Params::new());
    let error = refused.as_ref().unwrap_err();
    assert_eq!((error.code, error.sent), ("takeover", Some(false)));
    assert!(view_holds(&refused));
    assert!(unsent(&refused), "the run is not over for good");
    queue.requeue_front(id);
    assert_eq!(queue.queue.request(id).unwrap().status, Status::Queued);
}

#[test]
fn a_borrow_refused_before_a_key_leaves_the_views_as_they_were() {
    let refused = may_borrow(MAX_BORROW_KEYS + 1, autonomy::Mode::Ask);
    let refused = refused.map(|()| Params::new()).map_err(ControlError::from);
    assert_eq!(refused.as_ref().unwrap_err().sent, Some(false));
    assert!(view_holds(&refused));

    let lost = Unsent::from(ControlError::failed("the window changed"));
    assert!(view_holds(&Err(lost.into())));
    // What an error says went out itself stays.
    let partly = Unsent::from(ControlError::failed("why").with_sent(true));
    assert!(!view_holds(&Err(partly.into())));
}

#[test]
fn a_borrow_that_ended_early_leaves_the_views_only_if_no_key_went_out() {
    let ended = |typed| {
        let restored = true;
        let reply = borrow_reply(Ok(BorrowOutcome { typed, restored }), 86, 5, false);
        view_holds(&reply)
    };
    let early: [fn(usize) -> Typed; 10] = [
        Typed::Halted,
        Typed::Revoked,
        Typed::ModeChanged,
        Typed::Stopped,
        Typed::ObserverLost,
        Typed::HoldLost,
        Typed::TimeLimit,
        Typed::FocusLost,
        Typed::SecureInput,
        Typed::Cancelled,
    ];
    for typed in early {
        assert!(ended(typed(0)), "{:?}", typed(0));
        assert!(!ended(typed(1)), "{:?}", typed(1));
    }
    assert!(!ended(Typed::All));
    let no_focus = Err("the window couldn't take keyboard focus".into());
    assert!(view_holds(&borrow_reply(no_focus, 86, 5, false)));
}
