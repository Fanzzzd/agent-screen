//! The effects' interpreter against a fake macOS that refuses on cue.

mod routing;

use super::effects::{end_locked, recover};
use super::heard::{Focus, KeyTarget, heard, is_activated, key};
use super::os::Os;
use super::tap::{Entry, on_event, try_enter};
use super::watch::tick;
use super::{Activated, Picture, Seen, Shared, user_point};
use crate::mac::real_input::Associated;
use crate::model::{DisplayId, Rect};
use agent_screen_model::passthrough::{Activity, Holder, Input, Leave, Point, State};
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{CGEvent, CGEventField, CGEventType, CGMouseButton};
use std::time::{Duration, Instant};

const D: DisplayId = 7;

fn bounds(_: DisplayId) -> Rect {
    Rect::new(3000.0, 0.0, 1600.0, 1000.0)
}

/// The picture: 800 x 500 at (100, 220), half the display's size.
fn picture() -> Picture {
    Picture {
        window: 1,
        frame: Rect::new(100.0, 200.0, 800.0, 520.0),
        content: [0.0, 20.0, 800.0, 500.0],
        menu_height: 24.0,
        display: D,
        blocked: false,
    }
}

pub(super) fn shared_with(holder: Holder) -> Shared {
    let mut s = Shared::new();
    s.bounds = bounds;
    s.viewer.publish(s.state, [(D, holder)].into());
    s.viewer.paint(s.state, Some(picture()), false, bounds);
    s
}

enum EntryFailure {
    Detach,
    Copy,
}

#[derive(Default)]
struct Fake {
    log: Vec<String>,
    /// How many of the next warps and attaches macOS refuses.
    refuse_warps: u32,
    refuse_attach: u32,
    refuse: Option<EntryFailure>,
    loan: bool,
    borrowing: bool,
    reports: Vec<(DisplayId, bool)>,
    /// What the main thread has yet to run: it never does here.
    main_queue: Vec<DisplayId>,
    /// The agent's input was stopped when each press went.
    delivered_stopped: Vec<bool>,
    forwarder: Option<crate::mac::input::Forwarder>,
}

impl Os for Fake {
    fn loan(&self) -> bool {
        self.loan
    }
    fn borrowing(&self) -> bool {
        self.borrowing
    }
    fn associate(&mut self, connected: bool) -> Associated {
        self.log
            .push(if connected { "attach" } else { "detach" }.into());
        if !connected && matches!(self.refuse, Some(EntryFailure::Detach)) {
            return Associated::Failed;
        }
        if connected && self.refuse_attach > 0 {
            self.refuse_attach -= 1;
            return Associated::Failed;
        }
        Associated::Done
    }
    fn warp(&mut self, p: Point) -> bool {
        self.log.push(format!("warp {},{}", p.x, p.y));
        if self.refuse_warps > 0 {
            self.refuse_warps -= 1;
            return false;
        }
        true
    }
    fn cursor_hidden(&mut self, hide: bool) -> bool {
        self.log.push(if hide { "hide" } else { "show" }.into());
        true
    }
    fn exclude_agent(&mut self, display: DisplayId) {
        self.log.push(format!("exclude {display}"));
        crate::mac::input::user_takes(display);
    }
    fn start_takeover(&mut self, display: DisplayId) {
        self.main_queue.push(display);
    }
    fn set_location(&mut self, _: &CGEvent, p: Point) {
        self.log.push(format!("location {},{}", p.x, p.y));
    }
    fn copy_event(&self, event: &CGEvent) -> Option<CFRetained<CGEvent>> {
        if matches!(self.refuse, Some(EntryFailure::Copy)) {
            return None;
        }
        CGEvent::new_copy(Some(event))
    }
    fn deliver(&mut self, _: &CGEvent, p: Point) {
        self.log.push(format!("deliver {},{}", p.x, p.y));
        let stopped = self
            .forwarder
            .as_ref()
            .is_some_and(crate::mac::input::Forwarder::agent_stopped);
        self.delivered_stopped.push(stopped);
    }
    fn post_move(&mut self, p: Point) {
        self.log.push(format!("move {},{}", p.x, p.y));
    }
    fn draw(&mut self, at: Option<Point>, _: Instant) {
        self.log.push(format!("draw {}", at.is_some()));
    }
    fn report(&mut self, display: DisplayId, held: bool, _: Instant) {
        self.reports.push((display, held));
    }
}

fn mouse(kind: CGEventType, at: (f64, f64)) -> CFRetained<CGEvent> {
    CGEvent::new_mouse_event(None, kind, CGPoint::new(at.0, at.1), CGMouseButton::Left)
        .expect("a mouse event")
}

fn entry(input: Option<Input>, at: Point) -> Entry {
    Entry {
        input,
        at,
        picture: picture(),
        frame: picture().frame,
        held: false,
        locked: false,
    }
}

/// Hover onto the picture at `at` of a display the user operates.
fn hover_in(os: &mut Fake, s: &mut Shared, at: Point) -> Option<bool> {
    let event = mouse(CGEventType::MouseMoved, (at.x, at.y));
    let picture = s.viewer.picture()?;
    let hover = Entry {
        picture,
        frame: picture.frame,
        ..entry(None, at)
    };
    try_enter(
        os,
        s,
        &hover,
        CGEventType::MouseMoved,
        &event,
        Instant::now(),
    )
}

fn has(os: &Fake, line: &str) -> bool {
    os.log.iter().any(|l| l == line)
}

#[test]
fn an_entry_whose_warp_is_refused_is_undone() {
    let mut s = shared_with(Holder::Manual);
    let mut os = Fake {
        refuse_warps: 1,
        ..Fake::default()
    };
    let at = Point::new(300.0, 400.0);
    assert_eq!(hover_in(&mut os, &mut s, at), None, "the event goes on");
    assert!(!s.state.is_on());
    assert!(!s.disassociated && !s.hidden, "{:?}", os.log);
    assert!(has(&os, "attach") && has(&os, "show") && has(&os, "draw false"));
    // The tapped move goes on where it was going, not to the display.
    assert_eq!(os.log.last().map(String::as_str), Some("draw false"));
    assert!(has(&os, "location 300,400"), "{:?}", os.log);
    // The cursor never left, so nothing warps it back.
    assert_eq!(os.log.iter().filter(|l| l.starts_with("warp")).count(), 1);
    assert!(!s.needs_recovery());
}

#[test]
fn a_failed_live_press_warp_falls_back_without_taking_over() {
    let mut s = shared_with(Holder::Live);
    let mut os = Fake {
        refuse_warps: 1,
        ..Fake::default()
    };
    let at = Point::new(300.0, 400.0);
    let event = mouse(CGEventType::LeftMouseDown, (at.x, at.y));
    assert_eq!(
        try_enter(
            &mut os,
            &mut s,
            &entry(Some(Input::Press), at),
            CGEventType::LeftMouseDown,
            &event,
            Instant::now()
        ),
        None
    );
    assert!(os.main_queue.is_empty() && os.delivered_stopped.is_empty());
    assert_eq!(s.stats.enters, 0);
    assert!(!s.state.is_on() && !s.needs_recovery());
}

#[test]
fn an_entry_whose_detach_is_refused_never_warps_or_delivers() {
    let mut s = shared_with(Holder::Live);
    let mut os = Fake {
        refuse: Some(EntryFailure::Detach),
        ..Fake::default()
    };
    let at = Point::new(300.0, 400.0);
    let event = mouse(CGEventType::LeftMouseDown, (at.x, at.y));
    let swallow = try_enter(
        &mut os,
        &mut s,
        &entry(Some(Input::Press), at),
        CGEventType::LeftMouseDown,
        &event,
        Instant::now(),
    );
    assert_eq!(swallow, None, "the press goes on to the Viewer's own path");
    assert!(!s.state.is_on());
    assert!(
        !os.log
            .iter()
            .any(|l| l.starts_with("warp") || l.starts_with("deliver"))
    );
    assert!(os.main_queue.is_empty(), "no Takeover started");
}

#[test]
fn a_refused_reattach_is_retried_until_it_takes() {
    let mut s = shared_with(Holder::Manual);
    let mut os = Fake::default();
    hover_in(&mut os, &mut s, Point::new(300.0, 400.0)).expect("entered");
    os.refuse_attach = 2;
    end_locked(&mut os, &mut s, Leave::InputGrant);
    assert!(!s.state.is_on());
    assert!(s.disassociated, "the mouse is still detached");
    assert!(!s.hidden, "the cursor shows");
    assert!(s.needs_recovery());
    assert_eq!(hover_in(&mut os, &mut s, Point::new(300.0, 400.0)), None);
    // No move posted for a mouse that is still detached.
    assert!(!os.log.iter().any(|l| l.starts_with("move")));
    assert!(recover(&mut os, &mut s), "refused once more");
    assert!(!recover(&mut os, &mut s), "taken");
    assert!(!s.disassociated && !s.needs_recovery());
}

#[test]
fn a_refused_leave_warp_keeps_the_mouse_detached_until_it_lands() {
    let mut s = shared_with(Holder::Manual);
    let mut os = Fake::default();
    hover_in(&mut os, &mut s, Point::new(300.0, 400.0)).expect("entered");
    os.refuse_warps = 1;
    os.log.clear();
    end_locked(&mut os, &mut s, Leave::ScreenLocked);
    assert_eq!(s.pending_warp, Some(Point::new(300.0, 400.0)));
    assert!(
        s.disassociated,
        "the user's motion can't carry the cursor meanwhile"
    );
    assert!(!has(&os, "attach"));
    assert!(!recover(&mut os, &mut s));
    let warp = os.log.iter().rposition(|l| l == "warp 300,400");
    let attach = os.log.iter().rposition(|l| l == "attach");
    assert!(warp < attach && attach.is_some(), "{:?}", os.log);
    assert_eq!(s.pending_warp, None);
}

#[test]
fn a_grant_supersedes_a_pending_return_warp() {
    let mut s = shared_with(Holder::Manual);
    let mut os = Fake::default();
    hover_in(&mut os, &mut s, Point::new(300.0, 400.0)).expect("entered");
    os.refuse_warps = 1;
    end_locked(&mut os, &mut s, Leave::InputGrant);
    os.loan = true;
    os.log.clear();
    assert_eq!(user_point(&s, || (3040.0, 200.0)), (300.0, 400.0));
    assert!(!recover(&mut os, &mut s));
    assert_eq!(os.log, ["attach"]);
}

#[test]
fn a_warp_that_keeps_failing_gives_the_mouse_back() {
    let mut s = shared_with(Holder::Manual);
    let mut os = Fake::default();
    hover_in(&mut os, &mut s, Point::new(300.0, 400.0)).expect("entered");
    os.refuse_warps = u32::MAX;
    end_locked(&mut os, &mut s, Leave::ScreenLocked);
    let mut tries = 0;
    while recover(&mut os, &mut s) {
        tries += 1;
        assert!(tries < 50, "the watch gives up on the warp");
    }
    assert!(!s.disassociated, "the mouse moves the cursor again");
}

#[test]
fn the_agent_stops_before_the_press_arrives_while_the_main_thread_is_busy() {
    let forwarder = crate::mac::input::Forwarder::for_display(D);
    let mut s = shared_with(Holder::Live);
    let mut os = Fake {
        forwarder: Some(forwarder.clone()),
        ..Fake::default()
    };
    let at = Point::new(300.0, 400.0);
    let event = mouse(CGEventType::LeftMouseDown, (at.x, at.y));
    let swallow = try_enter(
        &mut os,
        &mut s,
        &entry(Some(Input::Press), at),
        CGEventType::LeftMouseDown,
        &event,
        Instant::now(),
    );
    assert_eq!(swallow, Some(true));
    // The main thread hasn't run Core's Takeover yet; the agent's input
    // stopped anyway, before the press went.
    assert_eq!(os.main_queue, vec![D]);
    assert_eq!(os.delivered_stopped, vec![true]);
    let exclude = os.log.iter().position(|l| l == "exclude 7");
    let deliver = os.log.iter().position(|l| l.starts_with("deliver"));
    let warp = os.log.iter().position(|l| l.starts_with("warp"));
    assert!(warp < exclude && exclude < deliver, "{:?}", os.log);
    assert!(forwarder.agent_stopped());
    let late = crate::mac::input::Forwarder::for_display(D);
    assert!(late.agent_stopped(), "a queue created while Core is busy");
    assert!(crate::mac::input::acknowledged(D));
    assert!(
        forwarder.agent_stopped(),
        "Core owns the stop until hand-back"
    );
}

#[test]
fn a_loan_that_holds_the_pointer_keeps_passthrough_off() {
    let mut s = shared_with(Holder::Manual);
    let mut os = Fake {
        loan: true,
        ..Fake::default()
    };
    assert_eq!(hover_in(&mut os, &mut s, Point::new(300.0, 400.0)), None);
    assert!(!s.state.is_on() && os.log.is_empty());
}

#[test]
fn a_mode_opened_grant_during_hover_saves_and_restores_the_drawn_pointer() {
    let mut s = shared_with(Holder::Manual);
    let mut os = Fake::default();
    hover_in(&mut os, &mut s, Point::new(300.0, 400.0)).expect("entered");
    // The user moves on the picture: the hidden cursor is on the display.
    let g = s.geometry().expect("geometry");
    let moved = mouse(CGEventType::MouseMoved, (340.0, 430.0));
    // A mouse's own move carries its delta; one posted at a place on the
    // user's screen means that place. Both say 40, 30 here.
    CGEvent::set_double_value_field(Some(&moved), CGEventField::MouseEventDeltaX, 40.0);
    CGEvent::set_double_value_field(Some(&moved), CGEventField::MouseEventDeltaY, 30.0);
    let effects = on_event(
        &mut os,
        &mut s,
        CGEventType::MouseMoved,
        &moved,
        &g,
        Instant::now(),
    );
    super::effects::apply(&mut os, &mut s, &effects, Some(&moved), Instant::now());
    let hidden = s.display_point.expect("the cursor is on the display");
    assert!(bounds(D).contains((hidden.x, hidden.y)));
    // Auto saves where the user sees the pointer, not the hidden cursor.
    let saved = user_point(&s, || (hidden.x, hidden.y));
    assert_eq!(saved, (340.0, 430.0));
    // `arm(true)` ends Passthrough in its turn: the cursor comes back there.
    os.log.clear();
    end_locked(&mut os, &mut s, Leave::InputGrant);
    assert_eq!(os.log.first().map(String::as_str), Some("warp 340,430"));
    assert!(!s.state.is_on() && !s.disassociated && !s.hidden);
    // While the grant holds the pointer nothing enters, and the restore
    // warps to the saved point on the user's screen.
    os.loan = true;
    assert_eq!(hover_in(&mut os, &mut s, Point::new(341.0, 431.0)), None);
    let grant = crate::mac::real_input::Saved {
        pointer: saved,
        front: None,
        window: None,
        main: None,
    };
    os.log.clear();
    grant.restore_pointer(|p| assert!(os.warp(Point::new(p.x, p.y))));
    os.loan = false;
    assert_eq!(os.log, ["warp 340,430"]);
    assert!(!bounds(D).contains(grant.pointer));
    assert_eq!(
        user_point(&s, || (1.0, 2.0)),
        (1.0, 2.0),
        "off, it reads the cursor"
    );
}

#[test]
fn a_borrow_on_another_display_ends_passthrough_and_keeps_it_off() {
    let mut s = shared_with(Holder::Manual);
    let mut os = Fake::default();
    hover_in(&mut os, &mut s, Point::new(300.0, 400.0)).expect("entered");
    // A borrow types to display 8: the keyboard is the whole Mac's.
    let seen = Seen {
        borrow: true,
        ..Seen::default()
    };
    tick(&mut os, &mut s, seen, None);
    assert!(!s.state.is_on());
    assert!(
        s.stats
            .leaves
            .last()
            .is_some_and(|l| l["why"] == "KeyboardBorrow")
    );
    os.borrowing = true;
    assert_eq!(hover_in(&mut os, &mut s, Point::new(300.0, 400.0)), None);
}

#[test]
fn overlapping_borrows_on_two_displays_count_until_both_end() {
    let (first, _) = crate::mac::ime::Borrow::start();
    let (second, _) = crate::mac::ime::Borrow::start();
    drop(first);
    assert!(
        crate::mac::ime::borrowing(),
        "the other display's borrow runs"
    );
    drop(second);
}

#[test]
fn the_watch_hears_buttons_across_events_and_a_forced_end_releases_them() {
    let mut s = shared_with(Holder::Takeover);
    let mut os = Fake::default();
    hover_in(&mut os, &mut s, Point::new(300.0, 400.0)).expect("entered");
    os.reports.clear();
    let t = Instant::now();
    heard(&mut os, &mut s, Activity::Down(0), t);
    heard(
        &mut os,
        &mut s,
        Activity::Scroll,
        t + Duration::from_millis(150),
    );
    heard(
        &mut os,
        &mut s,
        Activity::Down(1),
        t + Duration::from_millis(160),
    );
    heard(
        &mut os,
        &mut s,
        Activity::Up(0),
        t + Duration::from_millis(170),
    );
    assert_eq!(os.reports, vec![(D, true), (D, true), (D, true), (D, true)]);
    // A forced end mid-drag: the release comes after, and never reaches
    // the display, so the watch hears the press end now.
    end_locked(&mut os, &mut s, Leave::ViewerCollapsed);
    assert_eq!(os.reports.last(), Some(&(D, false)));
    assert!(!s.reporter.held());
}

#[test]
fn a_press_on_the_display_is_noted_for_the_app_it_reaches() {
    let mut s = shared_with(Holder::Takeover);
    let mut os = Fake::default();
    hover_in(&mut os, &mut s, Point::new(300.0, 400.0)).expect("entered");
    let t = Instant::now();
    heard(&mut os, &mut s, Activity::Down(0), t);
    let press = s.pressed.expect("a press to resolve");
    assert_eq!(press.display, D);
    assert_eq!(Some(press.point), s.display_point);
}

#[test]
fn only_the_app_the_users_press_reached_counts_as_theirs() {
    let mut s = shared_with(Holder::Review);
    let t = Instant::now();
    s.activated = Some(Activated { at: t, pid: 42 });
    assert!(is_activated(&s, 42, t + Duration::from_millis(500)));
    assert!(
        !is_activated(&s, 43, t),
        "an agent's app on another display"
    );
    assert!(
        !is_activated(&s, 42, t + Duration::from_secs(3)),
        "too long ago"
    );
}

#[test]
fn ax_timeout_after_a_same_process_focus_switch_never_uses_the_clicked_display() {
    let mut s = shared_with(Holder::Takeover);
    let mut os = Fake::default();
    let t = Instant::now();
    s.activated = Some(Activated { at: t, pid: 42 });
    assert!(is_activated(&s, 42, t));
    assert_eq!(
        key(&s, Focus::Window((3300.0, 400.0))),
        KeyTarget::Display(D)
    );
    assert_eq!(key(&s, Focus::Window((200.0, 100.0))), KeyTarget::Elsewhere);
    assert_eq!(key(&s, Focus::Unknown), KeyTarget::Unknown);
    hover_in(&mut os, &mut s, Point::new(300.0, 400.0)).expect("entered");
    assert_eq!(key(&s, Focus::None), KeyTarget::Elsewhere);
    assert_eq!(key(&s, Focus::Unknown), KeyTarget::Unknown);
    assert!(matches!(s.state, State::On { .. }));
}

#[test]
fn disabling_the_tap_during_a_drag_forgets_a_missed_release() {
    use agent_screen_model::takeover_end::{IDLE_DONE, Watch};
    let mut s = shared_with(Holder::Takeover);
    let mut os = Fake::default();
    let at = Point::new(300.0, 400.0);
    hover_in(&mut os, &mut s, at).expect("entered");
    let t = Instant::now();
    heard(&mut os, &mut s, Activity::Down(0), t);
    assert!(s.reporter.held());
    super::tap::disabled(&mut os, &mut s);
    assert!(!s.state.is_on() && !s.reporter.held());
    assert_eq!(os.reports.last(), Some(&(D, false)));
    let mut watch = Watch::default();
    for (_, held) in os.reports.iter().copied() {
        watch.press(t, held);
    }
    assert!(watch.current(t + IDLE_DONE).is_some());
    // No Up arrives. The next ordinary motion can cross the edge.
    hover_in(&mut os, &mut s, at).expect("re-entered");
    let event = mouse(CGEventType::MouseMoved, (50.0, 400.0));
    CGEvent::set_double_value_field(Some(&event), CGEventField::MouseEventDeltaX, -250.0);
    let g = s.geometry().expect("picture");
    on_event(&mut os, &mut s, CGEventType::MouseMoved, &event, &g, t);
    assert!(!s.state.is_on());
}

#[test]
fn typing_into_a_while_hovering_review_b_withdraws_the_idle_signal_on_a() {
    use agent_screen_model::takeover_end::{IDLE_DONE, Watch};
    let mut s = shared_with(Holder::Takeover);
    let mut os = Fake::default();
    let t = Instant::now();
    s.activated = Some(Activated { at: t, pid: 42 });
    let mut a = Watch::default();
    a.press(t, false);
    let left = t + IDLE_DONE;
    a.viewer_left(left, agent_screen_model::takeover_end::Departure::Switched);
    let signal = a.current(left).expect("departure");
    let quiet = left + Duration::from_secs(1);
    let other = D + 1;
    s.bounds = |id| {
        if id == D {
            bounds(id)
        } else {
            Rect::new(5000.0, 0.0, 1600.0, 1000.0)
        }
    };
    s.viewer.publish(
        s.state,
        [(D, Holder::Takeover), (other, Holder::Review)].into(),
    );
    s.viewer.paint(
        s.state,
        Some(Picture {
            display: other,
            ..picture()
        }),
        false,
        s.bounds,
    );
    hover_in(&mut os, &mut s, Point::new(300.0, 400.0)).expect("hover B");
    assert_eq!(s.state.display(), Some(other));
    for i in 0..25 {
        let now = quiet + Duration::from_secs(i);
        heard(&mut os, &mut s, Activity::Motion, now);
        assert_eq!(
            key(&s, Focus::Window((3300.0, 400.0))),
            KeyTarget::Display(D)
        );
        a.native_key(now);
        assert!(
            a.may_resume(signal.id, now + Duration::from_secs(6))
                .is_err()
        );
        assert!(a.current(now).is_none());
    }
    assert!(os.reports.iter().all(|(d, _)| *d == other));
    // The same process can have a different window on the user's screen.
    assert_eq!(key(&s, Focus::Window((200.0, 100.0))), KeyTarget::Elsewhere);
    assert_eq!(
        key(&s, Focus::Window((5200.0, 400.0))),
        KeyTarget::Display(other)
    );
}

#[test]
fn moving_or_shrinking_the_picture_away_ends_hover_at_the_drawn_point() {
    for shrink in [true, false] {
        let mut s = shared_with(Holder::Manual);
        let mut os = Fake::default();
        hover_in(&mut os, &mut s, Point::new(300.0, 400.0)).expect("entered");
        let mut p = s.viewer.picture().expect("picture");
        if shrink {
            p.content[2] = 100.0;
        } else {
            p.frame.x += 300.0;
        }
        super::publish::replace_picture(&mut os, &mut s, Some(p), false);
        assert!(!s.state.is_on());
        assert!(has(&os, "warp 300,400"));
    }
}

#[test]
fn watch_detects_a_move_or_resize_before_the_next_paint() {
    for shrink in [true, false] {
        let mut s = shared_with(Holder::Review);
        let mut os = Fake::default();
        hover_in(&mut os, &mut s, Point::new(300.0, 400.0)).expect("entered");
        let p = s.viewer.picture().expect("picture");
        let mut frame = p.frame;
        if shrink {
            frame.width = 100.0;
        } else {
            frame.y += 300.0;
        }
        tick(&mut os, &mut s, Seen::default(), Some((p, Some(frame))));
        assert!(!s.state.is_on());
        assert!(has(&os, "warp 300,400"));
    }
}

#[test]
fn a_press_or_scroll_outside_the_new_picture_never_hits_the_display_edge() {
    use agent_screen_model::passthrough::Effect;
    for kind in [CGEventType::LeftMouseDown, CGEventType::ScrollWheel] {
        let mut s = shared_with(Holder::Takeover);
        let mut os = Fake::default();
        let at = Point::new(300.0, 400.0);
        hover_in(&mut os, &mut s, at).expect("entered");
        let mut g = s.geometry().expect("picture");
        g.picture.width = 100.0;
        let event = mouse(CGEventType::LeftMouseDown, (3400.0, 360.0));
        let effects = on_event(&mut os, &mut s, kind, &event, &g, Instant::now());
        assert_eq!(effects, [Effect::SetEventLocation(at)]);
        assert!(!s.state.is_on() && s.pressed.is_none());
        assert!(os.delivered_stopped.is_empty());
    }
}

#[test]
fn hand_back_blocks_hover_and_press_until_core_publishes() {
    let mut s = shared_with(Holder::Takeover);
    let mut os = Fake::default();
    let at = Point::new(300.0, 400.0);
    hover_in(&mut os, &mut s, at).expect("entered");
    let why = s.viewer.hand_back(s.state, D).expect("end");
    end_locked(&mut os, &mut s, why);
    assert_eq!(s.viewer.holder(), Holder::Blocked);
    os.log.clear();
    assert_eq!(hover_in(&mut os, &mut s, at), None);
    let event = mouse(CGEventType::LeftMouseDown, (at.x, at.y));
    assert_eq!(
        try_enter(
            &mut os,
            &mut s,
            &entry(Some(Input::Press), at),
            CGEventType::LeftMouseDown,
            &event,
            Instant::now()
        ),
        None
    );
    assert!(!s.state.is_on() && os.log.is_empty());
    s.viewer.publish(s.state, [(D, Holder::Live)].into());
    assert_eq!(hover_in(&mut os, &mut s, at), None);
}

#[test]
fn a_failed_copy_leaves_press_and_scroll_for_the_synthetic_viewer() {
    for (input, kind) in [
        (Input::Press, CGEventType::LeftMouseDown),
        (Input::Scroll, CGEventType::ScrollWheel),
    ] {
        let mut s = shared_with(Holder::Live);
        let mut os = Fake {
            refuse: Some(EntryFailure::Copy),
            ..Fake::default()
        };
        let at = Point::new(300.0, 400.0);
        let event = match input {
            Input::Press => mouse(CGEventType::LeftMouseDown, (at.x, at.y)),
            Input::Scroll => routing::scroll(2, 3),
        };
        assert_eq!(
            try_enter(
                &mut os,
                &mut s,
                &entry(Some(input), at),
                kind,
                &event,
                Instant::now()
            ),
            None
        );
        assert!(!s.state.is_on() && !s.needs_recovery());
        assert_eq!(s.stats.enters, 0);
        assert_eq!(
            s.stats.last_decline.as_ref().expect("decline")["why"],
            "could not copy the entering event"
        );
        assert!(os.log.is_empty() && os.main_queue.is_empty() && os.reports.is_empty());
        assert!(os.delivered_stopped.is_empty());
    }
}
