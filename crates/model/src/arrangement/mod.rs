//! Where Agent Screen's displays go among the user's, in CoreGraphics
//! global coordinates (top-left origin, y down).
//!
//! The user's displays never move. Agent Screen's own sit in a compact grid
//! off a top corner of the user's displays, on the `Side` the user picks:
//! by default right, off the top-right corner of the rightmost user display;
//! or left, its mirror image, off the top-left corner of the leftmost one.
//! The first display's bottom corner meets that corner, and each further row
//! stacks on the one below. macOS won't leave a display floating
//! unattached, so the grid grows from a corner a user display actually has,
//! not from the corner of their union, which is empty when the screens' tops
//! don't line up (#155). A row is as wide as the user's displays, or wider
//! when that keeps the whole arrangement closer to square, so System
//! Settings shows the user's displays at a usable size. Unparked displays go in serial order;
//! displays already parked safely stay put so windows on them keep their
//! session (#204).
//!
//! An Agent Display is safe where it overlaps no user display and touches
//! one at most at a single corner point, never along an edge, so the real
//! cursor can't slide onto it (#132). It must also sit beyond every user
//! display on its side and no lower than the top of the outermost one: never
//! between them, and not in a bottom corner, where `AeroSpace` hides the
//! windows of other workspaces and a display would show them to agents.
//!
//! The side matters to Universal Control: it attaches a linked Mac to the
//! outermost display on the left or right of all displays, Agent Displays
//! included (ADR 0026). Parked left, the user's rightmost display keeps the
//! right edge (`outer_edge_is_users`). `Left` runs the `Right` rule on the
//! screens mirrored around x = 0, so every rule above holds on both sides.

use crate::model::Rect;
#[cfg(not(test))]
use crate::prelude::*;

mod grid;
mod repark;
mod window_owner;

pub use grid::{
    STAND_IN, attached, connected, out_of_the_way, parked_safely, plan, put_back, with_stand_in,
};
pub use repark::{
    DisplayMove, MAX_PENDING_SHIFT_FAILURES, ReparkState, ShiftExecutionCheck, ShiftOwnerKind,
    ShiftPassKind, WindowSample, WindowShift, same_frame, should_execute_shift,
};
pub use window_owner::{
    display_holding, effective_agent_display, resolve_display_owner, window_belongs_to_area,
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Role {
    /// One of the user's displays.
    User,
    /// A display Agent Screen doesn't place but must keep clear of: another
    /// instance's, or `AeroSpace`'s closet.
    Fixed,
    /// Agent Screen's own, placed in this order.
    Ours { order: u64 },
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Screen {
    pub id: u32,
    pub rect: Rect,
    pub role: Role,
}

/// The union of the user's displays.
pub fn user_bounds(screens: &[Screen]) -> Option<Rect> {
    screens
        .iter()
        .filter(|s| s.role == Role::User)
        .map(|s| s.rect)
        .reduce(|a, b| a.union(&b))
}

/// The side of the user's displays Agent Screen's displays park on.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Hash)]
pub enum Side {
    /// Off the top-left corner of the leftmost user display, growing
    /// leftward and upward.
    Left,
    /// Off the top-right corner of the rightmost user display, growing
    /// rightward and upward.
    #[default]
    Right,
}

impl Side {
    pub const ALL: [Self; 2] = [Self::Left, Self::Right];

    /// The name the setting's file and the control socket use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    /// A side from `as_str`'s names. None for anything else, such as a
    /// value a later version writes.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }

    #[must_use]
    pub fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

/// How the side is chosen (ADR 0026). `Auto` follows Universal Control:
/// Agent Displays park on the side away from a linked Mac. `Manual` is the
/// side the user picked, which Agent Screen never changes by itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Hash)]
pub enum ParkMode {
    #[default]
    Auto,
    Manual,
}

impl ParkMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
        }
    }
}

/// What Settings' Auto / Left / Right selector picks.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum ParkChoice {
    Auto,
    Side(Side),
}

impl ParkChoice {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Side(Side::Left), Self::Side(Side::Right)];

    /// The name the control socket uses: `auto`, `left` or `right`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Side(side) => side.as_str(),
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "auto" => Some(Self::Auto),
            other => Side::parse(other).map(ParkChoice::Side),
        }
    }
}

/// The setting as `park-side-<instance>.json` keeps it:
/// `{"side": "left" | "right", "mode": "auto" | "manual"}`. `side` is
/// always the side in effect, so `AeroSpace`'s closet, which reads only
/// `side` (`"left"`, anything else is right), follows it in Auto too.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Hash)]
pub struct ParkSetting {
    pub mode: ParkMode,
    pub side: Side,
}

impl ParkSetting {
    /// The setting in the file's text. No file, or a file without
    /// `mode`, as an earlier version wrote, is Auto; a side this version
    /// doesn't know is right.
    pub fn parse(text: Option<&str>) -> Self {
        let value = text.and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok());
        let field = |name: &str| {
            value
                .as_ref()
                .and_then(|v| v.get(name))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        };
        Self {
            mode: match field("mode").as_deref().map(str::trim) {
                Some("manual") => ParkMode::Manual,
                _ => ParkMode::Auto,
            },
            side: field("side")
                .as_deref()
                .and_then(Side::parse)
                .unwrap_or_default(),
        }
    }

    pub fn to_json(self) -> String {
        serde_json::json!({ "side": self.side.as_str(), "mode": self.mode.as_str() }).to_string()
    }

    /// The selector's state.
    pub fn choice(self) -> ParkChoice {
        match self.mode {
            ParkMode::Auto => ParkChoice::Auto,
            ParkMode::Manual => ParkChoice::Side(self.side),
        }
    }

    /// The setting after the user picks `choice`. Auto takes the side
    /// Universal Control asks for, `recommended`, or keeps the one in
    /// effect.
    #[must_use]
    pub fn chosen(self, choice: ParkChoice, recommended: Option<Side>) -> Self {
        match choice {
            ParkChoice::Auto => Self {
                mode: ParkMode::Auto,
                side: recommended.unwrap_or(self.side),
            },
            ParkChoice::Side(side) => Self {
                mode: ParkMode::Manual,
                side,
            },
        }
    }

    /// In Auto, the side to switch to for `recommended`, the side away
    /// from Universal Control's peer: None when it is the side in effect,
    /// when no peer side is known, and always in Manual.
    pub fn follow(self, recommended: Option<Side>) -> Option<Side> {
        match (self.mode, recommended) {
            (ParkMode::Auto, Some(side)) if side != self.side => Some(side),
            _ => None,
        }
    }

    /// In Manual, the side Universal Control asks for when the user's
    /// pick is the peer's side: the window offers it in one click.
    pub fn conflict(self, recommended: Option<Side>) -> Option<Side> {
        match (self.mode, recommended) {
            (ParkMode::Manual, Some(side)) if side != self.side => Some(side),
            _ => None,
        }
    }
}

/// The displays of ours left parked on the other side after the user
/// changed `side`, and the one rule every path that releases, expires,
/// moves or hands out a display consults (ADR 0026).
///
/// While any of them is busy, with a session or windows, the old side is
/// frozen: none of its displays goes anywhere. Moving a busy display moves
/// only its viewport and leaves its windows off every display (#204, ADR
/// 0018), and releasing or moving an idle one there could leave a busy one
/// floating, which macOS answers by moving displays itself. A frozen spare
/// is no spare: no session takes it and it counts toward no spare target,
/// so a new display goes to the new side. Once nothing on the old side is
/// busy, its idle displays all go at once.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OldSide {
    /// Ours parked safely on the side opposite the current one.
    parked: Vec<u32>,
    /// Those of them with a session.
    in_use: Vec<u32>,
    /// Those of them without one that still have windows on them.
    with_windows: Vec<u32>,
    /// Nobody has counted the windows on the unused displays since the
    /// user last changed the side (`unprobed`).
    unprobed: bool,
}

impl OldSide {
    /// The old side as `screens` show it. `in_use` are the displays with a
    /// session; `with_windows` the others that still have windows on them,
    /// spares or ended displays holding a stray window.
    pub fn new(screens: &[Screen], side: Side, in_use: &[u32], with_windows: &[u32]) -> Self {
        let other = side.other();
        let parked: Vec<u32> = screens
            .iter()
            .filter(|s| matches!(s.role, Role::Ours { .. }))
            .filter(|s| out_of_the_way(&s.rect, screens, other))
            .map(|s| s.id)
            .collect();
        let among = |ids: &[u32]| -> Vec<u32> {
            parked
                .iter()
                .copied()
                .filter(|id| ids.contains(id))
                .collect()
        };
        let in_use = among(in_use);
        let with_windows = among(with_windows)
            .into_iter()
            .filter(|id| !in_use.contains(id))
            .collect();
        Self {
            parked,
            in_use,
            with_windows,
            unprobed: false,
        }
    }

    /// The old side when the windows on its unused displays have not been
    /// counted since the user last changed the side: a probe from before
    /// the change says nothing about them. Every display there stays, and
    /// none is released or crosses, until a probe has counted them.
    pub fn unprobed(screens: &[Screen], side: Side, in_use: &[u32]) -> Self {
        Self {
            unprobed: true,
            ..Self::new(screens, side, in_use, &[])
        }
    }

    /// The old side as a display just made or handed out sees it: the
    /// displays in `ids` are no part of it, wherever macOS put them. A new
    /// display that macOS restores to a spot on the old side parks on the
    /// current side like any other; it is never frozen where it landed.
    #[must_use]
    pub fn arriving(&self, ids: &[u32]) -> Self {
        let rest = |of: &[u32]| -> Vec<u32> {
            of.iter().copied().filter(|id| !ids.contains(id)).collect()
        };
        Self {
            parked: rest(&self.parked),
            in_use: rest(&self.in_use),
            with_windows: rest(&self.with_windows),
            unprobed: self.unprobed,
        }
    }

    /// Displays are parked on the old side and one there is in use, has
    /// windows or is not probed yet: they are frozen.
    pub fn busy(&self) -> bool {
        !self.parked.is_empty()
            && (self.unprobed || !self.in_use.is_empty() || !self.with_windows.is_empty())
    }

    /// The displays that keep the old side frozen: those with a session
    /// first, then the unused ones with windows. What a refusal names, so
    /// its reader knows what has to end.
    pub fn busy_ids(&self) -> Vec<u32> {
        [self.in_use.as_slice(), self.with_windows.as_slice()].concat()
    }

    /// The rule: a frozen display is not released, expired, moved or
    /// handed out by any path, and counts toward no spare target.
    pub fn frozen(&self, id: u32) -> bool {
        self.busy() && self.parked.contains(&id)
    }

    /// Every frozen display, which `plan` sees as Fixed.
    pub fn frozen_ids(&self) -> Vec<u32> {
        if self.busy() {
            self.parked.clone()
        } else {
            Vec::new()
        }
    }

    /// The old side once display `id`'s session ends, `windows` left on
    /// it: frozen still if anything else there is busy, or if windows stay.
    #[must_use]
    pub fn ending(&self, id: u32, windows: bool) -> Self {
        let mut next = self.clone();
        next.in_use.retain(|&d| d != id);
        if windows && self.parked.contains(&id) && !next.with_windows.contains(&id) {
            next.with_windows.push(id);
        }
        next
    }

    /// Whether display `id` goes now, with the rest of the old side, in one
    /// display change, by release: nothing there has a session, and only
    /// windows idle tidy couldn't move back keep it busy. Releasing brings
    /// those windows to the user's screen, as releasing a display always
    /// does; moving the display would leave them off every display.
    pub fn releases(&self, id: u32) -> bool {
        !self.unprobed
            && self.in_use.is_empty()
            && !self.with_windows.is_empty()
            && self.parked.contains(&id)
    }

    /// Whether display `id` stays when idle tidy would let it go: frozen,
    /// and not going with the whole old side (`releases`).
    pub fn stays(&self, id: u32) -> bool {
        self.frozen(id) && !self.releases(id)
    }

    /// Whether idle displays wait on the old side with nothing busy there:
    /// `Core` parks again, and they all cross in one display change.
    pub fn thawed(&self) -> bool {
        !self.busy() && !self.parked.is_empty()
    }
}

/// `screens` with the displays in `ids` as `Role::Fixed`: displays of ours
/// that `plan` keeps clear of and never moves, as the frozen ones of
/// `OldSide`.
pub fn as_fixed(screens: &[Screen], ids: &[u32]) -> Vec<Screen> {
    screens
        .iter()
        .map(|&s| {
            if ids.contains(&s.id) {
                Screen {
                    role: Role::Fixed,
                    ..s
                }
            } else {
                s
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
