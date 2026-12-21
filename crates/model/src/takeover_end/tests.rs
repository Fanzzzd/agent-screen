use super::*;
use crate::model::Owner;
use crate::request::{Answer, ControlAsk, Wait};

fn displays() -> Displays<()> {
    let mut d = Displays::default();
    let owner = Owner {
        session_key: "s".into(),
        client: "Codex".into(),
        title: "Sign in".into(),
        connection: 1,
    };
    d.add(7, "d7".into(), (800.0, 600.0), Some(owner), ());
    d.add(8, "d8".into(), (800.0, 600.0), None, ());
    d
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// The user's input on display 7, forwarded under its Takeover as it
/// stands now, with a press `held` after it or not.
fn press(d: &mut Displays<()>, at: Instant, held: bool) -> Vec<Effect> {
    let epoch = d.takeover(7).epoch;
    d.user_input(
        7,
        UserInput {
            at,
            epoch,
            takes_over: false,
            held,
        },
    )
}

fn input(d: &mut Displays<()>, at: Instant) {
    press(d, at, false);
}

fn signal(w: &Watch, now: Instant) -> Option<Signal> {
    w.current(now).map(|c| c.signal)
}

/// A wait finds a signal and tells its agent at once: a look that
/// takes no time.
fn take(w: &mut Watch, now: Instant) -> Option<Current> {
    let found = w.to_hear(now)?;
    w.hear(found.id, now)
}

fn take_on(d: &mut Displays<()>, now: Instant) -> Option<Current> {
    let hearing = Hearing::new(now, None, true);
    match d.wait_step(7, &hearing, now) {
        Step::Look { signal: found, .. } => d.hear_done_signal(7, found.id, now),
        _ => None,
    }
}

/// Whether Agent Screen's own ask, from the user leaving the Viewer,
/// is open on display 7.
fn left_ask(d: &Displays<()>) -> bool {
    d.get(7)
        .unwrap()
        .requests
        .control()
        .is_some_and(|(_, left)| left)
}

fn waiter(d: &mut Displays<()>) -> futures_channel::oneshot::Receiver<crate::request::Woken> {
    let Wait::Later(rx) = d.wait_for_control(7) else {
        panic!("a Takeover waits");
    };
    rx
}

#[test]
fn no_signal_until_the_viewer_leaves_or_the_user_goes_quiet() {
    let t = crate::test_instant();
    let mut w = Watch::default();
    assert_eq!(w.current(t + secs(600)), None, "never touched, never idle");
    w.input(t);
    assert_eq!(w.current(t + secs(19)), None);
    assert_eq!(signal(&w, t + IDLE_DONE), Some(Signal::Idle));
    w.input(t + secs(25));
    assert_eq!(w.current(t + secs(30)), None, "input withdraws it");
    w.viewer_left(t + secs(30), Departure::Collapsed);
    assert_eq!(signal(&w, t + secs(30)), Some(Signal::ViewerClosed));
}

/// GH#352 review 1: reopening the Viewer withdraws the signal, and an
/// old input can't make an idle one the moment the user is back.
#[test]
fn coming_back_withdraws_the_signal_and_starts_the_quiet_over() {
    let t = crate::test_instant();
    let mut w = Watch::default();
    w.input(t);
    w.viewer_left(t, Departure::Collapsed);
    let heard = take(&mut w, t + secs(30)).unwrap();
    w.viewer_back(t + secs(40));
    assert_eq!(w.current(t + secs(40)), None, "no idle from the old input");
    assert_eq!(w.may_resume(heard.id, t + secs(41)), Err(Refused::NoSignal));
    let idle = w.current(t + secs(40) + IDLE_DONE).unwrap();
    assert_eq!(idle.signal, Signal::Idle, "a whole new quiet signals");
    assert_eq!(
        w.may_resume(heard.id, t + secs(40) + IDLE_DONE),
        Err(Refused::Stale),
        "only the signal the agent heard ends it"
    );
}

/// GH#352 review 2: no idle and no resume while the user holds a
/// press, however long the drag.
#[test]
fn a_held_press_is_never_idle_nor_resumed() {
    let t = crate::test_instant();
    let mut w = Watch::default();
    w.press(t, true);
    assert_eq!(w.current(t + secs(60)), None);
    w.left = Some(Signal::ViewerClosed);
    let id = w.current(t + secs(60)).unwrap().id;
    assert_eq!(take(&mut w, t + secs(60)), None, "no wait hears it");
    w.heard = Some(id);
    assert_eq!(
        w.may_resume(id, t + secs(60)),
        Err(Refused::RecentInput(Duration::ZERO))
    );
    // The release starts the quiet.
    let mut w = Watch::default();
    w.press(t, true);
    w.press(t + secs(60), false);
    assert_eq!(w.current(t + secs(70)), None);
    assert_eq!(signal(&w, t + secs(60) + IDLE_DONE), Some(Signal::Idle));
}

/// GH#352 reviews 3 and 4: every way the Viewer leaves ends a press
/// held there, as the user's input that moment; only the user's own
/// collapse or switch signals; a press reported after it holds
/// nothing.
#[test]
fn every_departure_ends_a_held_press_and_only_the_users_signals() {
    let t = crate::test_instant();
    for (how, signal) in [
        (Departure::ByApp, None),
        (Departure::Collapsed, Some(Signal::ViewerClosed)),
        (Departure::Switched, Some(Signal::ViewerSwitched)),
    ] {
        let mut w = Watch::default();
        w.press(t, true);
        let gone = t + secs(60);
        assert_eq!(w.viewer_left(gone, how), signal.is_some(), "{how:?}");
        assert!(!w.held, "{how:?}: the press ends with the Viewer");
        assert_eq!(self::signal(&w, gone), signal, "{how:?}");
        assert_eq!(take(&mut w, gone + secs(4)), None, "{how:?}: the guard");
        w.press(gone, true);
        assert!(!w.held, "{how:?}: a late report holds nothing");
        w.viewer_back(gone + secs(30));
        w.press(gone + secs(31), true);
        assert!(w.held, "{how:?}: back on the display, a press holds");
    }
    assert_eq!(Departure::of(true, false), Departure::Collapsed);
    assert_eq!(Departure::of(true, true), Departure::Switched);
    assert_eq!(Departure::of(false, true), Departure::ByApp);
}

/// The new design (2026-12-02): the user's collapse or switch asks
/// them at once, on a live display in a Takeover only; Let … Continue
/// hands back, and the waiting agent hears the hand-back.
#[test]
fn the_users_leaving_asks_them_at_once() {
    let t = crate::test_instant();
    let mut d = displays();
    assert!(
        !d.note_viewer_left(7, t, Departure::Collapsed),
        "no Takeover"
    );
    assert!(
        d.begin_takeover(8).is_empty(),
        "no Agent Session, no Takeover"
    );
    assert!(!d.note_viewer_left(8, t, Departure::Collapsed));
    d.begin_takeover(7);
    assert!(!d.note_viewer_left(7, t, Departure::ByApp));
    assert!(!left_ask(&d), "the app's own move asks nothing");
    d.note_viewer_back(7, t);
    assert!(d.note_viewer_left(7, t, Departure::Switched));
    assert!(left_ask(&d));
    assert!(
        d.get(7).unwrap().asking().is_some(),
        "the card asks it, beside the Viewer too"
    );
    let mut rx = waiter(&mut d);
    assert!(
        !d.answer(
            7,
            Kind::Control,
            None,
            Answer::Continue,
            crate::test_instant()
        )
        .unwrap()
        .is_empty()
    );
    assert!(!d.get(7).unwrap().takeover);
    assert_eq!(
        rx.try_recv().unwrap().map(|w| w.resolution),
        Some(Resolution::HandedBack)
    );
}

/// Reopening the Viewer withdraws Agent Screen's ask; the agent's own
/// ask takes its place and stays.
#[test]
fn coming_back_withdraws_the_ask_and_the_agents_own_stays() {
    let t = crate::test_instant();
    let mut d = displays();
    d.begin_takeover(7);
    let mut rx = waiter(&mut d);
    d.note_viewer_left(7, t, Departure::Collapsed);
    assert!(d.note_viewer_back(7, t + secs(1)));
    assert!(!d.get(7).unwrap().requests.is_open(Kind::Control));
    assert!(rx.try_recv().unwrap().is_none(), "the wait goes on");
    d.note_viewer_left(7, t + secs(2), Departure::Collapsed);
    assert_eq!(d.request_control(7, "Done?".into()), ControlAsk::Asked);
    assert_eq!(d.get(7).unwrap().requests.control(), Some(("Done?", false)));
    assert!(!d.note_viewer_back(7, t + secs(3)));
    assert!(d.get(7).unwrap().requests.is_open(Kind::Control));
    // With the agent's ask open, leaving opens no second one.
    assert!(!d.note_viewer_left(7, t + secs(4), Departure::Collapsed));
    assert_eq!(
        d.request_control(7, "Done?".into()),
        ControlAsk::AlreadyAsked
    );
}

/// Review r5: input already on its way when the Viewer left drains
/// after it. It keeps the touch guard current but withdraws neither
/// the collapse signal nor a Keep.
#[test]
fn input_draining_after_the_viewer_left_keeps_the_signal_and_keep() {
    let t = crate::test_instant();
    let mut w = Watch::default();
    w.input(t);
    w.viewer_left(t + secs(1), Departure::Collapsed);
    w.input(t + secs(1));
    w.press(t + secs(1), true);
    assert_eq!(
        signal(&w, t + secs(1) + RESUME_GUARD),
        Some(Signal::ViewerClosed),
        "the collapse still stands"
    );
    assert_eq!(w.last_input, Some(t + secs(1)));
    w.viewer_back(t + secs(2));
    w.input(t + secs(2));
    w.keep(t + secs(2));
    w.viewer_left(t + secs(3), Departure::Collapsed);
    w.input(t + secs(3));
    assert!(w.kept.is_some(), "a late input does not undo Keep");
}

/// Review r5: Agent Screen's own card is not the agent's request, so
/// a withdraw leaves it and a timed-out wait is not on it.
#[test]
fn the_agents_withdraw_leaves_agent_screens_card() {
    let t = crate::test_instant();
    let mut d = displays();
    d.begin_takeover(7);
    d.note_viewer_left(7, t, Departure::Collapsed);
    assert!(left_ask(&d));
    assert_eq!(d.waiting_on(7), None);
    assert!(!d.withdraw_control_request(7));
    assert!(left_ask(&d), "the card stays");
}

/// GH#352 reviews 2 and 3: Keep keeps the Takeover and withdraws every
/// signal; no signal, ask or resume comes until fresh input.
#[test]
fn keep_withdraws_every_signal_and_ask_until_fresh_input() {
    let t = crate::test_instant();
    let mut d = displays();
    d.begin_takeover(7);
    input(&mut d, t);
    d.note_viewer_left(7, t, Departure::Collapsed);
    let heard = take_on(&mut d, t + secs(6)).unwrap();
    let mut rx = waiter(&mut d);
    d.answer(7, Kind::Control, None, Answer::Keep, t + secs(6))
        .unwrap();
    assert!(d.get(7).unwrap().takeover);
    assert_eq!(
        rx.try_recv().unwrap().map(|w| w.resolution),
        Some(Resolution::Kept),
        "the waiting agent hears it"
    );
    let later = t + secs(60);
    assert_eq!(d.done_signal(7, later), None);
    assert_eq!(d.agent_resume(7, heard.id, later), Err(Refused::Kept));
    d.note_viewer_back(7, later);
    assert!(
        !d.note_viewer_left(7, later, Departure::Collapsed),
        "no repeat ask"
    );
    assert_eq!(take_on(&mut d, later + IDLE_DONE), None);
    // Fresh input, then a collapse: a new ask and a new signal.
    d.note_viewer_back(7, later);
    input(&mut d, later + secs(1));
    assert!(d.note_viewer_left(7, later + secs(2), Departure::Collapsed));
    let fresh = d.done_signal(7, later + secs(2)).unwrap();
    assert_ne!(fresh.id, heard.id);
    assert_eq!(
        d.agent_resume(7, heard.id, later + secs(9)),
        Err(Refused::Stale)
    );
}

/// GH#352 review 3: a signal inside the guard isn't marked heard; the
/// wait hears it once the guard passes, once per signal.
#[test]
fn each_signal_wakes_one_wait_past_the_guard() {
    let t = crate::test_instant();
    let mut w = Watch::default();
    w.input(t);
    w.viewer_left(t, Departure::Collapsed);
    assert_eq!(take(&mut w, t + secs(4)), None, "within the guard");
    let heard = take(&mut w, t + RESUME_GUARD).unwrap();
    assert_eq!(heard.signal, Signal::ViewerClosed);
    assert_eq!(take(&mut w, t + secs(6)), None, "heard already");
    assert_eq!(
        signal(&w, t + secs(6)),
        Some(Signal::ViewerClosed),
        "it stands"
    );
    // Viewer input comes only with the Viewer back on the display.
    w.viewer_back(t + secs(10));
    w.input(t + secs(10));
    assert_eq!(
        take(&mut w, t + secs(10) + IDLE_DONE).map(|c| c.signal),
        Some(Signal::Idle),
        "new input, then quiet: new news"
    );
}

/// GH#352 review 3, finding 3: the wait keeps its waiter while it
/// looks, so an answer given during the look is its answer; a signal
/// is heard only if it stands after the look, and a dropped look
/// leaves it for the next wait.
#[test]
fn a_signal_is_heard_only_when_it_stands_after_the_look() {
    let t = crate::test_instant();
    let mut d = displays();
    d.begin_takeover(7);
    input(&mut d, t);
    d.note_viewer_left(7, t, Departure::Collapsed);
    let hearing = Hearing::new(t, Some(60.0), true);
    let Step::Look {
        signal: found,
        budget,
    } = d.wait_step(7, &hearing, t + secs(6))
    else {
        panic!("a signal to look at");
    };
    assert_eq!(budget, LOOK_LIMIT);
    assert_eq!(
        d.wait_step(7, &hearing, t + secs(7)),
        Step::Look {
            signal: found,
            budget: LOOK_LIMIT
        }
    );
    d.note_viewer_back(7, t + secs(8));
    assert_eq!(d.hear_done_signal(7, found.id, t + secs(8)), None);
    assert_eq!(
        d.wait_step(7, &hearing, t + secs(8)),
        Step::Sleep(HEAR_EVERY)
    );
    // Leaving again: a new signal; the user's Keep during its look
    // reaches the waiter in place, and the signal is never told.
    d.note_viewer_left(7, t + secs(9), Departure::Collapsed);
    let Step::Look { signal: again, .. } = d.wait_step(7, &hearing, t + secs(9)) else {
        panic!("the new signal");
    };
    assert_ne!(again.id, found.id);
    let mut rx = waiter(&mut d);
    d.answer(7, Kind::Control, None, Answer::Keep, t + secs(9))
        .unwrap();
    assert_eq!(
        rx.try_recv().unwrap().map(|w| w.resolution),
        Some(Resolution::Kept)
    );
    assert_eq!(d.hear_done_signal(7, again.id, t + secs(10)), None);
}

#[test]
fn resume_needs_the_heard_signal_and_no_recent_input() {
    let t = crate::test_instant();
    let mut w = Watch::default();
    assert_eq!(w.may_resume(0, t), Err(Refused::NoSignal));
    w.input(t);
    w.viewer_left(t, Departure::Collapsed);
    let id = w.current(t).unwrap().id;
    assert_eq!(
        w.may_resume(id, t + RESUME_GUARD),
        Err(Refused::Stale),
        "a current id no wait told the agent"
    );
    assert_eq!(take(&mut w, t + RESUME_GUARD).map(|c| c.id), Some(id));
    assert_eq!(w.may_resume(id + 1, t + RESUME_GUARD), Err(Refused::Stale));
    assert_eq!(w.may_resume(id, t + RESUME_GUARD), Ok(Signal::ViewerClosed));
    // Input that drains after the Viewer left keeps the signal, and the
    // guard.
    w.input(t + secs(6));
    assert_eq!(
        w.may_resume(id, t + secs(7)),
        Err(Refused::RecentInput(secs(1)))
    );
}

/// Review of #591: motion, a scroll that takes over, then motion, each
/// waiting for admission: the queue keeps the last motion's time, and
/// the guard runs from it.
#[test]
fn queued_input_keeps_its_latest_time() {
    let t = crate::test_instant();
    let ms = Duration::from_millis;
    let mut d = displays();
    d.begin_takeover(7);
    let on = d.takeover(7).epoch;
    let base = t + secs(10);
    let mut queue = Vec::new();
    assert!(UserInput::enqueue(
        &mut queue,
        7,
        seen(base, on, false, false)
    ));
    assert!(!UserInput::enqueue(
        &mut queue,
        7,
        seen(base + ms(80), on, true, false)
    ));
    UserInput::enqueue(&mut queue, 7, seen(base + ms(120), on, false, false));
    UserInput::enqueue(&mut queue, 7, seen(base + ms(150), on, false, false));
    assert_eq!(queue.len(), 3, "the motion after the scroll coalesces");
    assert_eq!(queue.last().map(|(_, i)| i.at), Some(base + ms(150)));
    for (id, i) in queue {
        d.user_input(id, i);
    }
    assert!(d.note_viewer_left(7, base + ms(200), Departure::Collapsed));
    let again = take_on(&mut d, base + ms(150) + RESUME_GUARD).unwrap();
    assert_eq!(
        d.agent_resume(7, again.id, base + ms(149) + RESUME_GUARD),
        Err(Refused::RecentInput(RESUME_GUARD.saturating_sub(ms(1))))
    );
    assert!(
        d.agent_resume(7, again.id, base + ms(150) + RESUME_GUARD)
            .is_ok()
    );
}

/// Review 2 of #591: a press still waiting when the Viewer leaves is
/// admitted first, as the Shell does, so the departure releases it and
/// the guard runs from the departure, not from the press.
#[test]
fn a_press_waiting_at_departure_holds_until_the_departure() {
    let t = crate::test_instant();
    let ms = Duration::from_millis;
    let mut d = displays();
    d.begin_takeover(7);
    let base = t + secs(10);
    press(&mut d, base, true);
    let gone = base + ms(100);
    assert!(d.note_viewer_left(7, gone, Departure::Collapsed));
    let heard = take_on(&mut d, gone + RESUME_GUARD).unwrap();
    assert_eq!(
        d.agent_resume(7, heard.id, base + ms(99) + RESUME_GUARD),
        Err(Refused::RecentInput(RESUME_GUARD.saturating_sub(ms(1))))
    );
    assert!(d.agent_resume(7, heard.id, gone + RESUME_GUARD).is_ok());
}

/// Rule 3 of the new design: while the ask is up, the agent may still
/// resume on the signal it heard; that ends the Takeover as the
/// hand-back does, and the ask with it. First of the two wins.
#[test]
fn the_agents_resume_ends_the_takeover_and_the_ask() {
    let t = crate::test_instant();
    let mut d = displays();
    assert_eq!(d.agent_resume(7, 0, t), Err(Refused::NotInTakeover));
    d.request_help(7, "Sign in".into(), Vec::new(), true);
    d.begin_takeover(7);
    input(&mut d, t);
    assert!(d.note_viewer_left(7, t, Departure::Collapsed));
    let mut rx = waiter(&mut d);
    let heard = take_on(&mut d, t + secs(6)).unwrap();
    let (signal, effects) = d.agent_resume(7, heard.id, t + secs(6)).unwrap();
    assert_eq!(signal, Signal::ViewerClosed);
    assert!(!effects.is_empty());
    let display = d.get(7).unwrap();
    assert!(!display.takeover && display.asking().is_none());
    assert_eq!(
        rx.try_recv().unwrap().map(|w| w.resolution),
        Some(Resolution::TookOver)
    );
    assert_eq!(
        d.answer(
            7,
            Kind::Control,
            None,
            Answer::Continue,
            crate::test_instant()
        ),
        Err(crate::request::Unanswered::NotOpen),
        "the agent was first"
    );
}

/// GH#352 review 3, finding 1: a signal withdrawn just before the
/// deadline leaves the wait what is left of its time, not a second.
#[test]
fn a_withdrawal_just_before_the_deadline_never_waits_past_it() {
    let t = crate::test_instant();
    let ms = Duration::from_millis;
    let mut d = displays();
    d.begin_takeover(7);
    input(&mut d, t);
    d.note_viewer_left(7, t, Departure::Collapsed);
    let hearing = Hearing::new(t, Some(10.0), true);
    let Step::Look {
        signal: found,
        budget,
    } = d.wait_step(7, &hearing, t + ms(9_700))
    else {
        panic!("a signal to look at");
    };
    assert_eq!(budget, ms(300));
    d.note_viewer_back(7, t + ms(9_800));
    assert_eq!(d.hear_done_signal(7, found.id, t + ms(9_900)), None);
    assert_eq!(
        d.wait_step(7, &hearing, t + ms(9_900)),
        Step::Sleep(ms(100))
    );
    // At exact expiry or after, a standing signal yields TimedOut rather than a fresh Look.
    d.note_viewer_left(7, t + ms(9_950), Departure::Collapsed);
    assert_eq!(
        d.wait_step(7, &hearing, t + ms(9_950)),
        Step::Look {
            signal: d.done_signal(7, t + ms(9_950)).unwrap(),
            budget: ms(50),
        }
    );
    assert_eq!(d.wait_step(7, &hearing, t + ms(10_000)), Step::TimedOut);
    assert_eq!(d.wait_step(7, &hearing, t + ms(10_300)), Step::TimedOut);
}

/// One deadline within the floor and ceiling; an MCP server from
/// before Done Signals sleeps to it and never looks.
#[test]
fn a_wait_has_one_deadline_and_old_servers_never_look() {
    let t = crate::test_instant();
    let mut d = displays();
    let step = |d: &Displays<()>, asked, signals, after| {
        d.wait_step(7, &Hearing::new(t, asked, signals), after)
    };
    assert_eq!(step(&d, Some(0.1), false, t), Step::Sleep(secs(1)));
    assert_eq!(step(&d, Some(0.1), false, t + secs(1)), Step::TimedOut);
    assert_eq!(step(&d, None, false, t), Step::Sleep(secs(100)));
    assert_eq!(step(&d, Some(9_000.0), false, t), Step::Sleep(secs(600)));
    assert_eq!(step(&d, Some(30.0), true, t), Step::Sleep(HEAR_EVERY));
    d.begin_takeover(7);
    input(&mut d, t);
    d.note_viewer_left(7, t, Departure::Collapsed);
    assert_eq!(
        step(&d, Some(60.0), false, t + secs(10)),
        Step::Sleep(secs(50))
    );
    assert!(matches!(
        step(&d, Some(60.0), true, t + secs(10)),
        Step::Look { budget, .. } if budget == LOOK_LIMIT
    ));
    // Non-finite asked timeout falls back cleanly to WAIT_SECONDS.
    assert_eq!(
        Hearing::new(t, Some(f64::NAN), false).remaining(t),
        Duration::from_secs_f64(WAIT_SECONDS)
    );
}

#[test]
fn a_new_takeover_starts_a_new_watch_with_new_ids() {
    let t = crate::test_instant();
    let mut d = displays();
    input(&mut d, t);
    press(&mut d, t, true);
    d.note_viewer_left(7, t, Departure::Collapsed);
    d.begin_takeover(7);
    assert_eq!(
        d.done_signal(7, t + secs(60)),
        None,
        "notes outside count for nothing"
    );
    input(&mut d, t);
    d.note_viewer_left(7, t, Departure::Collapsed);
    let old = d.done_signal(7, t).unwrap();
    d.end_takeover(7);
    d.begin_takeover(7);
    assert_eq!(take_on(&mut d, t + secs(60)), None);
    input(&mut d, t);
    d.note_viewer_left(7, t, Departure::Collapsed);
    let new = d.done_signal(7, t).unwrap();
    assert_ne!(new.id, old.id, "an id from an old Takeover never matches");
}

#[test]
fn signal_tags_round_trip() {
    for s in [Signal::ViewerClosed, Signal::ViewerSwitched, Signal::Idle] {
        assert_eq!(Signal::parse(s.tag()), Some(s));
    }
    assert_eq!(Signal::parse("nope"), None);
}

fn notice(display: DisplayId, reason: &str) -> Notice {
    Notice {
        display,
        agent: "Codex".into(),
        reason: reason.into(),
    }
}

/// GH#352 review 4: a second display's notice waits behind the first,
/// which keeps its whole time.
#[test]
fn notices_queue_per_display_and_each_shows_its_whole_time() {
    let t = crate::test_instant();
    let mut n = Notices::default();
    n.push(notice(1, "a"));
    assert_eq!(n.show(t), Some(t + RESUMED_NOTICE));
    assert_eq!(n.show(t + secs(1)), None, "already showing");
    n.push(notice(2, "b"));
    assert_eq!(n.front().unwrap().display, 1, "the first keeps the card");
    assert!(!n.expire(t + secs(14)));
    assert!(n.expire(t + RESUMED_NOTICE));
    assert_eq!(n.front().unwrap().display, 2);
    assert!(
        !n.expire(t + secs(40)),
        "not shown yet: its time hasn't started"
    );
    assert_eq!(n.show(t + secs(40)), Some(t + secs(40) + RESUMED_NOTICE));
    assert!(n.expire(t + secs(40) + RESUMED_NOTICE));
    assert!(n.is_empty());
}

#[test]
fn a_notice_behind_another_card_waits_and_gets_its_whole_time() {
    let t = crate::test_instant();
    let mut n = Notices::default();
    n.push(notice(1, "a"));
    n.show(t);
    // The Help Card comes up after 10 s.
    n.hide();
    assert!(!n.expire(t + secs(60)), "hidden: never dropped unseen");
    assert_eq!(n.show(t + secs(60)), Some(t + secs(60) + RESUMED_NOTICE));
    assert!(!n.expire(t + secs(70)));
    assert!(n.expire(t + secs(75)));
}

#[test]
fn a_displays_new_notice_replaces_its_old_one_and_dismiss_names_the_display() {
    let t = crate::test_instant();
    let mut n = Notices::default();
    n.push(notice(1, "a"));
    n.push(notice(2, "b"));
    n.show(t);
    n.push(notice(1, "a2"));
    assert_eq!(n.len(), 2);
    assert_eq!(n.front().unwrap().reason, "a2");
    assert_eq!(n.show(t + secs(5)), Some(t + secs(5) + RESUMED_NOTICE));
    assert_eq!(n.dismiss(2).unwrap().reason, "b");
    assert_eq!(n.dismiss(2), None);
    n.retain(|d| d != 1);
    assert!(n.is_empty());
}

fn seen(at: Instant, epoch: u64, takes_over: bool, held: bool) -> UserInput {
    UserInput {
        at,
        epoch,
        takes_over,
        held,
    }
}

/// Input the user made before their Keep, admitted after it, was on its
/// way: Keep stands until input made after it.
#[test]
fn keep_stands_against_input_made_before_it() {
    let t = crate::test_instant();
    let mut d = displays();
    d.begin_takeover(7);
    let on = d.takeover(7).epoch;
    input(&mut d, t);
    d.note_viewer_left(7, t, Departure::Collapsed);
    let heard = take_on(&mut d, t + secs(6)).unwrap();
    d.note_viewer_back(7, t + secs(7));
    assert_eq!(d.request_control(7, "Done?".into()), ControlAsk::Asked);
    d.answer(7, Kind::Control, None, Answer::Keep, t + secs(9))
        .unwrap();
    d.user_input(7, seen(t + secs(8), on, true, false));
    d.note_viewer_left(7, t + secs(10), Departure::Collapsed);
    assert_eq!(d.done_signal(7, t + secs(60)), None, "still kept");
    assert_eq!(
        d.agent_resume(7, heard.id, t + secs(60)),
        Err(Refused::Kept)
    );
    // Input after the Keep ends it.
    d.note_viewer_back(7, t + secs(61));
    d.user_input(7, seen(t + secs(62), on, true, false));
    assert!(d.note_viewer_left(7, t + secs(63), Departure::Collapsed));
    assert!(d.done_signal(7, t + secs(63)).is_some());
}

/// The user's press the Viewer forwarded under a Takeover that the
/// agent's resume or the user's hand-back ended since was meant for
/// that Takeover: it starts no other, and a later one never counts it.
#[test]
fn input_from_a_takeover_that_ended_starts_no_other() {
    let t = crate::test_instant();
    let mut d = displays();
    d.begin_takeover(7);
    let on = d.takeover(7).epoch;
    input(&mut d, t);
    d.note_viewer_left(7, t, Departure::Collapsed);
    let heard = take_on(&mut d, t + secs(6)).unwrap();
    assert!(d.agent_resume(7, heard.id, t + secs(10)).is_ok());
    let late = seen(t + secs(9), on, true, true);
    assert_eq!(d.user_input(7, late), [], "no second Takeover");
    assert!(!d.get(7).unwrap().takeover);
    // The user hands back with a press on its way: the same.
    d.begin_takeover(7);
    let on = d.takeover(7).epoch;
    d.end_takeover(7);
    assert_eq!(d.user_input(7, seen(t + secs(11), on, true, true)), []);
    // A later Takeover never counts input meant for an earlier one.
    d.begin_takeover(7);
    d.user_input(7, seen(t + secs(12), on, false, true));
    assert!(!d.takeover_press_held(7));
}

/// The user's first input takes the display over; the reports the
/// Viewer forwarded before it heard of that Takeover count for it.
#[test]
fn the_first_inputs_reports_count_for_the_takeover_it_started() {
    let t = crate::test_instant();
    let mut d = displays();
    let off = d.takeover(7).epoch;
    d.user_input(7, seen(t, off, false, false));
    assert!(!d.get(7).unwrap().takeover, "motion takes nothing over");
    let started = d.user_input(7, seen(t, off, true, false));
    assert_eq!(
        started,
        [Effect::Takeover {
            display: 7,
            takeover: d.takeover(7),
        }]
    );
    assert!(d.takeover(7).on);
    d.user_input(7, seen(t, off, false, true));
    assert!(d.takeover_press_held(7), "the press counts");
    d.user_input(7, seen(t + secs(1), off, false, false));
    assert!(!d.takeover_press_held(7), "and its release");
}
