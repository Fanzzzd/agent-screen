use super::*;
use crate::access::Authority;
use crate::model::{Displays, EndReason, Owner};
use crate::takeover_end::Takeover;

fn displays() -> Displays<()> {
    let mut d = Displays::default();
    let owner = Owner {
        session_key: "s".into(),
        client: "Codex".into(),
        title: "Book a flight".into(),
        connection: 1,
    };
    d.add(7, "d7".into(), (800.0, 600.0), Some(owner), ());
    d
}

fn window(id: u32) -> NamedWindow {
    NamedWindow {
        target: WindowTarget {
            pid: 40,
            window_id: id,
        },
        app: "Safari".into(),
        title: "United".into(),
    }
}

fn help(d: &mut Displays<()>) -> RequestId {
    match d.request_help(7, "Sign in".into(), vec!["Type the code".into()], true) {
        Some(HelpAsked::Opened(id)) => id,
        asked => panic!("not opened: {asked:?}"),
    }
}

fn wait(d: &mut Displays<()>) -> oneshot::Receiver<Woken> {
    match d.wait_for_control(7) {
        Wait::Later(rx) => rx,
        Wait::Now(w) => panic!("answered at once: {w:?}"),
    }
}

fn now(d: &mut Displays<()>) -> Woken {
    match d.wait_for_control(7) {
        Wait::Now(w) => w,
        Wait::Later(_) => panic!("waits"),
    }
}

fn heard(rx: &mut oneshot::Receiver<Woken>) -> Woken {
    rx.try_recv().unwrap().expect("woken")
}

#[test]
fn continue_answers_help_without_a_takeover() {
    let mut d = displays();
    help(&mut d);
    let mut rx = wait(&mut d);
    assert_eq!(
        d.answer(7, Kind::Help, None, Answer::Continue, crate::test_instant()),
        Ok(Vec::new())
    );
    assert_eq!(
        heard(&mut rx),
        Woken::of(Some(Kind::Help), Resolution::Continue)
    );
    let display = d.get(7).unwrap();
    assert!(!display.takeover && display.requests.help().is_none());
    assert_eq!(now(&mut d).resolution, Resolution::HandedBack);
}

#[test]
fn a_reply_reaches_the_agent_as_typed() {
    let mut d = displays();
    help(&mut d);
    let mut rx = wait(&mut d);
    // Spaces and line breaks too.
    let words = "  The code is 482 913,\nthen pick an aisle seat.  ";
    d.answer(
        7,
        Kind::Help,
        None,
        Answer::Reply(words.into()),
        crate::test_instant(),
    )
    .unwrap();
    let woken = heard(&mut rx);
    assert_eq!(woken.resolution, Resolution::Instructions(words.into()));
    let reply = woken.to_json(false);
    assert_eq!(reply["resolution"], "instructions");
    assert_eq!(reply["request"], "help");
    assert_eq!(reply["text"], words);
    assert_eq!(reply["outcome"], "returned");
}

#[test]
fn an_empty_or_long_reply_changes_nothing() {
    let mut d = displays();
    help(&mut d);
    for text in [" \n ".to_string(), "字".repeat(REPLY_CHARS + 1)] {
        assert_eq!(
            d.answer(
                7,
                Kind::Help,
                None,
                Answer::Reply(text),
                crate::test_instant()
            ),
            Err(Unanswered::Unfit)
        );
    }
    assert_eq!(
        d.answer(7, Kind::Help, None, Answer::Keep, crate::test_instant()),
        Err(Unanswered::Unfit)
    );
    assert!(d.get(7).unwrap().requests.help().is_some());
}

#[test]
fn the_users_handover_answers_help_with_the_window() {
    let mut d = displays();
    help(&mut d);
    let mut rx = wait(&mut d);
    let ticket = d
        .hand_over(7, window(9).target, &Authority::User, None)
        .unwrap();
    assert!(d.commit_hand_over(7, &ticket, Some(window(9))));
    let woken = heard(&mut rx);
    assert_eq!(woken.resolution, Resolution::HandedOver(window(9)));
    let reply = woken.to_json(false);
    assert_eq!(reply["window"]["windowId"], 9);
    assert_eq!(reply["window"]["app"], "Safari");
    assert_eq!(reply["window"]["title"], "United");
    assert!(d.get(7).unwrap().requests.help().is_none());
}

#[test]
fn only_the_users_give_answers_help() {
    let mut d = displays();
    help(&mut d);
    // The agent's placement on the user's word in chat is its own act.
    let ticket = d
        .hand_over(7, window(9).target, &Authority::Once, None)
        .unwrap();
    assert!(d.commit_hand_over(7, &ticket, Some(window(9))));
    assert!(d.get(7).unwrap().requests.help().is_some());
    // A Window Request's Hand Over, a drag or a window opened from a
    // launcher is the user's, but not their Give.
    let ticket = d
        .hand_over(7, window(10).target, &Authority::User, None)
        .unwrap();
    assert!(d.commit_hand_over(7, &ticket, None));
    assert!(d.get(7).unwrap().requests.help().is_some());
}

#[test]
fn during_a_takeover_only_the_hand_back_answers_help() {
    let mut d = displays();
    help(&mut d);
    assert_eq!(
        d.begin_takeover(7),
        [Effect::Takeover {
            display: 7,
            takeover: Takeover { on: true, epoch: 1 }
        }]
    );
    let mut rx = wait(&mut d);
    assert_eq!(
        d.answer(7, Kind::Help, None, Answer::Continue, crate::test_instant()),
        Err(Unanswered::InTakeover)
    );
    let ticket = d
        .hand_over(7, window(9).target, &Authority::User, None)
        .unwrap();
    assert!(d.commit_hand_over(7, &ticket, Some(window(9))));
    assert!(rx.try_recv().unwrap().is_none(), "still waiting");
    assert_eq!(
        d.end_takeover(7),
        [Effect::Takeover {
            display: 7,
            takeover: Takeover {
                on: false,
                epoch: 2
            }
        }]
    );
    assert_eq!(
        heard(&mut rx),
        Woken::of(Some(Kind::Help), Resolution::TookOver)
    );
    assert!(d.get(7).unwrap().requests.help().is_none());
}

#[test]
fn a_takeover_begun_before_the_request_answers_it_at_the_hand_back() {
    let mut d = displays();
    d.begin_takeover(7);
    help(&mut d);
    let mut rx = wait(&mut d);
    d.end_takeover(7);
    assert_eq!(heard(&mut rx).resolution, Resolution::TookOver);
}

#[test]
fn a_plain_hand_back_says_handed_back() {
    let mut d = displays();
    assert_eq!(now(&mut d), Woken::of(None, Resolution::HandedBack));
    d.begin_takeover(7);
    let mut rx = wait(&mut d);
    assert!(d.begin_takeover(7).is_empty(), "already in control");
    d.end_takeover(7);
    assert_eq!(heard(&mut rx), Woken::of(None, Resolution::HandedBack));
    assert!(d.end_takeover(7).is_empty());
}

#[test]
fn a_withdrawal_never_reads_as_the_users_hand_back() {
    let mut d = displays();
    help(&mut d);
    let mut rx = wait(&mut d);
    assert!(d.withdraw_help(7));
    let woken = heard(&mut rx);
    assert_eq!(woken, Woken::of(Some(Kind::Help), Resolution::Withdrawn));
    assert_eq!(woken.to_json(false)["resolution"], "withdrawn");
    assert!(!d.withdraw_help(7), "nothing left to withdraw");

    // In a Takeover the wait goes on for the hand-back.
    help(&mut d);
    d.begin_takeover(7);
    let mut rx = wait(&mut d);
    assert!(d.withdraw_help(7));
    assert!(rx.try_recv().unwrap().is_none());
    d.end_takeover(7);
    assert_eq!(heard(&mut rx), Woken::of(None, Resolution::HandedBack));
}

#[test]
fn an_answer_nobody_waited_for_comes_with_the_next_wait() {
    let mut d = displays();
    help(&mut d);
    // request_help timed out; the user replies afterwards.
    drop(wait(&mut d));
    d.answer(
        7,
        Kind::Help,
        None,
        Answer::Reply("Use the work account".into()),
        crate::test_instant(),
    )
    .unwrap();
    assert_eq!(
        now(&mut d),
        Woken::of(
            Some(Kind::Help),
            Resolution::Instructions("Use the work account".into())
        )
    );
    // Heard once.
    assert_eq!(now(&mut d).resolution, Resolution::HandedBack);
}

#[test]
fn asking_again_hears_the_answer_nobody_heard() {
    let mut d = displays();
    help(&mut d);
    drop(wait(&mut d));
    d.answer(
        7,
        Kind::Help,
        None,
        Answer::Reply("Use the work account".into()),
        crate::test_instant(),
    )
    .unwrap();
    // The agent asks again instead of waiting: it hears the reply, and
    // the user isn't asked twice.
    let asked = d.request_help(7, "Sign in".into(), Vec::new(), true);
    assert_eq!(
        asked,
        Some(HelpAsked::Answered(Woken::of(
            Some(Kind::Help),
            Resolution::Instructions("Use the work account".into())
        )))
    );
    assert!(!d.get(7).unwrap().requests.is_open(Kind::Help));
    help(&mut d);

    // An asker that only understands a Takeover never hears it.
    d.answer(7, Kind::Help, None, Answer::Continue, crate::test_instant())
        .unwrap();
    let asked = d.request_help(7, "Sign in".into(), Vec::new(), false);
    assert!(matches!(asked, Some(HelpAsked::Opened(_))));
    let _rx = wait(&mut d);
}

#[test]
fn a_takeover_wins_over_an_answer_nobody_heard() {
    let mut d = displays();
    help(&mut d);
    drop(wait(&mut d));
    d.answer(7, Kind::Help, None, Answer::Continue, crate::test_instant())
        .unwrap();
    // The user takes over before the agent waits again: the agent must
    // not hear it has control.
    d.begin_takeover(7);
    let mut rx = wait(&mut d);
    assert_eq!(d.waiting_on(7), None);
    let asked = d.request_help(7, "Sign in".into(), Vec::new(), true);
    assert!(matches!(asked, Some(HelpAsked::Opened(_))));
    d.withdraw_help(7);
    // The hand-back answers it: the user took over after Continue.
    d.end_takeover(7);
    assert_eq!(
        heard(&mut rx),
        Woken::of(Some(Kind::Help), Resolution::TookOver)
    );
    assert_eq!(now(&mut d), Woken::of(None, Resolution::HandedBack));
}

#[test]
fn a_takeover_keeps_the_words_or_window_of_an_answer_nobody_heard() {
    let words = "Use the work account";
    for (answer, superseded) in [
        (
            Answer::Reply(words.into()),
            Resolution::Instructions(words.into()),
        ),
        (Answer::Give, Resolution::HandedOver(window(9))),
    ] {
        let mut d = displays();
        help(&mut d);
        drop(wait(&mut d));
        match answer {
            Answer::Give => {
                let ticket = d
                    .hand_over(7, window(9).target, &Authority::User, None)
                    .unwrap();
                assert!(d.commit_hand_over(7, &ticket, Some(window(9))));
            }
            answer => {
                d.answer(7, Kind::Help, None, answer, crate::test_instant())
                    .unwrap();
            }
        }
        d.begin_takeover(7);
        let mut rx = wait(&mut d);
        d.end_takeover(7);
        let woken = heard(&mut rx);
        assert_eq!(woken.resolution, Resolution::TookOver);
        assert_eq!(woken.superseded, Some(superseded.clone()));
        let reply = woken.to_json(false);
        assert_eq!(reply["resolution"], "tookOver");
        assert_eq!(reply["superseded"], superseded.as_str());
        match superseded {
            Resolution::Instructions(_) => assert_eq!(reply["text"], words),
            _ => assert_eq!(reply["window"]["windowId"], 9),
        }
        // Heard once: the next wait has nothing left.
        assert_eq!(now(&mut d), Woken::of(None, Resolution::HandedBack));
    }
}

#[test]
fn an_answer_to_a_replaced_request_changes_nothing() {
    let mut d = displays();
    let first = help(&mut d);
    let second = help(&mut d);
    let mut rx = wait(&mut d);
    assert_eq!(
        d.answer(
            7,
            Kind::Help,
            Some(first),
            Answer::Reply("482913".into()),
            crate::test_instant()
        ),
        Err(Unanswered::NotOpen)
    );
    assert!(rx.try_recv().unwrap().is_none());
    assert_eq!(
        d.answer(
            7,
            Kind::Help,
            Some(second),
            Answer::Continue,
            crate::test_instant()
        ),
        Ok(Vec::new())
    );
    assert_eq!(heard(&mut rx).resolution, Resolution::Continue);
}

#[test]
fn an_old_asker_is_offered_only_a_takeover() {
    let mut d = displays();
    d.request_help(7, "Sign in".into(), Vec::new(), false);
    let mut rx = wait(&mut d);
    let requests = &d.get(7).unwrap().requests;
    assert!(requests.is_open(Kind::Help) && !requests.help_answers());
    for answer in [Answer::Continue, Answer::Reply("482913".into())] {
        assert_eq!(
            d.answer(7, Kind::Help, None, answer, crate::test_instant()),
            Err(Unanswered::Unfit)
        );
    }
    let ticket = d
        .hand_over(7, window(9).target, &Authority::User, None)
        .unwrap();
    assert!(d.commit_hand_over(7, &ticket, Some(window(9))));
    assert!(rx.try_recv().unwrap().is_none());
    d.begin_takeover(7);
    d.end_takeover(7);
    assert_eq!(heard(&mut rx).resolution, Resolution::TookOver);
}

#[test]
fn an_answer_the_agent_relayed_is_not_heard_twice() {
    let mut d = displays();
    help(&mut d);
    d.answer(7, Kind::Help, None, Answer::Continue, crate::test_instant())
        .unwrap();
    d.forget_unheard(7);
    assert_eq!(now(&mut d), Woken::of(None, Resolution::HandedBack));
}

#[test]
fn later_puts_off_one_request_and_a_new_one_shows_again() {
    let mut d = displays();
    let first = help(&mut d);
    assert!(d.put_off_help(7));
    let shown = d.get(7).unwrap().asking().unwrap();
    assert!(shown.put_off && shown.id == first);
    d.recall_help(7);
    assert!(!d.get(7).unwrap().asking().unwrap().put_off);
    // The same reason again is a new request.
    let second = help(&mut d);
    let shown = d.get(7).unwrap().asking().unwrap();
    assert!(second > first && !shown.put_off);
}

#[test]
fn asking_again_replaces_without_waking() {
    let mut d = displays();
    help(&mut d);
    let mut rx = wait(&mut d);
    d.request_help(7, "Enter the code".into(), Vec::new(), true);
    assert!(rx.try_recv().unwrap().is_none());
    assert_eq!(
        d.get(7).unwrap().requests.help(),
        Some(("Enter the code", &[][..]))
    );
}

#[test]
fn control_requests_continue_and_keep() {
    let mut d = displays();
    assert_eq!(d.request_control(7, "Done?".into()), ControlAsk::NotNeeded);
    d.begin_takeover(7);
    assert_eq!(d.request_control(7, "Done?".into()), ControlAsk::Asked);
    assert_eq!(
        d.request_control(7, "Done?".into()),
        ControlAsk::AlreadyAsked
    );
    let mut rx = wait(&mut d);
    assert_eq!(
        d.answer(7, Kind::Control, None, Answer::Keep, crate::test_instant()),
        Ok(Vec::new())
    );
    assert_eq!(
        heard(&mut rx),
        Woken::of(Some(Kind::Control), Resolution::Kept)
    );
    assert!(
        d.get(7).unwrap().takeover,
        "Keep Control leaves the Takeover"
    );

    d.request_control(7, "Done now?".into());
    let mut rx = wait(&mut d);
    let effects = d
        .answer(
            7,
            Kind::Control,
            None,
            Answer::Continue,
            crate::test_instant(),
        )
        .unwrap();
    assert_eq!(
        effects,
        [Effect::Takeover {
            display: 7,
            takeover: Takeover {
                on: false,
                epoch: 2
            }
        }]
    );
    assert_eq!(
        heard(&mut rx),
        Woken::of(Some(Kind::Control), Resolution::HandedBack)
    );
    assert_eq!(
        d.answer(7, Kind::Control, None, Answer::Keep, crate::test_instant()),
        Err(Unanswered::NotOpen)
    );
}

#[test]
fn a_withdrawn_control_request_leaves_the_takeover_and_its_wait() {
    let mut d = displays();
    d.begin_takeover(7);
    d.request_control(7, "Done?".into());
    let mut rx = wait(&mut d);
    assert!(d.withdraw_control_request(7));
    assert!(rx.try_recv().unwrap().is_none());
    assert!(d.get(7).unwrap().takeover);
}

#[test]
fn a_window_request_hears_the_users_answer() {
    let mut d = displays();
    let (_, mut no) = d.request_window(7, window(9), None).unwrap();
    assert_eq!(
        d.answer(7, Kind::Window, None, Answer::Keep, crate::test_instant()),
        Ok(Vec::new())
    );
    assert_eq!(no.try_recv(), Ok(Some(Resolution::Declined)));

    let (_, mut yes) = d.request_window(7, window(9), None).unwrap();
    assert_eq!(
        d.answer(7, Kind::Window, None, Answer::Give, crate::test_instant()),
        Ok(vec![Effect::HandOver {
            display: 7,
            target: window(9).target
        }])
    );
    assert_eq!(yes.try_recv(), Ok(Some(Resolution::HandedOver(window(9)))));
    assert_eq!(
        d.answer(7, Kind::Window, None, Answer::Give, crate::test_instant()),
        Err(Unanswered::NotOpen)
    );
}

#[test]
fn a_window_request_times_out_or_gives_way_on_its_own() {
    let mut d = displays();
    let (first, mut old) = d.request_window(7, window(9), None).unwrap();
    let (second, mut new) = d.request_window(7, window(10), None).unwrap();
    assert_eq!(old.try_recv(), Ok(Some(Resolution::Replaced)));
    let lifetime = d.get(7).unwrap().lifetime;
    assert!(
        !d.end_window_request_in_lifetime(7, lifetime, first, Resolution::TimedOut),
        "the old one ended already"
    );
    assert!(d.end_window_request_in_lifetime(7, lifetime, second, Resolution::TimedOut));
    assert_eq!(new.try_recv(), Ok(Some(Resolution::TimedOut)));
    assert!(d.get(7).unwrap().requests.window().is_none());
}

#[test]
fn every_request_ends_with_its_display() {
    let mut d = displays();
    help(&mut d);
    let (_, mut window_rx) = d.request_window(7, window(9), None).unwrap();
    let mut rx = wait(&mut d);
    d.end(7, EndReason::Finished);
    assert_eq!(window_rx.try_recv(), Ok(Some(Resolution::Ended)));
    let woken = heard(&mut rx);
    assert_eq!(woken.resolution, Resolution::Ended);
    assert_eq!(woken.to_json(true)["resolution"], "closedByUser");
    assert_eq!(woken.to_json(true)["outcome"], "closedByUser");
    let display = d.get(7).unwrap();
    assert!(!display.requests.any_open() && display.asking().is_none());
    assert!(d.request_window(7, window(9), None).is_none());
    assert!(
        d.request_help(7, "Sign in".into(), Vec::new(), true)
            .is_none()
    );
    assert_eq!(now(&mut d).resolution, Resolution::Ended);
}

#[test]
fn what_shows_comes_from_one_rule() {
    let mut d = displays();
    assert!(d.get(7).unwrap().asking().is_none());
    help(&mut d);
    assert_eq!(d.get(7).unwrap().asking().unwrap().kind(), Kind::Help);
    let _asked = d.request_window(7, window(9), None).unwrap();
    assert_eq!(d.get(7).unwrap().asking().unwrap().kind(), Kind::Window);
    d.answer(7, Kind::Window, None, Answer::Keep, crate::test_instant())
        .unwrap();
    // In a Takeover the card leaves the Help Request to the hand-back,
    // but the icon and the notification still show it, and a Control
    // Request shows on the card.
    d.begin_takeover(7);
    assert!(d.get(7).unwrap().asking().is_none());
    assert!(d.get(7).unwrap().open_request(Kind::Help).is_some());
    assert_eq!(d.waiting_on(7), None, "the user is still operating it");
    d.request_control(7, "Done?".into());
    assert_eq!(d.get(7).unwrap().asking().unwrap().kind(), Kind::Control);
    assert_eq!(d.waiting_on(7), Some(Kind::Control));
}

#[test]
fn the_steps_go_with_the_help_request() {
    let mut d = displays();
    help(&mut d);
    d.begin_takeover(7);
    assert_eq!(
        d.get(7).unwrap().requests.help().unwrap().1,
        ["Type the code"]
    );
    d.end_takeover(7);
    assert!(d.get(7).unwrap().requests.help().is_none());
}

#[test]
fn user_display_never_starts_takeover() {
    let mut d = Displays::default();
    let owner = Owner {
        session_key: "s".into(),
        client: "Codex".into(),
        title: "Book a flight".into(),
        connection: 1,
    };
    d.add_user(42, "Main Display".into(), (1440.0, 900.0), owner, ());
    assert!(d.begin_takeover(42).is_empty());
    assert!(!d.get(42).unwrap().takeover);
}

#[test]
fn old_window_request_timer_never_times_out_replacement_display() {
    let mut d = displays();
    let old_lifetime = d.get(7).unwrap().lifetime;
    let (old_req, _rx1) = d.request_window(7, window(9), None).unwrap();
    let _ = d.remove(7);
    d.add(
        7,
        "Agent Screen 2".into(),
        (1920.0, 1080.0),
        Some(Owner {
            session_key: "s2".into(),
            client: "Codex".into(),
            title: "Second run".into(),
            connection: 2,
        }),
        (),
    );
    let new_lifetime = d.get(7).unwrap().lifetime;
    assert_ne!(old_lifetime, new_lifetime);
    let (new_req, mut rx2) = d.request_window(7, window(10), None).unwrap();
    assert_eq!(old_req, new_req);
    assert!(
        !d.end_window_request_in_lifetime(7, old_lifetime, old_req, Resolution::TimedOut),
        "timer from ended display lifetime must not expire replacement request"
    );
    assert!(rx2.try_recv().unwrap().is_none());
    assert!(d.end_window_request_in_lifetime(7, new_lifetime, new_req, Resolution::TimedOut));
    assert_eq!(rx2.try_recv().unwrap(), Some(Resolution::TimedOut));
}
