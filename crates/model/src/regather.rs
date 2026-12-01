//! Putting an Agent Display's windows back after the displays change (#291).
//!
//! When a display comes or goes, macOS moves the others and may drop their
//! windows elsewhere: on the user's screen, on a spare or a unit twin Agent
//! Screen is making, on another session's display, or off every display. A
//! regather looks at each window recorded on a live Agent Display a few
//! times while the displays settle and puts back each one that is off.
//!
//! It used to look twice and believe the move's answer. A window whose move
//! failed once stayed off its display. One that landed on a spare or a
//! unit twin counted as on an Agent Display and stayed there: no session
//! shows a spare, and its recorded owner (ADR 0018) kept the window listed
//! on its own display all the same. A window that vanished left no log
//! line.
//!
//! Now each pass reads where the window really is. Home is only the display
//! the window is recorded on: a move between displays that the agent asks
//! for moves the record too (ADR 0018), so a window on any other display
//! was dropped there. Each window gets `MAX_TRIES` put backs of its own,
//! however late in the regather it is first seen off, and the regather runs
//! extra passes until those are spent. One still off after them goes to the
//! user's screen, and its record is dropped only once that return is
//! confirmed. A window missing from two passes in a row is logged and
//! forgotten.
//!
//! A regather puts back only what the display change moved. The passes go
//! on for 12 s and more, and in that time an app moves its own window: UTM
//! puts a VM window back on the user's screen, and `placeheld`'s Field does
//! the same (#47). The regather took that for a fall and moved the window
//! onto the display again, up to `MAX_TRIES` times, against its app. Two
//! rules tell the two apart:
//!
//! - A window seen home since the change, at a pass or right after a put
//!   back, that is on a user's screen at a later look was moved there by
//!   its app or the user. It gets no put back. There at the next look too,
//!   it left on its own (`Step::Left`): its record stays, so it is a stray
//!   the agent can place again, and the record is marked.
//! - A marked window is left on the user's screen by later looks and later
//!   regathers too, until it is home again (`Step::Returned`) or placed
//!   again.
//!
//! The mark is the record's, and each look reads it there. A regather keeps
//! no copy: a placement that drops the mark while a regather runs has the
//! window watched as any other from the next look on.
//!
//! Apps and users move windows to a user's screen. A window on a spare, a
//! unit twin, another session's display or no display, where no one sees
//! it, fell there, and is put back whatever was seen of it before.
//!
//! A new display change starts a new regather, which knows nothing of the
//! last one's looks. The marks stay. So a window that falls onto the
//! user's screen as the displays change again is put back too. A look can't
//! tell a fall from a move made before it, and two cases stay wrong:
//!
//! - A window its app moved to the user's screen before any regather
//!   looked is taken for a fall and put back once at the next display
//!   change. It is marked when its app moves it away again.
//! - A marked window its app brought home while no regather looked, which
//!   the next display change then drops on the user's screen, stays there.
//!   The agent can place it again.

use crate::model::{DisplayId, Rect, WindowId};
use std::collections::{HashMap, HashSet};

/// When the first passes run, in milliseconds after the one before; the
/// first counts from the display change. A newer change starts over.
pub const PASSES_MS: [u64; 5] = [500, 1500, 3000, 6000, 1000];
/// The wait before each pass past `PASSES_MS`, run while a window still
/// has tries left or waits to be confirmed gone.
pub const EXTRA_PASS_MS: u64 = 2000;
/// Put backs per window before it goes to the user's screen.
pub const MAX_TRIES: u32 = 4;
/// Passes in all, at most, whatever windows come and go meanwhile.
pub const MAX_PASSES: usize = 20;

/// The wait before pass `pass`, from 0.
pub fn wait_before(pass: usize) -> u64 {
    PASSES_MS.get(pass).copied().unwrap_or(EXTRA_PASS_MS)
}

/// Where a recorded window is during a regather.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// In no window list.
    Gone,
    /// Its center is on the display it is recorded on.
    Home,
    /// Its center is on a user's screen: where a display change may drop
    /// it, and where its app or the user may move it.
    Users,
    /// Anywhere else, where no one sees it: a spare, a unit twin, another
    /// session's display, or no display at all.
    Off,
}

/// Where the window with `frame` is, given the frame of the display it is
/// recorded on and those of the user's screens.
pub fn place(frame: Option<Rect>, own: Rect, users: &[Rect]) -> Place {
    match frame {
        None => Place::Gone,
        Some(frame) if own.contains(frame.mid()) => Place::Home,
        Some(frame) if users.iter().any(|u| u.contains(frame.mid())) => Place::Users,
        Some(_) => Place::Off,
    }
}

/// When a hand-back looks for stranded windows (#319), in milliseconds
/// after the one before; the first counts from the hand-back.
pub const HAND_BACK_PASSES_MS: [u64; 3] = [300, 1000, 2500];

/// A window shows too little to use when what of it is on the online
/// displays together is narrower than this, in points,
pub const MIN_VISIBLE_WIDTH: f64 = 100.0;
/// or lower than this,
pub const MIN_VISIBLE_HEIGHT: f64 = 40.0;
/// or this share of its frame or less.
pub const MIN_VISIBLE_SHARE: f64 = 0.1;

/// Whether a window at `frame` is stranded: so little of it is on the
/// online `displays`, all of them together, that neither the user nor the
/// agent can use it. The agents' Chrome window left its Agent Display
/// during a Takeover for a spot above the user's screen with 30 points
/// showing (#319). A window the user parked at a screen's edge with a
/// good part showing is not, nor one split across two displays.
pub fn stranded(frame: Rect, displays: &[Rect]) -> bool {
    let pieces: Vec<Rect> = displays
        .iter()
        .filter_map(|d| intersection(frame, *d))
        .collect();
    let Some(first) = pieces.first() else {
        return true;
    };
    let span = pieces.iter().fold(*first, |all, p| all.union(p));
    let area: f64 = pieces.iter().map(|p| p.width * p.height).sum();
    span.width < MIN_VISIBLE_WIDTH
        || span.height < MIN_VISIBLE_HEIGHT
        || area <= frame.width * frame.height * MIN_VISIBLE_SHARE
}

/// The part of `a` inside `b`, if any.
fn intersection(a: Rect, b: Rect) -> Option<Rect> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let (max_x, max_y) = (a.max_x().min(b.max_x()), a.max_y().min(b.max_y()));
    (max_x > x && max_y > y).then(|| Rect::new(x, y, max_x - x, max_y - y))
}

/// What a pass does with one window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Nothing: it is home, it was missing from one pass only, its app or
    /// the user moved it away, or its return to the user's screen failed
    /// and it stays as it is.
    Stay,
    /// It was off and is home again: say so.
    Back,
    /// Move it onto its own display, then tell `after_put_back` where it
    /// is.
    PutBack,
    /// It was in no window list two passes in a row: its app closed it.
    /// Say so and forget its record.
    Vanished,
    /// It is still off after its last try: return it to the user's screen,
    /// so it isn't left on a spare or tiled into the user's workspace as
    /// the agent's. Its record goes only if `handed` says so.
    HandToUser,
    /// It was home after the displays changed and has been on a user's
    /// screen for two looks since: its app or the user moved it, not the
    /// display change. Say so, leave it there and mark its record, which
    /// stays.
    Left,
    /// A window marked as having left on its own is home again: drop the
    /// mark.
    Returned,
}

/// A window as recorded on a display: a window whose record moves to
/// another display starts over there, with every try.
pub type Key = (WindowId, DisplayId);

/// One regather: what it saw of each window in earlier passes.
#[derive(Debug, Default)]
pub struct Regather {
    tries: HashMap<Key, u32>,
    missing: HashMap<Key, u32>,
    /// Windows whose return to the user's screen wasn't confirmed: left
    /// where they are, record and all, for the rest of this regather.
    stuck: HashSet<Key>,
    /// Windows seen home since the displays changed.
    home: HashSet<Key>,
    /// Of those, the ones on a user's screen at the last look. There at
    /// the next look too, they left.
    away: HashSet<Key>,
}

impl Regather {
    pub fn new() -> Self {
        Self::default()
    }

    /// The step for `window`, recorded on `display`, seen at `place` in
    /// this pass. `marked` is whether its record says now that it left on
    /// its own: read at each look, since a placement drops the mark
    /// meanwhile.
    pub fn step(
        &mut self,
        window: WindowId,
        display: DisplayId,
        place: Place,
        marked: bool,
    ) -> Step {
        let window = (window, display);
        if self.stuck.contains(&window) {
            return Step::Stay;
        }
        if place != Place::Gone {
            self.missing.remove(&window);
        }
        match place {
            Place::Gone => {
                let seen = self.missing.entry(window).or_default();
                *seen += 1;
                // Once: a forgotten record isn't looked at again.
                if *seen == 2 {
                    self.tries.remove(&window);
                    self.away.remove(&window);
                    Step::Vanished
                } else {
                    Step::Stay
                }
            }
            Place::Home => {
                self.home.insert(window);
                self.away.remove(&window);
                let tried = self.tries.remove(&window).is_some();
                if marked {
                    Step::Returned
                } else if tried {
                    Step::Back
                } else {
                    Step::Stay
                }
            }
            // Away on its own, as its record says. A put back that fetched
            // it from a spare before is settled: no pass waits for it.
            Place::Users if marked => {
                self.tries.remove(&window);
                self.away.remove(&window);
                Step::Stay
            }
            // Home since the change, so the change didn't move it. A newer
            // change between this look and the next starts a new regather,
            // which puts it back: only a second look says it left.
            Place::Users if self.home.contains(&window) => {
                if self.away.insert(window) {
                    Step::Stay
                } else {
                    self.away.remove(&window);
                    self.tries.remove(&window);
                    Step::Left
                }
            }
            Place::Users | Place::Off => {
                // A fall: a look on a user's screen before it no longer
                // counts toward the two in a row that say it left, and
                // keeps no pass running once this window is stuck.
                self.away.remove(&window);
                let tries = self.tries.entry(window).or_default();
                if *tries < MAX_TRIES {
                    *tries += 1;
                    Step::PutBack
                } else {
                    self.tries.remove(&window);
                    Step::HandToUser
                }
            }
        }
    }

    /// `window` was seen at `place` right after its put back. Home, the
    /// move landed: on a user's screen at a later look, its app or the
    /// user moved it away, and no further put back follows. Not home, the
    /// move failed, and the next pass tries again (#291).
    pub fn after_put_back(&mut self, window: WindowId, display: DisplayId, place: Place) {
        let window = (window, display);
        if place == Place::Home {
            self.home.insert(window);
        }
    }

    /// `window`'s return to the user's screen ended, `returned` when the
    /// window is confirmed off every Agent Display. Whether to forget its
    /// record. One that didn't leave keeps its record and the place to
    /// return it to, and this regather leaves it alone.
    pub fn handed(&mut self, window: WindowId, display: DisplayId, returned: bool) -> bool {
        let window = (window, display);
        if !returned {
            self.stuck.insert(window);
        }
        returned
    }

    /// Keep what this regather knows only of `recorded`, the windows still
    /// recorded on live displays: one whose record went meanwhile, by a
    /// Take Back or the agent's own move, keeps no regather running.
    pub fn retain(&mut self, recorded: &[Key]) {
        self.tries.retain(|w, _| recorded.contains(w));
        self.missing.retain(|w, _| recorded.contains(w));
        self.stuck.retain(|w| recorded.contains(w));
        self.home.retain(|w| recorded.contains(w));
        self.away.retain(|w| recorded.contains(w));
    }

    /// How many times `window` was put back on `display` in this regather
    /// so far.
    pub fn tries(&self, window: WindowId, display: DisplayId) -> u32 {
        self.tries.get(&(window, display)).copied().unwrap_or(0)
    }

    /// Whether pass `next` runs: every pass of `PASSES_MS`, then more while
    /// a window waits for a check after a put back, for a second look
    /// after it was missing, or for the look that says it left on its own,
    /// up to `MAX_PASSES`.
    pub fn runs(&self, next: usize) -> bool {
        next < PASSES_MS.len()
            || (next < MAX_PASSES
                && (!self.tries.is_empty() || !self.missing.is_empty() || !self.away.is_empty()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: DisplayId = 1;
    const OWN: Rect = Rect::new(8128.0, -2240.0, 1280.0, 800.0);

    fn at(x: f64, y: f64) -> Option<Rect> {
        Some(Rect::new(x, y, 600.0, 400.0))
    }

    const MAIN: Rect = Rect::new(0.0, 0.0, 2560.0, 1440.0);

    /// A display left of the main one and one above it.
    const LEFT: Rect = Rect::new(-1280.0, 200.0, 1280.0, 800.0);
    const ABOVE: Rect = Rect::new(-500.0, -1117.0, 1728.0, 1117.0);

    #[test]
    fn a_window_with_30_points_showing_is_stranded() {
        // The report: 1200 by 720 at y=-690, its bottom 30 points over
        // the main display's top edge.
        let frame = Rect::new(681.0, -690.0, 1200.0, 720.0);
        assert!(stranded(frame, &[MAIN, OWN]));
    }

    #[test]
    fn a_window_half_showing_at_a_right_edge_is_not_stranded() {
        // Parked by the user: 500 of 1200 points still on the screen.
        let frame = Rect::new(2060.0, 300.0, 1200.0, 720.0);
        assert!(!stranded(frame, &[MAIN, OWN]));
        // On its own display, and wholly on the user's screen.
        assert!(!stranded(
            Rect::new(8168.0, -2200.0, 1200.0, 720.0),
            &[MAIN, OWN]
        ));
        assert!(!stranded(
            Rect::new(400.0, 300.0, 1200.0, 720.0),
            &[MAIN, OWN]
        ));
    }

    #[test]
    fn a_window_off_every_display_is_stranded() {
        assert!(stranded(
            Rect::new(3000.0, -900.0, 1200.0, 720.0),
            &[MAIN, OWN]
        ));
        // Touching an edge shows nothing.
        assert!(stranded(Rect::new(2560.0, 0.0, 1200.0, 720.0), &[MAIN]));
    }

    #[test]
    fn what_shows_on_two_displays_counts_together() {
        // 60 points on each side of the edge between the left display and
        // the main one: 120 wide in all.
        let frame = Rect::new(-60.0, 300.0, 120.0, 400.0);
        assert!(!stranded(frame, &[LEFT, MAIN]));
        assert!(stranded(frame, &[MAIN]));
    }

    #[test]
    fn displays_left_of_and_above_the_main_one_count() {
        // Wholly on the display above, at negative coordinates.
        assert!(!stranded(
            Rect::new(-400.0, -1000.0, 1200.0, 720.0),
            &[MAIN, ABOVE]
        ));
        // Past the left display's left edge with 30 points showing.
        assert!(stranded(
            Rect::new(-2450.0, 300.0, 1200.0, 720.0),
            &[MAIN, LEFT]
        ));
        // The display above shows a good part of a window over the main
        // display's top edge, which alone shows 30 points.
        let frame = Rect::new(681.0, -690.0, 1200.0, 720.0);
        assert!(!stranded(frame, &[MAIN, ABOVE]));
    }

    #[test]
    fn with_no_display_online_every_window_is_stranded() {
        assert!(stranded(Rect::new(0.0, 0.0, 100.0, 100.0), &[]));
    }

    #[test]
    fn a_window_on_its_own_display_is_home() {
        assert_eq!(place(at(8300.0, -2100.0), OWN, &[MAIN]), Place::Home);
    }

    #[test]
    fn a_window_on_another_display_of_the_app_is_off() {
        // Another session's display, a spare or a twin, right of its own:
        // the agent moving a window there would have moved its record.
        assert_eq!(place(at(9500.0, -2100.0), OWN, &[MAIN]), Place::Off);
    }

    #[test]
    fn a_window_on_a_users_screen_is_there_and_one_on_no_display_is_off() {
        assert_eq!(place(at(400.0, 300.0), OWN, &[MAIN, LEFT]), Place::Users);
        assert_eq!(place(at(-900.0, 300.0), OWN, &[MAIN, LEFT]), Place::Users);
        assert_eq!(place(at(-90000.0, 0.0), OWN, &[MAIN, LEFT]), Place::Off);
        // Half over the main screen's edge, its center past it.
        assert_eq!(place(at(2400.0, 300.0), OWN, &[MAIN]), Place::Off);
    }

    #[test]
    fn a_window_in_no_list_is_gone() {
        assert_eq!(place(None, OWN, &[MAIN]), Place::Gone);
    }

    #[test]
    fn a_window_that_stays_home_is_left_alone() {
        let mut r = Regather::new();
        for pass in 0..PASSES_MS.len() {
            assert_eq!(r.step(1, D, Place::Home, false), Step::Stay);
            assert!(r.runs(pass + 1) || pass + 1 == PASSES_MS.len());
        }
        assert!(!r.runs(PASSES_MS.len()));
    }

    /// The run of #291 before the fix: the one move failed, and the
    /// window stayed off. Now it is tried `MAX_TRIES` times and checked
    /// once more before it goes to the user's screen.
    #[test]
    fn a_put_back_that_fails_is_tried_again_each_pass() {
        let mut r = Regather::new();
        for n in 1..=MAX_TRIES {
            assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
            assert_eq!(r.tries(7, D), n);
        }
        assert_eq!(r.step(7, D, Place::Off, false), Step::HandToUser);
        assert_eq!(r.tries(7, D), 0);
    }

    /// Home at every look and then where no one sees it: a fall, however
    /// late, with every try, in passes past `PASSES_MS`.
    #[test]
    fn a_window_first_seen_off_in_the_last_pass_is_put_back_not_handed_over() {
        let mut r = Regather::new();
        let last = PASSES_MS.len() - 1;
        for _ in 0..last {
            assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
        }
        assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
        let mut pass = last + 1;
        while r.runs(pass) {
            match r.step(7, D, Place::Off, false) {
                Step::PutBack => {}
                Step::HandToUser => break,
                other => panic!("pass {pass}: {other:?}"),
            }
            pass += 1;
        }
        assert!(pass < MAX_PASSES, "it ran out of passes before its tries");
        assert!(!r.runs(pass + 1));
    }

    /// `placeheld`: Field opened on the display 1.6 s after the display was
    /// made and was home at that change's looks at 2 and 5 s. Then Field
    /// moved its window to the user's screen, and the looks at 11 and 12 s
    /// put it back. Home since the change, it gets no put back, and after
    /// a second look it has left.
    #[test]
    fn a_window_home_after_the_change_that_goes_off_left_on_its_own() {
        let mut r = Regather::new();
        assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
        assert_eq!(r.tries(7, D), 0);
        assert_eq!(r.step(7, D, Place::Users, false), Step::Left);
        // Said once: its record is marked, and it is left alone from then
        // on.
        for _ in 0..MAX_PASSES {
            assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
        }
        assert_eq!(r.tries(7, D), 0);
        assert!(!r.runs(PASSES_MS.len()));
    }

    #[test]
    fn a_window_off_at_the_last_pass_gets_the_look_that_says_it_left() {
        let mut r = Regather::new();
        let last = PASSES_MS.len() - 1;
        for _ in 0..last {
            assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
        }
        assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
        assert!(r.runs(last + 1), "one more look");
        assert_eq!(wait_before(last + 1), EXTRA_PASS_MS);
        assert_eq!(r.step(7, D, Place::Users, false), Step::Left);
        assert!(!r.runs(last + 2));
    }

    /// On the user's screen for one look only, as when its app shows it
    /// there and brings it back: it never left.
    #[test]
    fn a_window_off_for_one_look_and_home_again_did_not_leave() {
        let mut r = Regather::new();
        assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
        assert!(!r.runs(PASSES_MS.len()));
    }

    /// The #291 guarantee: a newer display change starts a new regather,
    /// and a window that falls off with that change is put back, though
    /// the regather before saw it home.
    #[test]
    fn a_window_that_falls_off_as_the_displays_change_again_is_put_back() {
        let mut first = Regather::new();
        assert_eq!(first.step(7, D, Place::Home, false), Step::Stay);
        // The spare's display change drops it; its regather starts fresh.
        assert_eq!(first.step(7, D, Place::Users, false), Step::Stay);
        let mut second = Regather::new();
        assert_eq!(second.step(7, D, Place::Users, false), Step::PutBack);
        second.after_put_back(7, D, Place::Home);
        assert_eq!(second.step(7, D, Place::Home, false), Step::Back);
    }

    /// Field after SIGUSR2, or UTM: off when the displays change, put back
    /// once, and moved away again by its app 300 ms later. The move
    /// landed, so the regather doesn't fight the app with three more.
    #[test]
    fn a_put_back_that_landed_and_was_undone_is_not_tried_again() {
        let mut r = Regather::new();
        assert_eq!(r.step(7, D, Place::Users, false), Step::PutBack);
        r.after_put_back(7, D, Place::Home);
        assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
        assert!(r.runs(PASSES_MS.len()), "a second look is due");
        assert_eq!(r.step(7, D, Place::Users, false), Step::Left);
        assert_eq!(r.tries(7, D), 0);
        assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
        assert!(!r.runs(PASSES_MS.len()));
    }

    /// The run of #291: the move answered but the window stayed off. A
    /// look right after it that finds the window off changes nothing.
    #[test]
    fn a_put_back_that_did_not_land_is_tried_again() {
        let mut r = Regather::new();
        for n in 1..=MAX_TRIES {
            assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
            r.after_put_back(7, D, Place::Off);
            assert_eq!(r.tries(7, D), n);
        }
        assert_eq!(r.step(7, D, Place::Off, false), Step::HandToUser);
    }

    /// A stray from before: its record says it left on its own, so the
    /// next display change's regather leaves it on the user's screen.
    #[test]
    fn a_window_marked_as_left_is_left_alone_by_the_next_regather() {
        let mut r = Regather::new();
        for _ in 0..MAX_PASSES {
            assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
        }
        assert_eq!(r.tries(7, D), 0);
        assert!(!r.runs(PASSES_MS.len()));
        // The other window still falls off and is put back.
        assert_eq!(r.step(8, D, Place::Users, false), Step::PutBack);
    }

    /// Its app brought it home: the mark goes, and it is watched as any
    /// window again.
    #[test]
    fn a_marked_window_that_is_home_again_loses_the_mark() {
        let mut r = Regather::new();
        assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
        assert_eq!(r.step(7, D, Place::Home, true), Step::Returned);
        assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
        // Home since the change: off again is its own doing once more.
        assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Users, false), Step::Left);
    }

    /// Apps and users move windows to a user's screen. On a spare, a twin,
    /// another session's display or no display, no one sees the window:
    /// it fell there, though it was home since the change or is marked.
    #[test]
    fn a_window_where_no_one_sees_it_is_put_back_whatever_was_seen_before() {
        let mut r = Regather::new();
        assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
        r.after_put_back(7, D, Place::Off);
        assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
        assert_eq!(r.step(7, D, Place::Home, false), Step::Back);
        // On the user's screen and then gone from it to a spare.
        assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
        // The marked one: left on the user's screen, fetched from a spare.
        assert_eq!(r.step(8, D, Place::Users, true), Step::Stay);
        assert_eq!(r.step(8, D, Place::Off, true), Step::PutBack);
        r.after_put_back(8, D, Place::Home);
        assert_eq!(r.step(8, D, Place::Home, true), Step::Returned);
    }

    /// A marked window fetched from a spare, which its app moves to the
    /// user's screen again at once: the put back is settled, and no extra
    /// pass waits for a check of it.
    #[test]
    fn a_marked_window_fetched_and_moved_away_again_keeps_no_pass_running() {
        let mut r = Regather::new();
        assert_eq!(r.step(7, D, Place::Off, true), Step::PutBack);
        r.after_put_back(7, D, Place::Home);
        assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
        assert_eq!(r.tries(7, D), 0);
        assert!(!r.runs(PASSES_MS.len()));
        // Off again, it has every try.
        for _ in 0..MAX_TRIES {
            assert_eq!(r.step(7, D, Place::Off, true), Step::PutBack);
        }
    }

    /// On the user's screen, then on a spare, then on the user's screen
    /// again after its put back: those two looks aren't in a row, and only
    /// the next one says it left.
    #[test]
    fn a_fall_between_two_looks_on_the_users_screen_starts_the_count_over() {
        let mut r = Regather::new();
        assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
        r.after_put_back(7, D, Place::Home);
        assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
        assert!(r.runs(MAX_PASSES - 1), "a second look is due");
        assert_eq!(r.step(7, D, Place::Users, false), Step::Left);
    }

    /// Seen on the user's screen once, then off through every try and a
    /// return that isn't confirmed: nothing more is due, and the regather
    /// ends.
    #[test]
    fn a_window_seen_away_and_then_stuck_off_keeps_no_pass_running() {
        let mut r = Regather::new();
        assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
        for _ in 0..MAX_TRIES {
            assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
        }
        assert_eq!(r.step(7, D, Place::Off, false), Step::HandToUser);
        assert!(!r.handed(7, D, false));
        assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
        assert!(!r.runs(PASSES_MS.len()));
    }

    /// A placement drops the mark while a regather runs (`Display::claim`).
    /// The window is watched as any other from the next look on: moved away
    /// by its app again, it is marked again in the same regather.
    #[test]
    fn a_mark_dropped_mid_regather_can_be_made_again() {
        let mut r = Regather::new();
        assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
        assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Users, false), Step::Left);
        assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
        assert!(!r.runs(PASSES_MS.len()));
    }

    /// A placement that fails puts the mark back on the record
    /// (`Displays::restore_record_on`): the window is left alone again,
    /// though this regather saw it unmarked and off for a look.
    #[test]
    fn a_mark_put_back_mid_regather_is_heeded_at_the_next_look() {
        let mut r = Regather::new();
        assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
        // Claimed and not yet moved: the regather helps the placement.
        assert_eq!(r.step(7, D, Place::Users, false), Step::PutBack);
        r.after_put_back(7, D, Place::Home);
        // Its app won, and the record is as before.
        for _ in 0..MAX_PASSES {
            assert_eq!(r.step(7, D, Place::Users, true), Step::Stay);
        }
        assert!(!r.runs(PASSES_MS.len()));
    }

    #[test]
    fn a_marked_window_that_closed_vanishes_as_any_other() {
        let mut r = Regather::new();
        assert_eq!(r.step(7, D, Place::Gone, true), Step::Stay);
        assert_eq!(r.step(7, D, Place::Gone, true), Step::Vanished);
    }

    #[test]
    fn a_window_that_left_and_then_closed_vanishes() {
        let mut r = Regather::new();
        assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Users, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Gone, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Gone, false), Step::Vanished);
    }

    #[test]
    fn a_window_put_back_is_noted_once_it_is_home() {
        let mut r = Regather::new();
        assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
        assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
        assert_eq!(r.step(7, D, Place::Home, false), Step::Back);
        assert_eq!(r.step(7, D, Place::Home, false), Step::Stay);
        assert!(!r.runs(PASSES_MS.len()));
    }

    #[test]
    fn a_window_that_isnt_confirmed_returned_keeps_its_record_and_is_left_alone() {
        let mut r = Regather::new();
        for _ in 0..MAX_TRIES {
            r.step(7, D, Place::Off, false);
        }
        assert_eq!(r.step(7, D, Place::Off, false), Step::HandToUser);
        assert!(!r.handed(7, D, false), "the record stays");
        assert_eq!(r.step(7, D, Place::Off, false), Step::Stay);
        assert_eq!(r.step(7, D, Place::Gone, false), Step::Stay);
        assert!(!r.runs(PASSES_MS.len()));
    }

    #[test]
    fn a_window_confirmed_returned_loses_its_record() {
        let mut r = Regather::new();
        assert!(r.handed(7, D, true));
    }

    #[test]
    fn a_window_missing_from_one_pass_only_is_kept() {
        // WindowServer's list may skip a window mid-reconfiguration.
        let mut r = Regather::new();
        assert_eq!(r.step(3, D, Place::Gone, false), Step::Stay);
        assert!(r.runs(MAX_PASSES - 1), "a second look is due");
        assert_eq!(r.step(3, D, Place::Home, false), Step::Stay);
        assert_eq!(r.step(3, D, Place::Gone, false), Step::Stay);
        assert_eq!(r.step(3, D, Place::Home, false), Step::Stay);
    }

    #[test]
    fn a_window_missing_two_passes_in_a_row_vanished_once() {
        let mut r = Regather::new();
        assert_eq!(r.step(3, D, Place::Gone, false), Step::Stay);
        assert_eq!(r.step(3, D, Place::Gone, false), Step::Vanished);
        assert_eq!(r.step(3, D, Place::Gone, false), Step::Stay);
    }

    #[test]
    fn a_window_that_vanished_after_falling_off_is_not_handed_over() {
        let mut r = Regather::new();
        assert_eq!(r.step(5, D, Place::Off, false), Step::PutBack);
        assert_eq!(r.step(5, D, Place::Gone, false), Step::Stay);
        assert_eq!(r.step(5, D, Place::Gone, false), Step::Vanished);
        assert_eq!(r.tries(5, D), 0);
        assert_eq!(r.step(5, D, Place::Gone, false), Step::Stay);
    }

    #[test]
    fn windows_are_judged_apart() {
        let mut r = Regather::new();
        assert_eq!(r.step(1, D, Place::Off, false), Step::PutBack);
        assert_eq!(r.step(2, D, Place::Home, false), Step::Stay);
        assert_eq!(r.step(1, D, Place::Home, false), Step::Back);
        assert_eq!(r.step(2, D, Place::Home, false), Step::Stay);
    }

    #[test]
    fn a_window_no_longer_recorded_keeps_no_pass_running() {
        let mut r = Regather::new();
        r.step(1, D, Place::Off, false);
        r.step(2, D, Place::Gone, false);
        assert!(r.runs(PASSES_MS.len()));
        r.retain(&[(3, D)]);
        assert!(!r.runs(PASSES_MS.len()));
        assert_eq!(r.tries(1, D), 0);
    }

    /// Its record moved to display 2 meanwhile, as the agent moving it
    /// does: it gets every try there, not a hand-over with none. What was
    /// seen of it on display 1 says nothing of it there.
    #[test]
    fn a_window_whose_record_moved_gets_fresh_tries_on_its_new_display() {
        let mut r = Regather::new();
        for _ in 0..MAX_TRIES {
            assert_eq!(r.step(7, D, Place::Off, false), Step::PutBack);
        }
        r.retain(&[(7, 2)]);
        assert_eq!(r.tries(7, D), 0);
        assert_eq!(r.step(7, 2, Place::Off, false), Step::PutBack);
        assert_eq!(r.tries(7, 2), 1);
        // Home on display 1 and then moved by the agent to display 2,
        // where it has yet to land on the user's screen: a fall there.
        assert_eq!(r.step(8, D, Place::Home, false), Step::Stay);
        assert_eq!(r.step(8, 2, Place::Users, false), Step::PutBack);
    }

    #[test]
    fn a_record_moved_without_a_retain_between_still_starts_over() {
        let mut r = Regather::new();
        for _ in 0..MAX_TRIES {
            r.step(7, D, Place::Off, false);
        }
        assert_eq!(r.step(7, 2, Place::Off, false), Step::PutBack);
    }

    #[test]
    fn passes_stop_at_the_cap() {
        let mut r = Regather::new();
        r.step(1, D, Place::Off, false);
        assert!(r.runs(MAX_PASSES - 1));
        assert!(!r.runs(MAX_PASSES));
        assert_eq!(wait_before(0), PASSES_MS[0]);
        assert_eq!(wait_before(PASSES_MS.len()), EXTRA_PASS_MS);
    }
}
