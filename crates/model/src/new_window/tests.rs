use super::*;

/// A scan of an action that started with no window there.
fn scan_from(acted: Instant) -> LateScan {
    LateScan::new(acted, [])
}

#[test]
fn a_late_look_adopts_only_windows_seen_by_the_deadline() {
    let acted = crate::test_instant();
    let at = |ms: u64| acted + Duration::from_millis(ms);
    let mut scan = scan_from(acted);
    scan.observe(at(900), [5]);
    scan.observe(at(2900), [5, 6]);
    // First shown at 3.1 s, after ADR 0007's 3 s: the user's to keep,
    // though the look at 3.25 s finds it.
    scan.observe(at(3100), [5, 6, 7]);
    assert!(scan.may_adopt(5) && scan.may_adopt(6));
    assert!(!scan.may_adopt(7));
    assert!(!scan_from(acted).may_adopt(5));
}

/// An action's readings from its start, as the app makes them: each
/// wakes `late` after it was planned and takes `takes`, sees the ids
/// `shown` says are on screen as it begins, and is dated as it ends.
/// When each began and ended.
fn read_late(
    scan: &mut LateScan,
    late: Duration,
    takes: Duration,
    shown: impl Fn(Duration) -> Vec<u32>,
) -> Vec<(Duration, Duration)> {
    let acted = scan.acted();
    let mut planned = acted;
    let mut made = Vec::new();
    loop {
        let (began, ended) = (planned + late, planned + late + takes);
        scan.observe(ended, shown(began - acted));
        made.push((began - acted, ended - acted));
        match scan.next_reading(ended) {
            Some(next) => planned = next,
            None => return made,
        }
    }
}

/// The same with timers that wake on time and readings that take no
/// time: when each was made.
fn read_through(scan: &mut LateScan, shown: impl Fn(Duration) -> Vec<u32>) -> Vec<Duration> {
    read_late(scan, Duration::ZERO, Duration::ZERO, shown)
        .into_iter()
        .map(|(began, _)| began)
        .collect()
}

/// Ids 5, and 9 from `shows` after the action on.
fn on_screen(shows: Duration) -> impl Fn(Duration) -> Vec<u32> {
    move |at| if at >= shows { vec![5, 9] } else { vec![5] }
}

#[test]
fn the_ids_are_read_from_the_action_and_closely_as_its_3_s_end() {
    let mut scan = scan_from(crate::test_instant());
    let made = read_through(&mut scan, |_| vec![]);
    let us: Vec<u128> = made.iter().map(Duration::as_micros).collect();
    // From the action itself, whatever the settle after it waits for.
    assert_eq!(us[..3], [0, 100_000, 200_000]);
    // Never more than READ_EVERY apart, so a stall can lose only the
    // readings that fall inside it.
    assert!(
        made.windows(2)
            .all(|w| w[1].saturating_sub(w[0]) <= READ_EVERY)
    );
    // The last stretch starts on time and is read every 10 ms, then
    // halfway to the deadline each time, and never past it.
    let last: Vec<u128> = us.iter().copied().filter(|&t| t >= 2_900_000).collect();
    let mut expected: Vec<u128> = (0..=9).map(|i| 2_900_000 + 10_000 * i).collect();
    expected.extend([2_995_000, 2_997_500, 2_998_750, 2_999_375]);
    assert_eq!(last, expected);
    assert_eq!(scan.next_reading(scan.deadline()), None);
    assert_eq!(
        scan.next_reading(scan.deadline() + Duration::from_millis(400)),
        None,
        "a reading that returned late, as while WindowServer changes the displays, is the last"
    );
}

#[test]
fn a_reading_that_ends_late_still_leaves_one_before_the_deadline() {
    let acted = crate::test_instant();
    let at = |us: u64| acted + Duration::from_micros(us);
    let scan = scan_from(acted);
    // The reading planned for 2.99 s ended at 2.991 s: a whole step on
    // is past the 3 s, so the next comes halfway instead of never.
    assert_eq!(scan.next_reading(at(2_991_000)), Some(at(2_995_500)));
    // 11 ms left: a reading 10 ms on would end past the deadline once
    // it woke late.
    assert_eq!(scan.next_reading(at(2_989_000)), Some(at(2_994_500)));
    assert_eq!(scan.next_reading(at(2_999_500)), None);

    // Timers that wake late and readings that take time. With `slow`
    // from a reading's planned time to its end, the last reading that
    // counts begins within twice that and one reading of the
    // deadline, or within LAST_READ_GAP and one reading of it.
    let us = Duration::from_micros;
    for (late, takes) in [
        (us(0), us(200)),
        (us(300), us(700)),
        (us(1000), us(1000)),
        (us(2500), us(500)),
        (us(700), us(3000)),
        (us(4000), us(4000)),
    ] {
        let slow = late + takes;
        let bound = (2 * slow).max(LAST_READ_GAP) + takes;
        let shows = ACTION_WINDOW.saturating_sub(bound);
        let mut scan = scan_from(acted);
        let made = read_late(&mut scan, late, takes, on_screen(shows));
        assert!(
            scan.may_adopt(9),
            "woke {late:?} late, read for {takes:?}: missed a window shown {bound:?} before the deadline"
        );
        // A handful more readings, not a busy loop.
        assert!(made.len() < 60, "{} readings", made.len());
        // A window that showed just past the 3 s never counts, though
        // readings that began in time end after it showed.
        let mut scan = scan_from(acted);
        read_late(&mut scan, late, takes, on_screen(ACTION_WINDOW + us(1)));
        assert!(!scan.may_adopt(9));
        // Nor one a reading saw as it began in time and ended late.
        let mut scan = scan_from(acted);
        scan.observe(acted + ACTION_WINDOW + us(1), [5, 9]);
        assert!(!scan.may_adopt(9));
    }
}

#[test]
fn a_window_shown_late_in_the_3_s_is_the_agents_and_one_after_them_is_not() {
    // A display change made the app show its child 2.95 s after the
    // click instead of 2 s: the one reading at 2.9 s missed it.
    let on_screen = |shows: u64| on_screen(Duration::from_millis(shows));
    let mut scan = scan_from(crate::test_instant());
    read_through(&mut scan, on_screen(2950));
    assert!(scan.may_adopt(9));
    let mut scan = scan_from(crate::test_instant());
    read_through(&mut scan, on_screen(2995));
    assert!(scan.may_adopt(9));
    // ADR 0007's 3 s stay 3 s: a window first shown past them is
    // refused, though the look at 3.25 s finds it.
    let mut scan = scan_from(crate::test_instant());
    read_through(&mut scan, on_screen(3005));
    scan.observe(scan.acted() + Duration::from_millis(3250), [5, 9]);
    assert!(!scan.may_adopt(9));
}

#[test]
fn a_settle_that_waits_out_the_3_s_still_adopts_what_showed_in_them() {
    let acted = crate::test_instant();
    let at = |ms: u64| acted + Duration::from_millis(ms);
    // The display kept changing, so the settle waited its 1.5 s
    // twice: its first look came at 1.5 s and its next at 3.45 s. The
    // child showed at 2 s.
    let mut scan = scan_from(acted);
    scan.observe(at(1500), [5]);
    scan.observe(at(3450), [5, 9]);
    assert!(!scan.may_adopt(9));
    // The readings ran from the action, not from the settle's end.
    read_through(&mut scan, on_screen(Duration::from_millis(2000)));
    assert!(scan.may_adopt(9));
}

#[test]
fn the_last_look_comes_once_after_the_deadline() {
    let acted = crate::test_instant();
    let at = |ms: u64| acted + Duration::from_millis(ms);
    let mut scan = scan_from(acted);
    // The settle's looks ended at 1.9 s: one more at 3.25 s, when a
    // window seen at 2.99 s has finished showing.
    assert_eq!(scan.last_look(at(1900)), Some(at(3250)));
    // The agent settled again after the same action.
    assert_eq!(scan.last_look(at(2400)), None);
    // A settle whose own look already came after that, as a
    // screenshot much later: that look was the last.
    assert_eq!(scan_from(acted).last_look(at(3450)), None);
    assert_eq!(scan_from(acted).last_look(at(3100)), Some(at(3250)));
}

#[test]
fn a_look_delayed_past_the_deadline_still_knows_what_showed_in_time() {
    let acted = crate::test_instant();
    let at = |ms: u64| acted + Duration::from_millis(ms);
    let mut scan = scan_from(acted);
    scan.observe(at(1900), [5]);
    // The child showed at 2.1 s. Another session's new display kept
    // the main thread busy from 2.5 s to 3.3 s, so its next look read
    // the ids only then: too late to count.
    scan.observe(at(3300), [5, 9]);
    assert!(!scan.may_adopt(9));
    // The readings off the main thread saw it at 2.2 s, and a window
    // that showed during the stall at 3.1 s only after the deadline.
    scan.observe(at(2200), [5, 9]);
    scan.observe(at(3100), [5, 9, 12]);
    assert!(scan.may_adopt(9));
    assert!(!scan.may_adopt(12));
}

#[test]
fn a_window_from_before_the_action_is_never_what_it_opened() {
    let acted = crate::test_instant();
    let mut scan = LateScan::new(acted, [5]);
    scan.observe(acted + Duration::from_millis(100), [5, 9]);
    assert!(!scan.may_have_opened(5) && !scan.may_adopt(5));
    assert!(scan.may_have_opened(9) && scan.may_adopt(9));
    assert_eq!(scan.undecided([5, 9]), [9]);
}

#[test]
fn a_decided_window_is_passed_by_and_still_counts_as_the_actions() {
    let acted = crate::test_instant();
    let mut scan = scan_from(acted);
    scan.observe(acted + Duration::from_millis(100), [9]);
    scan.decide([9]);
    assert!(!scan.may_adopt(9) && scan.undecided([9]).is_empty());
    // Another display's launch, asking whose it is, still hears it may be
    // this action's.
    assert!(scan.may_have_opened(9));
}

#[test]
fn a_window_that_shows_between_two_actions_is_still_the_agents() {
    let acted = crate::test_instant();
    let at = |ms| acted + Duration::from_millis(ms);
    let mut first = LateScan::new(acted, [5]);
    first.observe(at(100), [5, 7]);
    first.decide([7]);
    // 9 showed at 180 ms, after the first action's look and before the
    // second action read what was there.
    let mut second = LateScan::new(at(200), [5, 7, 9]).following(&first);
    second.observe(at(300), [5, 7, 9]);
    assert_eq!(second.undecided([5, 7, 9]), [9]);
    assert!(second.may_adopt(9) && !second.may_adopt(7) && !second.may_adopt(5));
    // The user's press 2.9 s before the first action still counts.
    assert_eq!(second.since(9), acted);
    // Past the first action's time, the window may be the user's.
    let mut late = LateScan::new(at(3100), [5, 7, 9]).following(&first);
    late.observe(at(3200), [5, 7, 9]);
    assert!(!late.may_adopt(9));
}

#[test]
fn a_window_no_look_decides_leaves_later_windows_their_own_start() {
    let acted = crate::test_instant();
    let at = |ms| acted + Duration::from_millis(ms);
    // 9 is another app's window, which no look ever decides.
    let first = LateScan::new(acted, [5]);
    let second = LateScan::new(at(2000), [5, 9]).following(&first);
    let mut third = LateScan::new(at(2900), [5, 9, 11]).following(&second);
    third.observe(at(3000), [5, 9, 11, 13]);
    assert_eq!(
        [9, 11, 13].map(|id| third.since(id)),
        [acted, at(2000), at(2900)]
    );
    // Past its own action's time 9 is no longer carried, and 11 still is.
    let mut fourth = LateScan::new(at(4000), [5, 9, 11, 13]).following(&third);
    fourth.observe(at(4100), [5, 9, 11, 13]);
    assert!(!fourth.may_adopt(9) && fourth.may_adopt(11));
    assert_eq!(fourth.since(11), at(2000));
}

#[test]
fn a_newer_action_supersedes_a_scan_before_it_moves_anything() {
    let acted = crate::test_instant();
    let scan = scan_from(acted);
    assert!(scan.current(Some(acted)));
    // The agent acted again during the press lookup: the older scan
    // claims and moves nothing.
    let newer = scan_from(acted + Duration::from_millis(1200));
    assert!(!scan.current(Some(newer.acted())));
    assert!(!scan.current(None));
}

#[test]
fn an_adopted_window_that_closes_is_not_replaced_by_another_of_its_app() {
    // The late child closed while it moved: the user's older document
    // of the same app stays where it is.
    assert_eq!(next(Follow::Exact, true, Some(7)), Next::Stop);
    assert_eq!(next(Follow::Exact, true, None::<u32>), Next::Stop);
    assert_eq!(next(Follow::Exact, false, Some(7)), Next::Keep);
    // A launched app's import window gives way to its document.
    assert_eq!(next(Follow::App, true, Some(7)), Next::Switch(7));
    assert_eq!(next(Follow::App, false, Some(7)), Next::Keep);
    assert_eq!(next(Follow::App, true, None::<u32>), Next::Keep);
}

#[test]
fn a_late_window_is_the_agents_only_with_no_press_since_its_action() {
    let acted = crate::test_instant();
    let at = |ms: u64| acted + Duration::from_millis(ms);
    let before = |ms: u64| acted.checked_sub(Duration::from_millis(ms)).unwrap();
    // The child window 2 s after the agent's click, found by the look
    // at 3.25 s: nobody pressed anything.
    assert!(adopts(acted, at(3250), &[]));
    // A press as the agent acted counts; one long before doesn't.
    assert!(
        !adopts(acted, at(3250), &[acted]),
        "pressed as the agent acted"
    );
    assert!(adopts(acted, at(3250), &[before(5750)]));
    // The user's Command-N 0.5 s before the click, their document at
    // 2.9 s: it stays with them.
    assert!(!adopts(acted, at(3250), &[before(500)]));
    assert!(!adopts(acted, at(3250), &[before(2900)]));
    assert!(adopts(acted, at(3250), &[before(3100)]));
    // The user's Command-N 0.2 s after the click: the window that
    // showed at 2 s may be theirs.
    assert!(!adopts(acted, at(3250), &[at(200)]));
    // A press in the 3 s before an early look counts too.
    assert!(!adopts(acted, at(800), &[before(1700)]));
    assert!(!adopts(acted, at(800), &[before(2700)]));
    assert!(adopts(acted, at(800), &[before(3500)]));
}

#[test]
fn a_slow_lookup_does_not_move_a_press_before_the_action() {
    // The look began at 3.25 s; reading the presses took 2 s more. The
    // Command-N 0.2 s after the action is still after it, and a press
    // that came during the slow lookup counts too.
    let acted = crate::test_instant();
    let at = |ms: u64| acted + Duration::from_millis(ms);
    let look = at(3250);
    assert!(!adopts(acted, look, &[at(200)]));
    assert!(!adopts(acted, look, &[at(4500)]));
    // The verdict depends on the instants alone, not on when it's asked.
    #[expect(
        clippy::disallowed_methods,
        reason = "unit test confirms adopts depends only on passed Instant arguments, not wall time"
    )]
    std::thread::sleep(Duration::from_millis(5));
    assert!(!adopts(acted, look, &[at(200)]));
    assert!(adopts(
        acted,
        look,
        &[acted.checked_sub(Duration::from_millis(3500)).unwrap()]
    ));
}

fn seen(agent: bool, user: bool, only_here: bool) -> Seen {
    Seen {
        agent,
        user,
        only_here,
    }
}

#[test]
fn a_window_is_the_agents_only_when_the_user_did_nothing() {
    assert_eq!(seen(true, false, false).owner(), Owner::Agent);
    assert_eq!(seen(false, true, false).owner(), Owner::User);
    assert_eq!(seen(false, true, true).owner(), Owner::User);
    assert_eq!(
        seen(true, true, true).owner(),
        Owner::Unknown,
        "the user's own click may have made it"
    );
    assert_eq!(
        seen(false, false, false).owner(),
        Owner::Unknown,
        "a slow window, with others of the app on the user's screen, stays placeable"
    );
    assert_eq!(
        seen(false, false, true).owner(),
        Owner::Agent,
        "an app on the display alone makes a window by itself"
    );
}

#[test]
fn another_display_launching_the_app_may_have_made_the_window() {
    let other = |for_app, shows_app| Other { for_app, shows_app };
    assert!(!another_may_have_made(&[]));
    assert!(
        !another_may_have_made(&[other(false, false)]),
        "a display driven in another app made no window of this one"
    );
    assert!(another_may_have_made(&[other(false, true)]));
    assert!(
        another_may_have_made(&[other(false, false), other(true, false)]),
        "two sessions launch the running app at once: the second's window shows on the user's screen before its display has any"
    );
    // The first display's cold start counts it as driven, and all the
    // app's windows are on it, yet the window is the other launch's.
    let racing = Seen::from(true, true, false, || true);
    assert_eq!(racing.owner(), Owner::Unknown);
    assert_eq!(
        watch(On::Elsewhere, false, Role::Window, racing),
        Watch::Undecided,
        "the watch leaves it for the other launch's catch"
    );
    assert_eq!(
        Seen::from(true, false, false, || true),
        seen(true, false, false)
    );
    assert_eq!(
        Seen::from(false, false, false, || true).owner(),
        Owner::Agent,
        "nobody acted and the app is on the display alone (#46)"
    );
}

#[test]
fn a_document_another_display_opens_in_the_running_app_is_left_to_it() {
    // The first display started TextEdit cold and holds all its
    // windows; the second, with no TextEdit window yet, opens a file in
    // it. The document's window shows on the user's screen first.
    let opening = [Other {
        for_app: true,
        shows_app: false,
    }];
    let first = Seen::from(true, another_may_have_made(&opening), false, || true);
    assert_eq!(
        first.owner(),
        Owner::Unknown,
        "the first display's kept catch leaves it where it opened"
    );
    assert_eq!(
        watch(On::Elsewhere, false, Role::Window, first),
        Watch::Undecided,
        "and its cold-start watch doesn't place it"
    );
    // Without the second display's launch noted, the first display
    // took it.
    let unnoted = [Other {
        for_app: false,
        shows_app: false,
    }];
    assert_eq!(
        Seen::from(true, another_may_have_made(&unnoted), false, || true).owner(),
        Owner::Agent
    );
}

#[test]
fn a_launch_marks_its_display_while_it_runs_up_to_the_cold_start() {
    let s = Duration::from_secs;
    let key = (1, 42);
    let mut marks = LaunchMarks::new();
    marks.hold(key, s(100));
    assert!(
        marks.marks(key, s(112)),
        "a large file that took 12 s, past ACTION_WINDOW, is still marked"
    );
    assert!(
        !marks.marks((2, 42), s(112)),
        "another display isn't marked"
    );
    assert!(!marks.marks((1, 7), s(112)), "nor another app");
    assert!(
        !marks.marks(key, s(100) + COLD_START),
        "a launch that never ends loses its mark at the cold start's end"
    );
    let launch = marks.hold(key, s(200));
    marks.release(launch);
    assert!(
        !marks.marks(key, s(201)),
        "the mark ends as the launch ends"
    );
    assert!(LAUNCH_MARK_MAX > ACTION_WINDOW);
}

#[test]
fn two_launches_of_one_app_from_one_display_each_hold_the_mark() {
    let s = Duration::from_secs;
    let key = (1, 42);
    let mut marks = LaunchMarks::new();
    let older = marks.hold(key, s(100));
    let newer = marks.hold(key, s(105));
    assert_eq!(marks.marked(s(106)), vec![key], "one key, listed once");
    marks.release(older);
    assert!(
        marks.marks(key, s(110)),
        "the older watch ending leaves the newer one's document marked"
    );
    marks.release(newer);
    assert!(
        !marks.marks(key, s(110)),
        "the last one ending ends the mark"
    );
    assert!(marks.marked(s(110)).is_empty());
}

#[test]
fn a_late_document_watch_holds_the_mark_from_its_own_start() {
    let s = Duration::from_secs;
    let key = (1, 42);
    let mut marks = LaunchMarks::new();
    let launch = marks.hold(key, s(100));
    // The launch call waited 10 s for the document before handing it
    // to the watch, which then waits up to its own 30 s.
    marks.renew(launch, s(110));
    assert!(
        marks.marks(key, s(100) + COLD_START + s(5)),
        "a document showing late in the watch is still this display's launch"
    );
    assert!(!marks.marks(key, s(110) + COLD_START));
    // A busy app took 40 s to answer before the watch began: the mark
    // lapsed meanwhile, and the watch holds it again.
    let slow = marks.hold(key, s(300));
    assert!(!marks.marks(key, s(340)));
    assert_eq!(marks.renew(slow, s(340)), Some(s(340) + COLD_START));
    assert!(marks.marks(key, s(365)), "the watch is protected again");
    marks.release(slow);
    assert_eq!(
        marks.renew(slow, s(366)),
        None,
        "a released mark stays ended"
    );
    // The user using the app ends its launches' marks for good.
    let launch = marks.hold(key, s(400));
    marks.end(key);
    assert!(!marks.marks(key, s(401)));
    assert_eq!(marks.renew(launch, s(402)), None);
    assert!(!marks.marks(key, s(402)));
}

#[test]
fn a_cold_start_counts_past_the_action_window() {
    // WeCom's main window, 3.4 s after its loading window, which
    // launch_app had answered with, while it had no window elsewhere.
    assert_eq!(
        watch(On::Elsewhere, false, Role::Window, seen(true, false, true)),
        Watch::Place
    );
    // The same with a window of it on the user's screen.
    assert_eq!(
        watch(On::Elsewhere, false, Role::Window, seen(true, false, false)),
        Watch::Place
    );
}

#[test]
fn the_watch_leaves_the_users_windows_to_them() {
    assert_eq!(
        watch(On::Elsewhere, false, Role::Window, seen(false, true, true)),
        Watch::Theirs,
        "a window the user opened in the app is theirs"
    );
    assert_eq!(
        watch(On::Elsewhere, false, Role::Window, seen(true, true, true)),
        Watch::Undecided,
        "a window that opens while both act is moved by no one"
    );
    assert_eq!(
        watch(
            On::Elsewhere,
            false,
            Role::Window,
            seen(false, false, false)
        ),
        Watch::Undecided
    );
}

#[test]
fn the_watch_leaves_what_is_placed_or_decided() {
    let agents = seen(true, false, true);
    assert_eq!(
        watch(On::ThisDisplay, false, Role::Window, agents),
        Watch::Record,
        "caught already, recorded as launched"
    );
    assert_eq!(
        watch(On::OtherDisplay, false, Role::Window, agents),
        Watch::Leave
    );
    for on in [On::ThisDisplay, On::Elsewhere] {
        assert_eq!(
            watch(on, true, Role::Window, agents),
            Watch::Leave,
            "the catch decided it, or the user took the app back"
        );
    }
}

#[test]
fn the_watch_settles_only_what_the_catch_would_take() {
    let agents = seen(true, false, true);
    for on in [On::ThisDisplay, On::Elsewhere] {
        assert_eq!(
            watch(on, false, Role::Other, agents),
            Watch::Leave,
            "a sheet or panel stays where the app puts it"
        );
        assert_eq!(
            watch(on, false, Role::Unanswered, agents),
            Watch::Later,
            "a busy app's window is decided once it answers"
        );
        assert_eq!(watch(on, true, Role::Unanswered, agents), Watch::Leave);
    }
    assert_eq!(
        watch(On::OtherDisplay, false, Role::Unanswered, agents),
        Watch::Leave
    );
}

#[test]
fn the_user_acting_on_the_app_ends_its_cold_start() {
    assert!(
        seen(true, true, false).ends_cold_start(),
        "a window they opened from the Dock as the app started"
    );
    assert!(seen(false, true, true).ends_cold_start());
    assert!(!seen(true, false, true).ends_cold_start());
    assert!(!seen(false, false, true).ends_cold_start());
}

fn tick(elapsed: u64, hidden: bool, shown: bool) -> Tick {
    Tick {
        elapsed: Duration::from_secs(elapsed),
        started: true,
        hidden,
        shown,
        ..Tick::default()
    }
}

#[test]
fn the_watch_moves_a_hidden_app_only_before_it_shows_a_window() {
    assert_eq!(step(tick(5, true, false)), Step::ShowHidden);
    assert_eq!(
        step(tick(5, true, true)),
        Step::Skip,
        "hidden by the user after a window showed, which may be theirs"
    );
    assert_eq!(
        step(Tick {
            theirs: true,
            ..tick(5, true, false)
        }),
        Step::Skip,
        "a window the user made, which the watch hadn't seen yet"
    );
    assert_eq!(step(tick(5, false, false)), Step::Look);
    assert_eq!(step(tick(5, false, true)), Step::Look);
    for hidden in [false, true] {
        for shown in [false, true] {
            for elapsed in [5, 40, 70] {
                assert_eq!(
                    step(Tick {
                        started: false,
                        waiting: true,
                        ..tick(elapsed, hidden, shown)
                    }),
                    Step::Stop,
                    "taken back, or the display ended: all its windows are the user's"
                );
            }
        }
    }
}

#[test]
fn a_window_still_waiting_is_resolved_or_reported() {
    let waiting = |elapsed| Tick {
        waiting: true,
        ..tick(elapsed, false, true)
    };
    assert_eq!(step(tick(31, false, true)), Step::Stop);
    assert_eq!(
        step(waiting(31)),
        Step::Resolve,
        "past the cold start, a window seen in it is still decided"
    );
    assert_eq!(
        step(Tick {
            hidden: true,
            ..waiting(31)
        }),
        Step::Skip
    );
    assert_eq!(
        step(waiting(60)),
        Step::GiveUp,
        "left where it is, and named to the agent"
    );
    assert_eq!(step(tick(60, false, true)), Step::Stop);
}

#[test]
fn a_hidden_app_at_its_deadline_gets_one_recovery_attempt() {
    assert_eq!(step(tick(31, true, false)), Step::Recover);
    assert_eq!(
        step(tick(31, true, true)),
        Step::Recover,
        "a window seen while its app stayed hidden is not a confirmed placement"
    );
    assert_eq!(
        step(Tick {
            waiting: true,
            ..tick(61, true, true)
        }),
        Step::Recover,
        "the app could not describe its hidden window before the resolution deadline"
    );
    assert_eq!(
        step(Tick {
            theirs: true,
            ..tick(31, true, true)
        }),
        Step::Stop,
        "the user hid a placed app or owns its hidden window"
    );
    assert_eq!(
        step(Tick {
            waiting: true,
            theirs: true,
            ..tick(61, true, true)
        }),
        Step::GiveUp,
        "a user's hidden window is still reported, not moved"
    );
    assert_eq!(
        step(Tick {
            started: false,
            ..tick(61, true, false)
        }),
        Step::Stop
    );
    assert_eq!(
        step(Tick {
            waiting: true,
            ..tick(61, false, true)
        }),
        Step::GiveUp,
        "a visible window the app still cannot describe stays reported as before"
    );
}

#[test]
fn a_window_the_app_doesnt_answer_for_is_unanswered() {
    assert_eq!(
        role(Listing::TimedOut),
        Role::Unanswered,
        "AXWindows timed out: not a sheet, a busy app's window"
    );
    assert_eq!(role(Listing::Answered(Some(None))), Role::Unanswered);
    assert_eq!(role(Listing::Failed), Role::Unreadable);
    assert_eq!(role(Listing::Answered(None)), Role::Other);
    assert_eq!(
        role(Listing::Answered(Some(Some("AXWindow")))),
        Role::Window
    );
    assert_eq!(role(Listing::Answered(Some(Some("AXSheet")))), Role::Other);
}

#[test]
fn an_unreadable_window_is_reported_not_moved() {
    let agents = seen(true, false, true);
    assert_eq!(
        watch(On::Elsewhere, false, Role::Unreadable, agents),
        Watch::Undecided
    );
    assert_eq!(
        watch(On::ThisDisplay, false, Role::Unreadable, agents),
        Watch::Leave
    );
}

#[test]
fn the_users_input_while_a_window_waits_counts() {
    let first = seen(true, false, true);
    assert_eq!(
        watch(
            On::Elsewhere,
            false,
            Role::Window,
            first.with_user_now(true)
        ),
        Watch::Undecided,
        "clicked into while the app was busy: not moved from under the pointer"
    );
    assert_eq!(first.with_user_now(false), first);
    let users = seen(false, true, false);
    assert_eq!(users.with_user_now(false), users);
}

#[test]
fn retries_for_a_catch_thin_out() {
    let tries: Vec<u32> = (0..200).filter(|&t| retries_catch(t)).collect();
    assert_eq!(tries, [0, 7, 14, 28, 56, 112]);
}
