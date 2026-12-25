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
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Screen {
    pub id: u32,
    pub serial: u32,
    pub bounds: Rect,
    pub role: DisplayRole,
}

/// The source screen at Handover. An Agent Display can reuse both the
/// hardware id and serial of an earlier one, so keep its lifetime too.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HomeDisplay {
    screen: Screen,
    unheld_lifetime: Option<u64>,
}

/// A frame and the display observed with it, before a Handover or when
/// recovering a minimized window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HomePosition {
    pub frame: Rect,
    display: Option<HomeDisplay>,
}

impl HomePosition {
    pub fn capture(frame: Rect, screens: &[Screen], unheld: impl Fn(u32) -> Option<u64>) -> Self {
        Self {
            frame,
            display: home_display(frame, screens, unheld),
        }
    }

    pub fn home(self, workspace: Option<String>, minimized: bool) -> crate::model::Home {
        crate::model::Home {
            frame: self.frame,
            display: self.display,
            workspace,
            minimized,
            space: None,
        }
    }
}

/// Identify the display when the frame is captured. An overlap during a
/// display change gives no reliable identity.
pub fn home_display(
    frame: Rect,
    screens: &[Screen],
    unheld: impl Fn(u32) -> Option<u64>,
) -> Option<HomeDisplay> {
    let mid = usable_frame(frame)?.mid();
    let mut at = screens.iter().filter(|s| s.bounds.contains(mid));
    let screen = *at.next()?;
    if at.next().is_some() || screen.role == DisplayRole::Closet {
        return None;
    }
    Some(HomeDisplay {
        screen,
        unheld_lifetime: if screen.role == DisplayRole::Agent {
            unheld(screen.id)
        } else {
            None
        },
    })
}

impl HomeDisplay {
    fn current(self, screens: &[Screen]) -> Option<&Screen> {
        screens.iter().find(|s| {
            s.id == self.screen.id && s.serial == self.screen.serial && s.role == self.screen.role
        })
    }

    fn translated(self, frame: Rect, screen: &Screen) -> Rect {
        frame.offset(
            screen.bounds.x - self.screen.bounds.x,
            screen.bounds.y - self.screen.bounds.y,
        )
    }

    /// The saved position on the same Agent Display after reconfiguration.
    /// An overlapping display must never receive the window by accident.
    pub fn agent_frame(self, frame: Rect, screens: &[Screen]) -> Option<(u32, Rect)> {
        let screen = self.current(screens)?;
        let frame = self.translated(frame, screen);
        let mid = frame.mid();
        (screen.role == DisplayRole::Agent
            && screen.bounds.contains(mid)
            && !screens
                .iter()
                .any(|s| s.id != screen.id && s.bounds.contains(mid)))
        .then_some((screen.id, frame))
    }
}

/// ADR 0017 permits a claim only for the same still-unheld Agent Display.
pub fn unheld_home(
    display: Option<HomeDisplay>,
    frame: Rect,
    screens: &[Screen],
    unheld: impl Fn(u32) -> Option<u64>,
) -> Option<(u32, Rect)> {
    let display = display?;
    let lifetime = display.unheld_lifetime?;
    let (id, frame) = display.agent_frame(frame, screens)?;
    (unheld(id) == Some(lifetime)).then_some((id, frame))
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
/// repark included), on the Transit Display, or of an app whose launch is
/// still inside its watch (ADR 0007), where a window may not be recorded
/// yet. Every other claimed window can heal: that a display started its
/// app holds none of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub windows: BTreeSet<u32>,
    /// The apps whose launch is inside its watch. The app adds them.
    pub launching: BTreeSet<i32>,
}

impl Held {
    /// The windows `displays` hold.
    pub fn of<H>(displays: &Displays<H>) -> Self {
        let mut held = Self::default();
        held.windows.extend(displays.recorded_owners().into_keys());
        held.windows
            .extend(displays.transit.windows().map(|w| w.target.window_id));
        held
    }

    /// Whether window `window` of process `pid` is held.
    pub fn holds(&self, window: u32, pid: i32) -> bool {
        self.windows.contains(&window) || self.launching.contains(&pid)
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

/// How a window going back to the user is laid on a display.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Placement {
    /// Restore the position relative to the original User Display while
    /// clear. Otherwise center it, preferring that display if still here.
    Restore {
        frame: Rect,
        display: Option<HomeDisplay>,
    },
    /// Centered and shrunk to fit inside a 40-point margin, as
    /// `ax::move_into` lays a window, on the display at `near` first.
    Centered {
        size: (f64, f64),
        near: Option<(f64, f64)>,
    },
    /// Centered at its size, its top at least `inset` below the display's:
    /// a macOS prompt.
    BelowTop { size: (f64, f64), inset: f64 },
}

/// The size a return assumes when neither the window list nor
/// Accessibility gives one.
pub const DEFAULT_SIZE: (f64, f64) = (800.0, 600.0);

/// A window's size for its return: the window list's frame when it is one
/// (`usable_frame`), else Accessibility's size when that is one, else
/// `DEFAULT_SIZE`.
pub fn window_size(listed: Option<Rect>, ax: impl FnOnce() -> Option<(f64, f64)>) -> (f64, f64) {
    listed
        .and_then(usable_frame)
        .or_else(|| ax().and_then(|(w, h)| usable_frame(Rect::new(0.0, 0.0, w, h))))
        .map_or(DEFAULT_SIZE, |frame| (frame.width, frame.height))
}

/// The margin a centered window keeps from each edge of its display.
pub const CENTERED_MARGIN: f64 = 40.0;

/// Where a window going back to the user goes, for every return: a
/// give-back, an evacuated stray, a caught window of the user's app, a
/// reopened window, a macOS prompt. The caller sets `frame` as given and
/// adjusts nothing: `return_to` checked that frame's middle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Return {
    /// The frame `Placement::Restore` asked for, on `screen`.
    Home { frame: Rect, screen: Screen },
    /// `frame` laid on `screen` by the placement.
    Placed { frame: Rect, screen: Screen },
    /// No user display is clear, as with the lid closed and an Agent
    /// Display made main: the window waits where it is. A window sent onto
    /// an Agent Display would be claimed there.
    Stay,
}

/// A return to the Dock or another Space keeps the placement's write
/// policy (ADR 0018).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReturnFrame {
    Home(Rect),
    Placed(Rect),
}

impl ReturnFrame {
    /// Verify the frame before a Space move can hide it. A fallback can
    /// land even when the app rejects a later size write (#167).
    pub fn ready_for_space(self, written: bool, landed: impl FnOnce() -> bool) -> bool {
        (written || matches!(self, Self::Placed(_))) && landed()
    }

    /// Restore the minimized window's frame, retrying once. Both attempts
    /// must consult the live layout inside each App Turn.
    pub fn restore_docked(
        self,
        clear: impl Fn(Rect) -> bool,
        mut restore: impl FnMut(Rect, &dyn Fn() -> bool) -> bool,
    ) -> bool {
        let (Self::Home(frame) | Self::Placed(frame)) = self;
        let allowed = || self.may_write(&clear);
        restore(frame, &allowed) || restore(frame, &allowed)
    }

    /// A minimized window has no listed frame. If a fallback write failed,
    /// check its actual Accessibility frame: a rejected resize can leave
    /// the window safely positioned at a different size.
    pub fn may_release_docked(
        self,
        restored: bool,
        read_back: impl FnOnce() -> Option<Rect>,
        clear: impl FnOnce(Rect) -> bool,
    ) -> bool {
        match self {
            Self::Home(_) => true,
            Self::Placed(frame) if restored => clear(frame),
            Self::Placed(_) => read_back().and_then(usable_frame).is_some_and(clear),
        }
    }

    /// An exact restore was checked when picked. Each fallback write
    /// checks again after it acquires the App Turn.
    pub fn may_write(self, still_clear: impl FnOnce(Rect) -> bool) -> bool {
        match self {
            Self::Home(_) => true,
            Self::Placed(frame) => still_clear(frame),
        }
    }
}

impl Return {
    pub fn return_frame(self) -> Option<ReturnFrame> {
        match self {
            Self::Home { frame, .. } => Some(ReturnFrame::Home(frame)),
            Self::Placed { frame, .. } => Some(ReturnFrame::Placed(frame)),
            Self::Stay => None,
        }
    }

    /// Where to put a window recovered from a still-valid macOS Space.
    pub fn space_target(self, space: Option<u64>) -> Option<(ReturnFrame, u64)> {
        Some((self.return_frame()?, space?))
    }
}

/// The first of: the restored frame itself, then the frame laid on the
/// user display the window was on (or `near`), the `main` display, or
/// another user display. Each counts only if the final frame's middle is
/// on a user display and on no Agent Display or closet.
pub fn return_to(placement: Placement, main: u32, screens: &[Screen]) -> Return {
    let users = || screens.iter().filter(|s| s.role == DisplayRole::User);
    let (came_from, size) = match placement {
        Placement::Restore { frame, display } => {
            let source = display
                .and_then(|d| d.current(screens))
                .filter(|s| s.role == DisplayRole::User);
            if let (Some(display), Some(screen)) = (display, source) {
                let frame = display.translated(frame, screen);
                if screen.bounds.contains(frame.mid()) && users_only_at(frame.mid(), screens) {
                    return Return::Home {
                        frame,
                        screen: *screen,
                    };
                }
            }
            (source, (frame.width, frame.height))
        }
        Placement::Centered { size, near } => (
            near.and_then(|point| users().find(|s| s.bounds.contains(point))),
            size,
        ),
        Placement::BelowTop { size, .. } => (None, size),
    };
    let laid = |screen: &Screen| {
        let frame = lay(placement, size, screen.bounds);
        users_only_at(frame.mid(), screens).then_some(Return::Placed {
            frame,
            screen: *screen,
        })
    };
    came_from
        .and_then(&laid)
        .or_else(|| users().filter(|s| s.id == main).find_map(&laid))
        .or_else(|| users().find_map(&laid))
        .unwrap_or(Return::Stay)
}

/// The frame a window of `size` takes on a display at `bounds`.
fn lay(placement: Placement, (width, height): (f64, f64), bounds: Rect) -> Rect {
    let (mid_x, mid_y) = bounds.mid();
    match placement {
        Placement::BelowTop { inset, .. } => Rect::new(
            mid_x - width / 2.0,
            (mid_y - height / 2.0).max(bounds.y + inset),
            width,
            height,
        ),
        Placement::Restore { .. } | Placement::Centered { .. } => {
            let area = bounds.inset(CENTERED_MARGIN, CENTERED_MARGIN);
            let (width, height) = (width.min(area.width), height.min(area.height));
            Rect::new(mid_x - width / 2.0, mid_y - height / 2.0, width, height)
        }
    }
}

/// Whether a return to the user's screen landed, by where the window is
/// after it: its frame's middle on a user display and on no Agent Display
/// or closet. That holds however its writes went, as when a display
/// reconfiguration cancelled the rest after the first one moved it.
pub fn landed(frame: Option<Rect>, screens: &[Screen]) -> bool {
    frame
        .and_then(usable_frame)
        .is_some_and(|frame| users_only_at(frame.mid(), screens))
}

/// Before a Handover moves, its app may have closed the window while
/// retaining its window number and old frame. Check for a reappearance
/// after the app answers. Never infer closure from a failed lookup.
pub fn ordered_out_before_return(
    spaces: impl Fn() -> i32,
    omitted_by_app: impl FnOnce() -> bool,
    off_screen: impl FnOnce() -> bool,
) -> bool {
    spaces() == 0 && omitted_by_app() && off_screen() && spaces() == 0
}

/// Give-back and the Transit sweep keep a window missing from the list
/// unless the window server confirms that no Space holds it and that it has
/// no such window (`exists`). One its app ordered out is on no Space either,
/// and may show again.
pub fn window_gone(
    frame: Option<Rect>,
    membership: impl FnOnce() -> Option<Vec<u64>>,
    exists: impl FnOnce() -> Option<bool>,
) -> bool {
    frame.is_none()
        && membership().is_some_and(|spaces| spaces.is_empty())
        && exists() == Some(false)
}

/// After a verified landing and a move to another Space, the window list
/// can omit the frame. Trust the earlier check only in the same layout.
/// A frame we can still read must itself be safe.
pub fn landed_on_space(
    space: u64,
    membership: &[u64],
    eligible: &[u64],
    frame: Option<Rect>,
    screens: &[Screen],
    unchanged: bool,
) -> bool {
    membership.contains(&space)
        && eligible.contains(&space)
        && frame
            .and_then(usable_frame)
            .map_or(unchanged, |frame| users_only_at(frame.mid(), screens))
}

/// Whether an interrupted return landed (`landed`), asked again after each
/// `wait` until `now` reaches `deadline`: a layout may overlap the window
/// for a moment while a reconfiguration settles, as a position write may
/// take a moment to show.
pub fn landed_within<T: PartialOrd + Copy>(
    mut landed: impl FnMut() -> bool,
    mut now: impl FnMut() -> T,
    deadline: T,
    mut wait: impl FnMut(),
) -> bool {
    loop {
        if landed() {
            return true;
        }
        if now() >= deadline {
            return false;
        }
        wait();
    }
}

/// Whether `point` is on a display of the user's and on no Agent Display
/// or closet.
pub fn users_only_at(point: (f64, f64), screens: &[Screen]) -> bool {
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
#[derive(Clone, Debug, Default, PartialEq)]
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
