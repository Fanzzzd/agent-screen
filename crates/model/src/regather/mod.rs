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

use crate::host::Instant;
use crate::model::{DisplayId, Rect, WindowId};
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeMap;
use core::time::Duration;
use rustc_hash::{FxHashMap, FxHashSet};

/// Wake and unlock each start a regather, even on the same layout. Keep
/// both sets of checks. Publication decides which sightings still count.
#[derive(Default)]
pub struct ClaimChecks {
    pending: BTreeMap<Instant, ClaimCheck>,
}

enum ClaimCheck {
    First,
    FollowUp,
}

impl ClaimChecks {
    /// True when the shared timer needs to start or wake earlier.
    pub fn schedule(&mut self, start: Instant) -> bool {
        let deadline = start + Duration::from_secs(3);
        let earlier = self.next_deadline().is_none_or(|next| deadline < next);
        // One read can finish an earlier pair and start a new one.
        self.pending.insert(deadline, ClaimCheck::First);
        earlier
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.pending.keys().next().copied()
    }

    /// Wait four seconds from completion. Tidy may first see a stranded
    /// window just after this check and needs the full three-second grace.
    pub fn completed(&mut self, deadline: Instant, finished: Instant) {
        if let Some(ClaimCheck::First) = self.pending.remove(&deadline) {
            let next = finished + Duration::from_secs(4);
            self.pending.entry(next).or_insert(ClaimCheck::FollowUp);
        }
    }
}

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
    tries: FxHashMap<Key, u32>,
    missing: FxHashMap<Key, u32>,
    /// Windows whose return to the user's screen wasn't confirmed: left
    /// where they are, record and all, for the rest of this regather.
    stuck: FxHashSet<Key>,
    /// Windows seen home since the displays changed.
    home: FxHashSet<Key>,
    /// Of those, the ones on a user's screen at the last look. There at
    /// the next look too, they left.
    away: FxHashSet<Key>,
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

    /// The user may have moved `window` off `display`, where it was as the
    /// displays began to change: on a user's screen it is there on its own.
    pub fn user_may_have_moved(&mut self, window: WindowId, display: DisplayId) {
        self.home.insert((window, display));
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
mod tests;
