//! Claims stranded on the user's screen: a window claimed for an Agent
//! Display that sits on one of the user's displays while that Agent Display
//! is still online. No move of Agent Screen's is coming to release it, and
//! `AeroSpace` keeps a claimed window out of every workspace, as when a
//! window was given back while an Agent Display was the main display.

use crate::claims::Claims;
use crate::host::Instant;
use crate::model::{DisplayRole, Displays, Rect};
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::{BTreeMap, BTreeSet};
use core::time::Duration;

/// An active display, by its hardware role: another Agent Screen
/// instance's displays are Agent Displays too, though this one doesn't
/// claim them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub id: u32,
    pub bounds: Rect,
    pub role: DisplayRole,
}

/// A frame the window list gave, when it is one. An entry without bounds,
/// or whose bounds didn't parse, reads as an empty rect at 0,0, which
/// would sit on the user's main display.
pub fn usable_frame(frame: Rect) -> Option<Rect> {
    let finite = [frame.x, frame.y, frame.width, frame.height]
        .iter()
        .all(|v| v.is_finite());
    (finite && frame.width > 0.0 && frame.height > 0.0).then_some(frame)
}

/// The windows Agent Screen still holds, whose claims a self-heal leaves
/// alone wherever they are: recorded on a display (one waiting for a
/// repark included), on the Transit Display, or made by an app
/// `launch_app` started for a display, unless the user took it back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub windows: BTreeSet<u32>,
    pub pids: BTreeSet<i32>,
    pub returned: BTreeSet<u32>,
}

impl Held {
    /// What `displays` hold.
    pub fn of<H>(displays: &Displays<H>) -> Self {
        let mut held = Self::default();
        held.windows.extend(displays.recorded_owners().into_keys());
        held.windows
            .extend(displays.transit.windows().map(|w| w.target.window_id));
        for display in &displays.list {
            held.pids.extend(display.started.iter().copied());
            held.returned.extend(display.returned.iter().copied());
        }
        held
    }

    /// Whether window `window` of process `pid` is held.
    pub fn holds(&self, window: u32, pid: i32) -> bool {
        self.windows.contains(&window)
            || (self.pids.contains(&pid) && !self.returned.contains(&window))
    }
}

/// A claim seen stranded: the window and the generation of its claim.
pub type Sighting = (u32, u64);

/// The claimed windows whose middle is on a display of the user's and on
/// no other display, while the display they are claimed for is online. A
/// window whose middle is also on an Agent Display, on `AeroSpace`'s closet
/// or on no display (parked off screen), or whose frame can't be read,
/// keeps its claim, and so does one claimed for a display that is offline
/// or one a move is taking somewhere, and every window Agent Screen holds
/// (`held`). `listed` gives a window's owner pid and frame. Read `claims`
/// and `held` before the frames: a claim that moved since then has a
/// newer generation.
pub fn stranded(
    claims: &Claims,
    held: &Held,
    listed: impl Fn(u32) -> Option<(i32, Rect)>,
    screens: &[Screen],
) -> Vec<Sighting> {
    let online = |display: u32| screens.iter().any(|s| s.id == display);
    claims
        .windows()
        .filter(|&(window, display)| {
            claims.has_display(display) && online(display) && !claims.is_moving(window)
        })
        .filter(|&(window, _)| {
            listed(window).is_some_and(|(pid, frame)| {
                !held.holds(window, pid)
                    && usable_frame(frame)
                        .is_some_and(|frame| only_users_at(frame.mid(), claims, screens))
            })
        })
        .filter_map(|(window, _)| claims.generation_of(window).map(|g| (window, g)))
        .collect()
}

/// The user display a window going back to the user goes to, for every
/// return: a give-back, an evacuated stray, a caught window of the user's
/// app, a reopened window, a macOS prompt. The first of: the user display
/// at `prefer` (where the window came from), the `main` display, then the
/// other user displays, whose point (`prefer`, else the display's middle)
/// is on a user display and on no Agent Display or closet. None while
/// there is none, as with the lid closed and an Agent Display made main:
/// the window waits where it is. A window sent onto an Agent Display that
/// way would be claimed there.
pub fn return_screen(prefer: Option<(f64, f64)>, main: u32, screens: &[Screen]) -> Option<Screen> {
    let user = |s: &&Screen| s.role == DisplayRole::User;
    let clear = |s: &&Screen| users_only_at(s.bounds.mid(), screens);
    let at = prefer.and_then(|point| {
        screens
            .iter()
            .filter(user)
            .find(|s| s.bounds.contains(point))
            .filter(|_| users_only_at(point, screens))
    });
    at.or_else(|| {
        screens
            .iter()
            .filter(user)
            .filter(clear)
            .find(|s| s.id == main)
    })
    .or_else(|| screens.iter().filter(user).find(clear))
    .copied()
}

/// Whether `point` is on a display of the user's and on no Agent Display
/// or closet.
fn users_only_at(point: (f64, f64), screens: &[Screen]) -> bool {
    let mut on_user = false;
    for screen in screens.iter().filter(|s| s.bounds.contains(point)) {
        if screen.role != DisplayRole::User {
            return false;
        }
        on_user = true;
    }
    on_user
}

/// Whether `point` is on a display of the user's and on no display that
/// isn't, where displays overlap.
fn only_users_at(point: (f64, f64), claims: &Claims, screens: &[Screen]) -> bool {
    let mut user = false;
    for screen in screens.iter().filter(|s| s.bounds.contains(point)) {
        if screen.role != DisplayRole::User || claims.has_display(screen.id) {
            return false;
        }
        user = true;
    }
    user
}

/// Stranded claims wait `grace` within one display layout before they go,
/// so a window claimed just before it moves onto its Agent Display isn't
/// released on the way, and a layout that changes starts every wait again.
#[derive(Clone, Debug, Default)]
pub struct Strandings {
    layout: Option<u64>,
    since: BTreeMap<u32, (Instant, u64)>,
}

impl Strandings {
    pub const fn new() -> Self {
        Self {
            layout: None,
            since: BTreeMap::new(),
        }
    }

    /// Forget every sighting, as while the displays change.
    pub fn reset(&mut self) {
        self.layout = None;
        self.since.clear();
    }

    /// The sightings of `stranded`, seen in display layout `layout`, that
    /// were stranded for `grace` without a break, in the same layout and
    /// with the same claim: their claims go, and they are forgotten. A
    /// window no longer stranded, claimed again (for the same display or
    /// another), or seen in a new layout starts again.
    pub fn due(
        &mut self,
        layout: u64,
        stranded: &[Sighting],
        now: Instant,
        grace: Duration,
    ) -> Vec<Sighting> {
        if self.layout != Some(layout) {
            self.since.clear();
            self.layout = Some(layout);
        }
        self.since
            .retain(|&window, &mut (_, generation)| stranded.contains(&(window, generation)));
        for &(window, generation) in stranded {
            self.since.entry(window).or_insert((now, generation));
        }
        let due: Vec<Sighting> = self
            .since
            .iter()
            .filter(|&(_, &(since, _))| now.saturating_duration_since(since) >= grace)
            .map(|(&window, &(_, generation))| (window, generation))
            .collect();
        for (window, _) in &due {
            self.since.remove(window);
        }
        due
    }
}

#[cfg(test)]
mod tests;
