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
//! between them, and not in a bottom corner, where AeroSpace hides the
//! windows of other workspaces and a display would show them to agents.
//!
//! The side matters to Universal Control: it attaches a linked Mac to the
//! outermost display on the left or right of all displays, Agent Displays
//! included (ADR 0026). Parked left, the user's rightmost display keeps the
//! right edge (`outer_edge_is_users`). `Left` runs the `Right` rule on the
//! screens mirrored around x = 0, so every rule above holds on both sides.

use crate::model::{DisplayId, Rect, WindowTarget};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Role {
    /// One of the user's displays.
    User,
    /// A display Agent Screen doesn't place but must keep clear of: another
    /// instance's, or AeroSpace's closet.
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
    pub const ALL: [Side; 2] = [Side::Left, Side::Right];

    /// The name the setting's file and the control socket use.
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Left => "left",
            Side::Right => "right",
        }
    }

    /// A side from `as_str`'s names. None for anything else, such as a
    /// value a later version writes.
    pub fn parse(text: &str) -> Option<Side> {
        match text.trim() {
            "left" => Some(Side::Left),
            "right" => Some(Side::Right),
            _ => None,
        }
    }

    pub fn other(self) -> Side {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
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
            ParkMode::Auto => "auto",
            ParkMode::Manual => "manual",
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
    pub const ALL: [ParkChoice; 3] = [
        ParkChoice::Auto,
        ParkChoice::Side(Side::Left),
        ParkChoice::Side(Side::Right),
    ];

    /// The name the control socket uses: `auto`, `left` or `right`.
    pub fn as_str(self) -> &'static str {
        match self {
            ParkChoice::Auto => "auto",
            ParkChoice::Side(side) => side.as_str(),
        }
    }

    pub fn parse(text: &str) -> Option<ParkChoice> {
        match text.trim() {
            "auto" => Some(ParkChoice::Auto),
            other => Side::parse(other).map(ParkChoice::Side),
        }
    }
}

/// The setting as `park-side-<instance>.json` keeps it:
/// `{"side": "left" | "right", "mode": "auto" | "manual"}`. `side` is
/// always the side in effect, so AeroSpace's closet, which reads only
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
    pub fn parse(text: Option<&str>) -> ParkSetting {
        let value = text.and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok());
        let field = |name: &str| {
            value
                .as_ref()
                .and_then(|v| v.get(name))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        };
        ParkSetting {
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
    pub fn chosen(self, choice: ParkChoice, recommended: Option<Side>) -> ParkSetting {
        match choice {
            ParkChoice::Auto => ParkSetting {
                mode: ParkMode::Auto,
                side: recommended.unwrap_or(self.side),
            },
            ParkChoice::Side(side) => ParkSetting {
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

/// `rect` mirrored around x = 0. Mirroring twice gives `rect` back.
fn mirror(rect: &Rect) -> Rect {
    Rect::new(flip(rect.x, rect.width), rect.y, rect.width, rect.height)
}

/// The mirrored x of a span starting at `x`, `width` wide; never -0.
fn flip(x: f64, width: f64) -> f64 {
    -(x + width) + 0.0
}

/// `screens` as the `Right` rule sees them for `side`: as they are for
/// `Right`, mirrored around x = 0 for `Left`.
fn facing(screens: &[Screen], side: Side) -> Vec<Screen> {
    screens
        .iter()
        .map(|&s| match side {
            Side::Right => s,
            Side::Left => Screen {
                rect: mirror(&s.rect),
                ..s
            },
        })
        .collect()
}

/// The corner Agent Screen's displays grow from on `side`: the top corner
/// of the outermost user display there, the topmost one when several end
/// at the same x. Every user display ends at or inside it, and none of
/// those ending there reaches above it.
pub fn corner(screens: &[Screen], side: Side) -> Option<(f64, f64)> {
    let (x, y) = corner_right(&facing(screens, side))?;
    Some(match side {
        Side::Right => (x, y),
        Side::Left => (flip(x, 0.), y),
    })
}

/// Where each of Agent Screen's displays goes on `side`, as origins. Empty
/// when the user has no display of their own to arrange around. `Right` is
/// `plan_right`; `Left` is its mirror image.
pub fn plan(screens: &[Screen], side: Side) -> Vec<(u32, (f64, f64))> {
    match side {
        Side::Right => plan_right(screens),
        Side::Left => plan_right(&facing(screens, side))
            .into_iter()
            .map(|(id, (x, y))| {
                let width = screens
                    .iter()
                    .find(|s| s.id == id)
                    .map_or(0., |s| s.rect.width);
                (id, (flip(x, width), y))
            })
            .collect(),
    }
}

/// Whether an Agent Display at `rect` is out of the cursor's way on
/// `side`: beyond every user display there, no lower than the top of the
/// outermost one, over none of them, and touching each at most at a corner
/// point. One the user dragged elsewhere is not. False without a user
/// display.
pub fn out_of_the_way(rect: &Rect, screens: &[Screen], side: Side) -> bool {
    match side {
        Side::Right => out_of_the_way_right(rect, screens),
        Side::Left => out_of_the_way_right(&mirror(rect), &facing(screens, side)),
    }
}

/// The invariant `Side` exists for: the edge of all displays' bounding box
/// opposite `side` belongs to a user display, so Universal Control attaches
/// a Mac linked on that side to the user's display, not an Agent Display.
/// Fixed displays are left out: another instance parks by its own setting,
/// and AeroSpace places its closet. False without a user display.
pub fn outer_edge_is_users(screens: &[Screen], side: Side) -> bool {
    let edge = |s: &Screen| match side {
        Side::Left => s.rect.max_x(),
        Side::Right => -s.rect.x,
    };
    let counted = screens.iter().filter(|s| s.role != Role::Fixed);
    let users = counted.clone().filter(|s| s.role == Role::User).map(edge);
    match users.reduce(f64::max) {
        Some(user) => counted.map(edge).all(|e| e <= user),
        None => false,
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
    pub fn new(screens: &[Screen], side: Side, in_use: &[u32], with_windows: &[u32]) -> OldSide {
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
        OldSide {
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
    pub fn unprobed(screens: &[Screen], side: Side, in_use: &[u32]) -> OldSide {
        OldSide {
            unprobed: true,
            ..OldSide::new(screens, side, in_use, &[])
        }
    }

    /// The old side as a display just made or handed out sees it: the
    /// displays in `ids` are no part of it, wherever macOS put them. A new
    /// display that macOS restores to a spot on the old side parks on the
    /// current side like any other; it is never frozen where it landed.
    pub fn arriving(&self, ids: &[u32]) -> OldSide {
        let rest = |of: &[u32]| -> Vec<u32> {
            of.iter().copied().filter(|id| !ids.contains(id)).collect()
        };
        OldSide {
            parked: rest(&self.parked),
            in_use: rest(&self.in_use),
            with_windows: rest(&self.with_windows),
            unprobed: self.unprobed,
        }
    }

    fn busy(&self) -> bool {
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
    pub fn ending(&self, id: u32, windows: bool) -> OldSide {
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

/// The `Right` rule's corner: the top-right corner of the rightmost user
/// display, the topmost one when several end at the same x.
fn corner_right(screens: &[Screen]) -> Option<(f64, f64)> {
    screens
        .iter()
        .filter(|s| s.role == Role::User)
        .map(|s| (s.rect.max_x(), s.rect.y))
        .reduce(|a, b| {
            if b.0 > a.0 || (b.0 == a.0 && b.1 < a.1) {
                b
            } else {
                a
            }
        })
}

/// The `Right` rule's plan: where each of Agent Screen's displays goes, as
/// origins.
///
/// Displays of ours that are already `out_of_the_way`, overlap neither a fixed
/// display nor an earlier display of ours, and stay attached to the user's
/// screens keep their origins: moving a live display in CoreGraphics moves only
/// its viewport while WindowServer leaves windows at their global coordinates,
/// which would hand one display's windows to whichever display took its old
/// slot (#204). If a vacated slot would leave a pinned display floating, macOS
/// would refuse the layout and move displays itself, so `plan` unpins one
/// disconnected display at a time from the far end until every display is
/// connected to a user screen. The rows of the unparked displays are as wide
/// as `wrap_width` picks.
fn plan_right(screens: &[Screen]) -> Vec<(u32, (f64, f64))> {
    Grid::new(screens).map_or_else(Vec::new, |grid| grid.plan(grid.start + wrap_width(&grid)))
}

/// What `plan_right` lays out: the screens, the corner the grid grows from
/// (`start`, `top`), the width of the user's displays, the fixed displays it
/// keeps clear of, and ours in serial order.
struct Grid<'a> {
    screens: &'a [Screen],
    start: f64,
    top: f64,
    users_width: f64,
    fixed: Vec<Rect>,
    ours: Vec<(u64, u32, Rect)>,
}

impl<'a> Grid<'a> {
    /// None without a user display to arrange around.
    fn new(screens: &'a [Screen]) -> Option<Grid<'a>> {
        let user = user_bounds(screens)?;
        let (right, top) = corner_right(screens)?;
        // Keep clear of fixed displays above the corner: another instance's
        // grid. AeroSpace's closet hangs below, out of the way.
        let fixed: Vec<Rect> = screens
            .iter()
            .filter(|s| s.role == Role::Fixed && s.rect.y < top && s.rect.max_x() > right)
            .map(|s| s.rect)
            .collect();
        let mut start = right;
        while let Some(end) = fixed
            .iter()
            .filter(|f| f.x <= start && f.max_x() > start)
            .map(|f| f.max_x())
            .reduce(f64::max)
        {
            start = end;
        }
        let mut ours: Vec<(u64, u32, Rect)> = screens
            .iter()
            .filter_map(|s| match s.role {
                Role::Ours { order } => Some((order, s.id, s.rect)),
                _ => None,
            })
            .collect();
        ours.sort_by_key(|&(order, id, _)| (order, id));
        Some(Grid {
            screens,
            start,
            top,
            users_width: user.width,
            fixed,
            ours,
        })
    }

    /// The plan with rows that end at `row_limit`. Pinned displays keep their
    /// origins; if a vacated slot would leave one floating, it is unpinned,
    /// one at a time from the far end, until every display is connected.
    fn plan(&self, row_limit: f64) -> Vec<(u32, (f64, f64))> {
        let ours = &self.ours;
        let mut pinned_allowed: Vec<u32> = ours.iter().map(|&(_, id, _)| id).collect();
        loop {
            let placed = place_grid(
                self.screens,
                self.start,
                self.top,
                row_limit,
                &self.fixed,
                ours,
                &pinned_allowed,
            );
            let planned_screens = with_origins(self.screens, &placed);
            let reached = reachable_from_user(&planned_screens);
            let drop_pin = pinned_allowed
                .iter()
                .copied()
                .filter(|id| !reached.contains(id))
                .max_by(|&a, &b| {
                    let ra = ours.iter().find(|&&(_, id, _)| id == a).unwrap().2;
                    let rb = ours.iter().find(|&&(_, id, _)| id == b).unwrap().2;
                    (-ra.y, ra.x)
                        .partial_cmp(&(-rb.y, rb.x))
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            match drop_pin {
                Some(id) => pinned_allowed.retain(|&p| p != id),
                None => return placed,
            }
        }
    }
}

/// How wide a row of the grid is: as wide as the user's displays, or wider
/// when that brings the whole arrangement closer to square, so System
/// Settings' Arrange page shrinks the user's displays less (ADR 0018).
///
/// Each candidate holds a whole number of the widest of ours. Each is
/// scored on the bounding box of everything after its plan: user displays,
/// fixed ones, pinned displays where they stay, and the grid in its actual
/// sizes. The score is the box's longer side. A candidate that leaves a
/// display floating is skipped. A candidate beats the user's width only
/// when it moves fewer parked displays, or as few with a strictly lower
/// score, so an arrangement with nothing to gain packs as before.
/// A row is never narrower than the user's displays.
fn wrap_width(grid: &Grid) -> f64 {
    let users_width = grid.users_width;
    // The longer side of everything's bounding box after a plan.
    let score = |after: &[Screen]| -> f64 {
        after
            .iter()
            .map(|s| s.rect)
            .reduce(|a, b| a.union(&b))
            .map_or(0., |b| b.width.max(b.height))
    };
    // Parked displays a plan moves. Each is live, and its windows stay at
    // their global coordinates (#204), so fewer moves beat a smaller box.
    let moved = |planned: &[(u32, (f64, f64))]| -> usize {
        grid.ours
            .iter()
            .filter(|&&(_, id, r)| {
                out_of_the_way_right(&r, grid.screens)
                    && planned.iter().any(|&(p, at)| p == id && at != (r.x, r.y))
            })
            .count()
    };
    let widths = grid.ours.iter().map(|&(_, _, r)| r.width);
    let widest = widths.clone().fold(0., f64::max);
    let total: f64 = widths.sum();
    let planned = grid.plan(grid.start + users_width);
    let mut best = users_width;
    let mut best_rank = (
        moved(&planned),
        score(&with_origins(grid.screens, &planned)),
    );
    for columns in 1..=grid.ours.len() {
        let row_width = columns as f64 * widest;
        if row_width <= users_width {
            continue;
        }
        let planned = grid.plan(grid.start + row_width);
        let after = with_origins(grid.screens, &planned);
        let rank = (moved(&planned), score(&after));
        if connected(&after)
            && (rank.0 < best_rank.0 || (rank.0 == best_rank.0 && rank.1 < best_rank.1))
        {
            (best, best_rank) = (row_width, rank);
        }
        if row_width >= total {
            break;
        }
    }
    best
}

fn place_grid(
    screens: &[Screen],
    start: f64,
    top: f64,
    row_limit: f64,
    fixed: &[Rect],
    ours: &[(u64, u32, Rect)],
    pinned_allowed: &[u32],
) -> Vec<(u32, (f64, f64))> {
    let mut obstacles = fixed.to_vec();
    let mut placed: Vec<(u64, u32, (f64, f64))> = Vec::with_capacity(ours.len());
    let mut unparked: Vec<(u64, u32, Rect)> = Vec::new();
    for &(order, id, rect) in ours {
        if pinned_allowed.contains(&id)
            && out_of_the_way_right(&rect, screens)
            && obstacles.iter().all(|o| !rect.intersects(o))
        {
            obstacles.push(rect);
            placed.push((order, id, (rect.x, rect.y)));
        } else {
            unparked.push((order, id, rect));
        }
    }
    let (mut x, mut bottom, mut row_top) = (start, top, top);
    for (order, id, rect) in unparked {
        loop {
            if x > start && x + rect.width > row_limit {
                x = start;
                bottom = row_top;
            }
            let y = bottom - rect.height;
            let candidate = Rect::new(x, y, rect.width, rect.height);
            if let Some(hit) = obstacles
                .iter()
                .filter(|o| candidate.intersects(o))
                .max_by(|a, b| a.max_x().total_cmp(&b.max_x()))
            {
                row_top = row_top.min(hit.y);
                x = hit.max_x();
                continue;
            }
            obstacles.push(candidate);
            placed.push((order, id, (x, y)));
            x += rect.width;
            row_top = row_top.min(y);
            break;
        }
    }
    placed.sort_by_key(|&(order, id, _)| (order, id));
    placed.into_iter().map(|(_, id, at)| (id, at)).collect()
}

fn with_origins(screens: &[Screen], origins: &[(u32, (f64, f64))]) -> Vec<Screen> {
    screens
        .iter()
        .map(|&s| {
            if let Some(&(_, (x, y))) = origins.iter().find(|&&(id, _)| id == s.id) {
                Screen {
                    rect: Rect::new(x, y, s.rect.width, s.rect.height),
                    ..s
                }
            } else {
                s
            }
        })
        .collect()
}

/// Whether two display rectangles touch at least at a corner point.
fn touches(a: &Rect, b: &Rect) -> bool {
    a.x <= b.max_x() && b.x <= a.max_x() && a.y <= b.max_y() && b.y <= a.max_y()
}

fn reachable_from_user(screens: &[Screen]) -> Vec<u32> {
    let mut visited = vec![false; screens.len()];
    let mut stack = Vec::new();
    for (i, s) in screens.iter().enumerate() {
        if s.role == Role::User {
            visited[i] = true;
            stack.push(i);
        }
    }
    while let Some(cur) = stack.pop() {
        for (j, other) in screens.iter().enumerate() {
            if !visited[j] && touches(&screens[cur].rect, &other.rect) {
                visited[j] = true;
                stack.push(j);
            }
        }
    }
    screens
        .iter()
        .enumerate()
        .filter(|&(i, _)| visited[i])
        .map(|(_, s)| s.id)
        .collect()
}

/// Whether every `Role::Ours` display in `screens` reaches a `Role::User`
/// display through displays that touch at an edge or corner. macOS refuses an
/// arrangement with a floating display and moves displays itself without
/// moving their windows.
pub fn connected(screens: &[Screen]) -> bool {
    let has_user = screens.iter().any(|s| s.role == Role::User);
    if !has_user {
        return true;
    }
    let reached = reachable_from_user(screens);
    screens
        .iter()
        .filter(|s| matches!(s.role, Role::Ours { .. }))
        .all(|s| reached.contains(&s.id))
}

/// Reconciles geometric display placement with explicit placement/handover
/// records (#204). While a window sits on any virtual display (`on_virtual`),
/// its active `recorded_owner` wins over transient viewport shifts; once the
/// window returns to the user's physical screen (`!on_virtual`), geometry wins
/// so strays and user-returned windows behave normally.
pub fn resolve_display_owner(
    geom_display: Option<DisplayId>,
    on_virtual: bool,
    recorded_owner: Option<DisplayId>,
) -> Option<DisplayId> {
    if !on_virtual {
        return None;
    }
    recorded_owner.or(geom_display)
}

/// Whether a window with global `bounds` belongs to `area` when the other
/// online displays cover `others`: it intersects `area`, and no other display
/// contains its center instead.
pub fn window_belongs_to_area(bounds: &Rect, area: &Rect, others: &[Rect]) -> bool {
    let center = bounds.mid();
    bounds.intersects(area) && (area.contains(center) || !others.iter().any(|o| o.contains(center)))
}

/// The display a window with global `bounds` belongs to among `displays`:
/// the one holding its center, or else, with its center off every display,
/// the first it overlaps. The same rule `effective_agent_display` applies by
/// geometry, so asking whose window it is and moving it agree (#414).
pub fn display_holding(bounds: &Rect, displays: &[(DisplayId, Rect)]) -> Option<DisplayId> {
    let center = bounds.mid();
    if let Some(&(id, _)) = displays
        .iter()
        .find(|(_, area)| area.contains(center) && bounds.intersects(area))
    {
        return Some(id);
    }
    displays.iter().find_map(|&(id, area)| {
        let others: Vec<Rect> = displays
            .iter()
            .filter(|&&(other, _)| other != id)
            .map(|&(_, r)| r)
            .collect();
        window_belongs_to_area(bounds, &area, &others).then_some(id)
    })
}

/// Single source of truth for which virtual Agent Display owns a window
/// (#204, ADR 0018), plus the display rect its local coordinates are relative
/// to. `displays` lists every online display as `(id, area, is_agent_virtual)`.
///
/// - A window whose geometry places it on a user screen (`!is_agent_virtual`)
///   belongs to no Agent Display (`None`).
/// - While a window sits geometrically on any virtual Agent Display
///   (`is_agent_virtual`), an active `recorded_owner` wins over geometry across
///   every caller.
pub fn effective_agent_display(
    bounds: &Rect,
    displays: &[(DisplayId, Rect, bool)],
    recorded_owner: Option<DisplayId>,
) -> Option<(DisplayId, Rect)> {
    let center = bounds.mid();
    let mut geom = displays
        .iter()
        .copied()
        .find(|&(_, area, _)| area.contains(center) && bounds.intersects(&area));
    if geom.is_none() {
        for &(id, area, is_agent) in displays {
            let others: Vec<Rect> = displays
                .iter()
                .filter(|&&(oid, _, _)| oid != id)
                .map(|&(_, r, _)| r)
                .collect();
            if window_belongs_to_area(bounds, &area, &others) {
                geom = Some((id, area, is_agent));
                break;
            }
        }
    }
    let (geom_id, geom_area, on_virtual) = geom?;
    let owner = resolve_display_owner(on_virtual.then_some(geom_id), on_virtual, recorded_owner)?;
    let base = if owner == geom_id {
        geom_area
    } else {
        displays
            .iter()
            .find(|&&(id, _, _)| id == owner)
            .map_or(geom_area, |&(_, area, _)| area)
    };
    Some((owner, base))
}

pub type WindowShift = (WindowTarget, Rect);
pub type DisplayMove = (DisplayId, Rect, Rect);

pub const MAX_PENDING_SHIFT_FAILURES: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq)]
struct PendingShift {
    target: WindowTarget,
    display: DisplayId,
    failed_bounds: Rect,
    dest: Rect,
    failures: u32,
}

/// Serializes window-shift planning and tracks each adopted display's verified
/// `parked_rects` baseline with a monotonic generation counter (H1).
/// Overlapping `ScreensChanged` notifications coalesce into a single follow-up
/// pass (`rerun`) that starts only after in-flight AX moves finish, so
/// unrecorded windows never shift twice and stale runs cannot overwrite newer
/// baselines. Failed AX moves stay in `pending_shifts` (rebased across any
/// further display moves) while the window stays at its failed frame, and
/// expire after [`MAX_PENDING_SHIFT_FAILURES`] failures (`L1`, `L2`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReparkState {
    parked_rects: BTreeMap<DisplayId, Rect>,
    pending_shifts: BTreeMap<u32, PendingShift>,
    planned_in_pass: BTreeMap<u32, (DisplayId, Rect, Rect)>,
    in_flight: bool,
    rerun: bool,
    generation: u64,
}

impl ReparkState {
    pub fn note_adopted(&mut self, id: DisplayId, rect: Rect) {
        if rect.width > 0.0 && rect.height > 0.0 {
            self.parked_rects.insert(id, rect);
        }
    }

    pub fn remove_display(&mut self, id: DisplayId) {
        self.parked_rects.remove(&id);
        self.pending_shifts.retain(|_, ps| ps.display != id);
        self.planned_in_pass.retain(|_, (d, _, _)| *d != id);
    }

    #[cfg(test)]
    fn parked_rect(&self, id: DisplayId) -> Option<Rect> {
        self.parked_rects.get(&id).copied()
    }

    pub fn has_pending_retries(&self, adopted: &[DisplayId]) -> bool {
        self.pending_shifts
            .values()
            .any(|ps| adopted.contains(&ps.display))
    }

    pub fn max_pending_failures(&self, adopted: &[DisplayId]) -> u32 {
        self.pending_shifts
            .values()
            .filter(|ps| adopted.contains(&ps.display))
            .map(|ps| ps.failures)
            .max()
            .unwrap_or(0)
    }

    /// Start a serialized shift pass for `adopted` displays. If a pass is
    /// already running, marks `rerun` and returns `None`.
    pub fn begin(&mut self, adopted: &[DisplayId]) -> Option<(u64, Vec<(DisplayId, Rect)>)> {
        if self.in_flight {
            self.rerun = true;
            return None;
        }
        self.in_flight = true;
        self.rerun = false;
        self.generation += 1;
        self.planned_in_pass.clear();
        let snapshot = adopted
            .iter()
            .filter_map(|&id| self.parked_rects.get(&id).copied().map(|r| (id, r)))
            .collect();
        Some((self.generation, snapshot))
    }

    /// Compute window shifts for `generation` from the current `parked_rects`
    /// baseline to `settled`, advancing `parked_rects` atomically so a later
    /// pass sees the updated origins, and including any previously failed
    /// shifts whose window has not yet reached its destination.
    pub fn plan_shifts(
        &mut self,
        generation: u64,
        adopted: &[DisplayId],
        settled: &[(DisplayId, Rect)],
        stationary: &[Rect],
        windows: &[(WindowTarget, Rect, Option<DisplayId>)],
    ) -> (Vec<WindowShift>, Vec<DisplayMove>) {
        if !self.in_flight || generation != self.generation {
            return (Vec::new(), Vec::new());
        }
        let mut moved = Vec::new();
        for &(id, now) in settled {
            if !adopted.contains(&id) || now.width <= 0.0 || now.height <= 0.0 {
                continue;
            }
            if let Some(&old) = self.parked_rects.get(&id) {
                moved.push((id, old, now));
            }
        }
        let active_moves: Vec<DisplayMove> = moved
            .iter()
            .copied()
            .filter(|&(_, old, now)| (now.x - old.x).abs() > 0.5 || (now.y - old.y).abs() > 0.5)
            .collect();

        // Rebase any pending failed shifts whose display moved again.
        for &(id, old, now) in &active_moves {
            let resized =
                (now.width - old.width).abs() > 0.5 || (now.height - old.height).abs() > 0.5;
            for ps in self.pending_shifts.values_mut() {
                if ps.display == id {
                    let shifted = ps.dest.offset(now.x - old.x, now.y - old.y);
                    ps.dest = if resized {
                        shifted.kept_inside(&now)
                    } else {
                        shifted
                    };
                }
            }
        }

        let owned_shifts = window_shifts_with_owner(&moved, stationary, windows);
        for &(id, now) in settled {
            if adopted.contains(&id) && now.width > 0.0 && now.height > 0.0 {
                self.parked_rects.insert(id, now);
            }
        }

        self.planned_in_pass.clear();
        let mut shifts = Vec::new();
        for (target, owner, dest) in owned_shifts {
            let cur_bounds = windows
                .iter()
                .find(|&&(t, _, _)| t == target)
                .map_or(dest, |&(_, b, _)| b);
            self.planned_in_pass
                .insert(target.window_id, (owner, cur_bounds, dest));
            shifts.push((target, dest));
        }

        // Retry previously failed shifts only while the window still sits at
        // the frame it had when the shift failed (neither moved by the user /
        // `place_window` since, nor already at `dest`, `L1`).
        self.pending_shifts.retain(|&wid, ps| {
            if !adopted.contains(&ps.display) {
                return false;
            }
            let Some(&(_, cur_bounds, rec_owner)) =
                windows.iter().find(|&&(t, _, _)| t.window_id == wid)
            else {
                return false;
            };
            if rec_owner.is_some_and(|o| o != ps.display) {
                return false;
            }
            let arrived =
                (cur_bounds.x - ps.dest.x).abs() <= 2.0 && (cur_bounds.y - ps.dest.y).abs() <= 2.0;
            !arrived && same_frame(&cur_bounds, &ps.failed_bounds)
        });
        for ps in self.pending_shifts.values() {
            if let std::collections::btree_map::Entry::Vacant(e) =
                self.planned_in_pass.entry(ps.target.window_id)
            {
                e.insert((ps.display, ps.failed_bounds, ps.dest));
                shifts.push((ps.target, ps.dest));
            }
        }

        (shifts, active_moves)
    }

    /// Complete `generation` when every planned shift succeeded.
    pub fn finish(&mut self, generation: u64) -> bool {
        self.finish_with_failures(generation, &[]).0
    }

    /// Complete `generation`, recording `failed` targets so the next pass
    /// retries them up to [`MAX_PENDING_SHIFT_FAILURES`] failures. Returns
    /// `(rerun, first_failures)` where `first_failures` lists targets failing
    /// for the first time.
    pub fn finish_with_failures(
        &mut self,
        generation: u64,
        failed: &[WindowTarget],
    ) -> (bool, Vec<WindowTarget>) {
        if !self.in_flight || generation != self.generation {
            return (false, Vec::new());
        }
        let planned = std::mem::take(&mut self.planned_in_pass);
        for &wid in planned.keys() {
            if !failed.iter().any(|t| t.window_id == wid) {
                self.pending_shifts.remove(&wid);
            }
        }
        let mut first_failures = Vec::new();
        for &target in failed {
            let wid = target.window_id;
            let resolved = planned.get(&wid).copied().or_else(|| {
                self.pending_shifts
                    .get(&wid)
                    .map(|ps| (ps.display, ps.failed_bounds, ps.dest))
            });
            let Some((display, failed_bounds, dest)) = resolved else {
                continue;
            };
            let prev = self.pending_shifts.get(&wid).map_or(0, |ps| ps.failures);
            let failures = prev.saturating_add(1);
            if failures >= MAX_PENDING_SHIFT_FAILURES {
                self.pending_shifts.remove(&wid);
                continue;
            }
            self.pending_shifts.insert(
                wid,
                PendingShift {
                    target,
                    display,
                    failed_bounds,
                    dest,
                    failures,
                },
            );
            if failures == 1 {
                first_failures.push(target);
            }
        }
        self.in_flight = false;
        (std::mem::take(&mut self.rerun), first_failures)
    }
}

/// Whether two samples of a window's frame are the same frame, within the
/// rounding AX and CoreGraphics differ by. A repark shift runs only while
/// the window is still at the frame its pass sampled (`L1`, #413).
pub fn same_frame(a: &Rect, b: &Rect) -> bool {
    (a.x - b.x).abs() <= 2.0
        && (a.y - b.y).abs() <= 2.0
        && (a.width - b.width).abs() <= 4.0
        && (a.height - b.height).abs() <= 4.0
}

fn window_shifts_with_owner(
    moved: &[(DisplayId, Rect, Rect)],
    stationary_areas: &[Rect],
    windows: &[(WindowTarget, Rect, Option<DisplayId>)],
) -> Vec<(WindowTarget, DisplayId, Rect)> {
    let active_moves: Vec<(DisplayId, Rect, Rect)> = moved
        .iter()
        .copied()
        .filter(|&(_, old, new)| {
            new.width > 0.0
                && new.height > 0.0
                && ((new.x - old.x).abs() > 0.5 || (new.y - old.y).abs() > 0.5)
        })
        .collect();
    if active_moves.is_empty() {
        return Vec::new();
    }
    let all_old: Vec<(Option<DisplayId>, Rect)> = moved
        .iter()
        .map(|&(id, old, _)| (Some(id), old))
        .chain(stationary_areas.iter().map(|&r| (None, r)))
        .collect();
    let mut shifts: Vec<(WindowTarget, DisplayId, Rect)> = Vec::new();
    for &(id, old, new) in &active_moves {
        let others: Vec<Rect> = all_old
            .iter()
            .filter(|&&(oid, _)| oid != Some(id))
            .map(|&(_, r)| r)
            .collect();
        let resized = (new.width - old.width).abs() > 0.5 || (new.height - old.height).abs() > 0.5;
        for &(target, bounds, recorded_owner) in windows {
            if shifts.iter().any(|&(t, _, _)| t == target) {
                continue;
            }
            let belongs = match recorded_owner {
                Some(owner) => owner == id && bounds.intersects(&old),
                None => window_belongs_to_area(&bounds, &old, &others),
            };
            if belongs {
                let shifted = bounds.offset(new.x - old.x, new.y - old.y);
                let next = if resized {
                    shifted.kept_inside(&new)
                } else {
                    shifted
                };
                shifts.push((target, id, next));
            }
        }
    }
    shifts
}

/// A parking attempt succeeds once display `id`, one of Agent Screen's,
/// appears in the current arrangement out of the cursor's way on `side`,
/// wherever macOS put it. macOS may move a display off its planned origin,
/// as it attaches one it won't leave floating; only the safety rule counts.
/// An absent display or user screen is unverified, not success.
pub fn parked_safely(id: u32, screens: &[Screen], side: Side) -> bool {
    screens
        .iter()
        .find(|s| s.id == id && matches!(s.role, Role::Ours { .. }))
        .is_some_and(|s| out_of_the_way(&s.rect, screens, side))
}

/// Whether display `id` reaches a user display through displays that touch
/// it, at an edge or a corner. macOS won't keep a floating display: one
/// that isn't attached moves at the next display change, wherever it was
/// verified.
pub fn attached(id: u32, screens: &[Screen]) -> bool {
    reachable_from_user(screens).contains(&id)
}

/// The displays to put back where `before` had them, after a new display
/// (`new`) arrived and the screens are as in `now`. macOS adds a display
/// beside the main one and moves displays already there out of its way:
/// each display it moved goes back, so the user's monitors and parked
/// Agent Displays keep their places.
///
/// A display of ours attached to no user display before is not put back.
/// macOS attached it when the new display arrived, and its old spot would
/// float again, which macOS refuses, so the parking check could never
/// pass. The plan keeps it where macOS put it when that is out of the way,
/// and moves it otherwise.
pub fn put_back(now: &[Screen], before: &[(u32, (f64, f64))], new: u32) -> Vec<(u32, (f64, f64))> {
    let origin = |id: u32| before.iter().find(|&&(d, _)| d == id).map(|&(_, at)| at);
    // The displays as they were, the stand-in kept: just arrived ones,
    // which weren't there, left out.
    let was: Vec<Screen> = now
        .iter()
        .filter_map(|&s| match origin(s.id) {
            Some((x, y)) => Some(Screen {
                rect: Rect::new(x, y, s.rect.width, s.rect.height),
                ..s
            }),
            None => (s.id == STAND_IN && s.role == Role::User).then_some(s),
        })
        .collect();
    let reached = reachable_from_user(&was);
    now.iter()
        .filter(|s| s.id != new)
        .filter(|s| !matches!(s.role, Role::Ours { .. }) || reached.contains(&s.id))
        .filter_map(|s| {
            let at = origin(s.id)?;
            (at != (s.rect.x, s.rect.y)).then_some((s.id, at))
        })
        .collect()
}

/// The id `with_stand_in` gives its stand-in user display. CoreGraphics
/// never uses 0 for a display.
pub const STAND_IN: u32 = 0;

/// The screens as parking sees them while no user display is online at all:
/// the lid closed with no external screen, where only AeroSpace's closet,
/// which is no user display, holds the main display's place (#363). There
/// is nothing to keep clear, but a display parked anywhere could land on
/// the main display when it comes back. So a stand-in user display takes
/// the closet's bounds, at 0,0 where macOS put it in the main display's
/// place. Only parking sees it (tuck, `parked_safely`, the old side,
/// `connected`), never the landing check or the snapshot of the user's
/// displays: there is no user display there to land on or put back.
///
/// The stand-in is the closet and no larger. WindowServer keeps a display
/// only touching the displays online, so a spot beside a larger stand-in,
/// past the closet's edge, would snap back and never verify. A user display
/// larger than the closet that comes back later re-parks the displays by
/// the usual rules.
///
/// `screens` as they are while they hold a user display, while one is
/// online but asleep (`users_online`, where no spot can be verified, #286),
/// or with no closet, or one with a zero or non-finite size. Without a
/// closet macOS puts a sole virtual display at 0,0 as the main display:
/// nothing parks off it, and creation fails as before.
pub fn with_stand_in(screens: &[Screen], users_online: bool, closet: Option<Rect>) -> Vec<Screen> {
    let mut screens = screens.to_vec();
    let Some(rect) = closet.filter(|r| {
        [r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()) && r.width > 0. && r.height > 0.
    }) else {
        return screens;
    };
    if users_online || screens.iter().any(|s| s.role == Role::User) {
        return screens;
    }
    screens.push(Screen {
        id: STAND_IN,
        rect,
        role: Role::User,
    });
    screens
}

/// `out_of_the_way` for `Right`: right of every user display, no lower than
/// the top of the rightmost one.
fn out_of_the_way_right(rect: &Rect, screens: &[Screen]) -> bool {
    let Some((right, top)) = corner_right(screens) else {
        return false;
    };
    rect.x >= right
        && rect.max_y() <= top
        && screens
            .iter()
            .filter(|s| s.role == Role::User)
            .all(|s| !rect.intersects(&s.rect) && !shares_edge(rect, &s.rect))
}

/// Whether `a` and `b` touch along an edge segment of positive length,
/// where the pointer could cross from one to the other. Meeting at a
/// single corner point is not sharing an edge.
fn shares_edge(a: &Rect, b: &Rect) -> bool {
    let overlap = |a0: f64, a1: f64, b0: f64, b1: f64| a1.min(b1) > a0.max(b0);
    ((a.x == b.max_x() || a.max_x() == b.x) && overlap(a.y, a.max_y(), b.y, b.max_y()))
        || ((a.y == b.max_y() || a.max_y() == b.y) && overlap(a.x, a.max_x(), b.x, b.max_x()))
}

#[cfg(test)]
mod display_holding_tests {
    use super::*;

    const MAIN: Rect = Rect::new(0., 0., 1728., 1117.);
    const REVIEW: Rect = Rect::new(-1440., -900., 1440., 900.);

    #[test]
    fn the_display_with_the_center_holds_the_window() {
        let displays = [(1, MAIN), (2309, REVIEW)];
        let on_review = Rect::new(-1440., -868., 1440., 865.);
        assert_eq!(display_holding(&on_review, &displays), Some(2309));
        let on_main = Rect::new(100., 60., 1440., 865.);
        assert_eq!(display_holding(&on_main, &displays), Some(1));
    }

    #[test]
    fn a_window_with_its_center_off_every_display_belongs_to_the_one_it_overlaps() {
        let displays = [(1, MAIN), (2309, REVIEW)];
        // Center at (-1500, -500): left of the review display, on no display.
        let straddling = Rect::new(-2300., -700., 1600., 400.);
        assert_eq!(display_holding(&straddling, &displays), Some(2309));
        let effective =
            effective_agent_display(&straddling, &[(1, MAIN, false), (2309, REVIEW, true)], None)
                .map(|(id, _)| id);
        assert_eq!(effective, Some(2309), "the same display as the owner rule");
    }

    #[test]
    fn a_window_on_no_display_belongs_to_none() {
        let displays = [(1, MAIN), (2309, REVIEW)];
        let lost = Rect::new(-5000., -5000., 400., 300.);
        assert_eq!(display_holding(&lost, &displays), None);
    }
}

#[cfg(test)]
mod park_setting_tests {
    use super::*;

    #[test]
    fn no_file_or_no_mode_reads_as_auto() {
        assert_eq!(ParkSetting::parse(None), ParkSetting::default());
        assert_eq!(ParkSetting::default().mode, ParkMode::Auto);
        assert_eq!(ParkSetting::default().side, Side::Right);
        // As 0.1.49 wrote it: a side, no mode.
        assert_eq!(
            ParkSetting::parse(Some(r#"{"side":"left"}"#)),
            ParkSetting {
                mode: ParkMode::Auto,
                side: Side::Left
            }
        );
        assert_eq!(
            ParkSetting::parse(Some(r#"{"side":"left","mode":"manual"}"#)),
            ParkSetting {
                mode: ParkMode::Manual,
                side: Side::Left
            }
        );
        // Unknown values and broken files fall back.
        assert_eq!(
            ParkSetting::parse(Some(r#"{"side":"up","mode":"later"}"#)),
            ParkSetting::default()
        );
        assert_eq!(ParkSetting::parse(Some("{")), ParkSetting::default());
    }

    #[test]
    fn the_file_always_names_the_side_in_effect() {
        // AeroSpace's ClosetSide.swift reads `side` alone: "left", else right.
        let auto_left = ParkSetting {
            mode: ParkMode::Auto,
            side: Side::Left,
        };
        let text = auto_left.to_json();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["side"], "left");
        assert_eq!(v["mode"], "auto");
        assert_eq!(ParkSetting::parse(Some(&text)), auto_left);
    }

    #[test]
    fn auto_follows_the_peer_and_manual_never_moves() {
        let auto = ParkSetting::default();
        assert_eq!(auto.follow(Some(Side::Left)), Some(Side::Left));
        assert_eq!(auto.follow(Some(Side::Right)), None);
        assert_eq!(auto.follow(None), None);
        let manual = ParkSetting {
            mode: ParkMode::Manual,
            side: Side::Right,
        };
        assert_eq!(manual.follow(Some(Side::Left)), None);
        assert_eq!(manual.conflict(Some(Side::Left)), Some(Side::Left));
        assert_eq!(manual.conflict(Some(Side::Right)), None);
        assert_eq!(manual.conflict(None), None);
        assert_eq!(auto.conflict(Some(Side::Left)), None);
    }

    #[test]
    fn choosing_sets_the_mode_and_the_side() {
        let manual_left = ParkSetting {
            mode: ParkMode::Manual,
            side: Side::Left,
        };
        assert_eq!(manual_left.choice(), ParkChoice::Side(Side::Left));
        let auto = manual_left.chosen(ParkChoice::Auto, None);
        assert_eq!(auto.mode, ParkMode::Auto);
        assert_eq!(auto.side, Side::Left, "no peer: the side stays");
        assert_eq!(
            manual_left.chosen(ParkChoice::Auto, Some(Side::Right)).side,
            Side::Right
        );
        assert_eq!(
            auto.chosen(ParkChoice::Side(Side::Right), Some(Side::Left)),
            ParkSetting {
                mode: ParkMode::Manual,
                side: Side::Right
            }
        );
        for choice in ParkChoice::ALL {
            assert_eq!(ParkChoice::parse(choice.as_str()), Some(choice));
        }
        assert_eq!(ParkChoice::parse("middle"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: Side = Side::Right;
    const L: Side = Side::Left;

    fn user(id: u32, x: f64, y: f64, w: f64, h: f64) -> Screen {
        Screen {
            id,
            rect: Rect::new(x, y, w, h),
            role: Role::User,
        }
    }
    fn ours(id: u32, order: u64, w: f64, h: f64) -> Screen {
        // Wherever macOS put it.
        Screen {
            id,
            rect: Rect::new(0., 1117., w, h),
            role: Role::Ours { order },
        }
    }
    fn rects(screens: &[Screen], plan: &[(u32, (f64, f64))]) -> Vec<Rect> {
        plan.iter()
            .map(|&(id, (x, y))| {
                let r = screens.iter().find(|s| s.id == id).unwrap().rect;
                Rect::new(x, y, r.width, r.height)
            })
            .collect()
    }
    /// This Mac: the built-in display with an external one above it.
    fn desk() -> Vec<Screen> {
        vec![
            user(1, 0., 0., 1728., 1117.),
            user(2, 1003., -1080., 1920., 1080.),
        ]
    }

    #[test]
    fn one_display_touches_the_users_only_at_the_top_right_corner() {
        let mut s = desk();
        s.push(ours(10, 1, 1280., 800.));
        assert_eq!(plan(&s, R), vec![(10, (2923., -1880.))]);
    }

    #[test]
    fn displays_fill_rows_as_wide_as_the_users_and_stack_upward() {
        let mut s = desk();
        for i in 0..5 {
            s.push(ours(10 + i, i as u64, 1280., 800.));
        }
        let placed = rects(&s, &plan(&s, R));
        // Two to a row on a desk 2923 wide: three rows, not a strip 6400 wide.
        assert_eq!(
            placed.iter().map(|r| (r.x, r.y)).collect::<Vec<_>>(),
            vec![
                (2923., -1880.),
                (4203., -1880.),
                (2923., -2680.),
                (4203., -2680.),
                (2923., -3480.),
            ]
        );
        for (i, r) in placed.iter().enumerate() {
            assert!(out_of_the_way(r, &s, R));
            assert!(s[..2].iter().all(|u| !r.intersects(&u.rect)));
            assert!(placed[i + 1..].iter().all(|o| !r.intersects(o)));
        }
    }

    #[test]
    fn the_same_set_lands_in_the_same_places_whatever_the_order_listed() {
        let mut a = desk();
        a.extend([
            ours(10, 3, 1280., 800.),
            ours(11, 1, 1728., 1117.),
            ours(12, 2, 1280., 800.),
        ]);
        let mut b = a.clone();
        b.reverse();
        let (mut pa, mut pb) = (plan(&a, R), plan(&b, R));
        pa.sort_by_key(|p| p.0);
        pb.sort_by_key(|p| p.0);
        assert_eq!(pa, pb);
        // Serial order: 11 first, at the corner.
        assert_eq!(plan(&a, R)[0], (11, (2923., -2197.)));
    }

    #[test]
    fn a_display_wider_than_a_row_still_gets_a_row_of_its_own() {
        let mut s = vec![user(1, 0., 0., 1000., 800.)];
        s.extend([ours(10, 1, 1728., 1117.), ours(11, 2, 1728., 1117.)]);
        assert_eq!(
            plan(&s, R),
            vec![(10, (1000., -1117.)), (11, (1000., -2234.))]
        );
    }

    #[test]
    fn another_instances_displays_are_kept_clear_of_and_the_closet_is_not_in_the_way() {
        let mut s = desk();
        s.push(Screen {
            id: 50,
            rect: Rect::new(2923., -1880., 1280., 800.),
            role: Role::Fixed,
        });
        // AeroSpace's closet, off the built-in display's bottom-right corner.
        s.push(Screen {
            id: 82,
            rect: Rect::new(1728., 1117., 1728., 1117.),
            role: Role::Fixed,
        });
        s.push(ours(10, 1, 1280., 800.));
        assert_eq!(plan(&s, R), vec![(10, (4203., -1880.))]);
    }

    #[test]
    fn nothing_moves_without_a_user_display_to_arrange_around() {
        assert!(plan(&[ours(10, 1, 1280., 800.)], R).is_empty());
    }

    /// An Agent Display at a spot, already placed.
    fn ours_at(id: u32, order: u64, x: f64, y: f64, w: f64, h: f64) -> Screen {
        Screen {
            id,
            rect: Rect::new(x, y, w, h),
            role: Role::Ours { order },
        }
    }
    /// `screens` with every planned origin applied.
    fn applied(screens: &[Screen], side: Side) -> Vec<Screen> {
        with_origins(screens, &plan(screens, side))
    }
    /// The built-in display on this Mac, and the closet AeroSpace leaves in
    /// its place at 0,0 with the lid closed. Parking sees neither the
    /// closet, which `active_displays` leaves out, nor a user display
    /// (#363).
    const MAIN: (f64, f64) = (1728., 1117.);
    const CLOSET: Rect = Rect::new(0., 0., MAIN.0, MAIN.1);

    #[test]
    fn with_the_lid_closed_no_spot_verifies_without_a_stand_in() {
        // Where macOS put the new display in the log: beside the closet,
        // above or left of it. With the closet passed in too, as Fixed,
        // nothing changes.
        let closet = Screen {
            id: 1759,
            rect: CLOSET,
            role: Role::Fixed,
        };
        for (x, y) in [(1728., -800.), (-1280., 0.)] {
            let alone = [ours_at(19, 1, x, y, 1280., 800.)];
            let with_closet = [alone[0], closet];
            for s in [&alone[..], &with_closet[..]] {
                // No corner to grow from: no plan, and parked_safely
                // refuses every spot, so park_owned gives up.
                assert!(plan(s, R).is_empty() && plan(s, L).is_empty());
                assert!(!parked_safely(19, s, R) && !parked_safely(19, s, L));
            }
        }
    }

    #[test]
    fn with_the_lid_closed_a_display_parks_off_where_the_main_display_returns() {
        for side in Side::ALL {
            let s = with_stand_in(
                &[ours_at(19, 1, -1280., 0., 1280., 800.)],
                false,
                Some(CLOSET),
            );
            let parked = applied(&s, side);
            assert!(parked_safely(19, &parked, side), "{side:?}");
            let rect = parked.iter().find(|d| d.id == 19).unwrap().rect;
            let expected_x = if side == R { 1728. } else { -1280. };
            assert_eq!((rect.x, rect.y), (expected_x, -800.), "{side:?}");
            // Touching the closet, so WindowServer keeps it there.
            assert!(touches(&rect, &CLOSET), "{side:?}");
            // The lid opens: the built-in display comes back at 0,0. The
            // display is still parked safely, so the plan leaves it where
            // it is and its windows stay with it.
            let back = [user(1, 0., 0., MAIN.0, MAIN.1), parked[0]];
            assert!(parked_safely(19, &back, side), "{side:?}");
            assert_eq!(plan(&back, side), vec![(19, (rect.x, rect.y))]);
        }
    }

    #[test]
    fn with_the_lid_closed_more_displays_join_the_grid_and_parked_ones_stay() {
        // One parked earlier off the stand-in; a second just made.
        let s = with_stand_in(
            &[
                ours_at(19, 1, 1728., -800., 1280., 800.),
                ours_at(20, 2, -1280., 0., 1280., 800.),
            ],
            false,
            Some(CLOSET),
        );
        let parked = applied(&s, R);
        assert_eq!(plan(&s, R)[0], (19, (1728., -800.)));
        assert!(parked_safely(19, &parked, R) && parked_safely(20, &parked, R));
        assert!(connected(&parked));
    }

    #[test]
    fn the_stand_in_is_the_closet_and_no_larger() {
        // A wider main display seen before the lid closed (an external one
        // unplugged, a scaled mode) does not widen it: a spot past the
        // closet's edge would snap back to touch it and never verify.
        let s = with_stand_in(&[ours(19, 1, 1280., 800.)], false, Some(CLOSET));
        let stand_in = s.iter().find(|d| d.id == STAND_IN).unwrap();
        assert_eq!(stand_in.role, Role::User);
        assert_eq!(stand_in.rect, CLOSET);
        let parked = applied(&s, R);
        let rect = parked.iter().find(|d| d.id == 19).unwrap().rect;
        assert_eq!((rect.x, rect.y), (1728., -800.));
    }

    #[test]
    fn a_smaller_built_in_display_coming_back_pulls_a_parked_display_in() {
        // Parked off the closet; the built-in display returns at a smaller
        // scaled size. On the right the display no longer touches it: the
        // plan moves it to the new corner and it parks safely there. On the
        // left the corner at 0,0 is unchanged and nothing moves.
        let small = user(1, 0., 0., 1512., 982.);
        let right = [small, ours_at(19, 1, 1728., -800., 1280., 800.)];
        assert_eq!(plan(&right, R), vec![(19, (1512., -800.))]);
        assert!(parked_safely(19, &applied(&right, R), R));
        let left = [small, ours_at(19, 1, -1280., -800., 1280., 800.)];
        assert!(parked_safely(19, &left, L));
        assert_eq!(plan(&left, L), vec![(19, (-1280., -800.))]);
    }

    #[test]
    fn an_external_screen_coming_back_over_the_parked_spot_moves_the_display() {
        // Parked right of the closet; an external screen returns where the
        // display sits, overlapping it, beside the built-in display.
        let screens = [
            user(1, 0., 0., MAIN.0, MAIN.1),
            user(2, 1728., -1080., 1920., 1080.),
            ours_at(19, 1, 1728., -800., 1280., 800.),
        ];
        assert!(!parked_safely(19, &screens, R));
        let parked = applied(&screens, R);
        assert!(parked_safely(19, &parked, R));
        let rect = parked.iter().find(|d| d.id == 19).unwrap().rect;
        assert!(screens[..2].iter().all(|u| !rect.intersects(&u.rect)));
        // A main external screen larger than the closet, the lid still
        // closed: the display leaves its spot for the new corner.
        let big = [
            user(3, 0., 0., 2560., 1440.),
            ours_at(19, 1, 1728., -800., 1280., 800.),
        ];
        assert!(!parked_safely(19, &big, R));
        assert_eq!(plan(&big, R), vec![(19, (2560., -800.))]);
    }

    #[test]
    fn no_stand_in_beside_a_user_display_asleep_or_without_a_closet() {
        let mut desk = desk();
        desk.push(ours(19, 1, 1280., 800.));
        assert_eq!(with_stand_in(&desk, false, Some(CLOSET)), desk);
        // The user's displays sleep: online, not active. No spot can be
        // verified out of their way (#286).
        let alone = [ours(19, 1, 1280., 800.)];
        assert_eq!(with_stand_in(&alone, true, Some(CLOSET)), alone);
        // No closet, or none read: macOS put the sole virtual display at
        // 0,0, and creation fails closed as before.
        assert_eq!(with_stand_in(&alone, false, None), alone);
        for bad in [
            Rect::new(0., 0., 0., 1117.),
            Rect::new(0., 0., 1728., 0.),
            Rect::new(0., 0., f64::NAN, 1117.),
            Rect::new(0., 0., f64::INFINITY, 1117.),
            Rect::new(f64::NAN, 0., 1728., 1117.),
        ] {
            assert_eq!(with_stand_in(&alone, false, Some(bad)), alone, "{bad:?}");
        }
    }

    /// A 0.1.51 VM log: main display 1280x720 at 0,0. The first Agent
    /// Display was made at 1512,-800, 232 pt clear of the main display's
    /// corner, and verified there. The second came at 1280,-1600, and macOS
    /// attached the first at the corner, 1280,-800. Putting it back at 1512
    /// would leave it floating, so parking never verified and every new
    /// display was released.
    #[test]
    fn a_display_floating_before_a_new_one_stays_where_macos_attached_it() {
        let main = user(1, 0., 0., 1280., 720.);
        let first = ours_at(144, 1, 1512., -800., 1280., 800.);
        // Out of the way, but attached to nothing: macOS moves it at the
        // next display change.
        assert!(parked_safely(144, &[main, first], R));
        assert!(!attached(144, &[main, first]));
        let before = [(1, (0., 0.)), (144, (1512., -800.))];
        let now = [
            main,
            ours_at(144, 1, 1280., -800., 1280., 800.),
            ours_at(145, 2, 1280., -1600., 1280., 800.),
        ];
        assert_eq!(put_back(&now, &before, 145), vec![]);
        // Nothing to move: both stay, out of the way and attached.
        assert_eq!(
            plan(&now, R),
            vec![(144, (1280., -800.)), (145, (1280., -1600.))]
        );
        for id in [144, 145] {
            assert!(parked_safely(id, &now, R) && attached(id, &now), "{id}");
        }
    }

    #[test]
    fn displays_macos_moved_for_a_new_one_go_back() {
        let main = user(1, 0., 0., 1728., 1117.);
        // The user's monitor and a parked display, both attached before.
        let before = [
            (1, (0., 0.)),
            (2, (1728., 0.)),
            (144, (4288., -800.)),
            (146, (4288., -1600.)),
        ];
        let now = [
            main,
            user(2, 3008., 0., 2560., 1440.),
            ours_at(144, 1, 5568., -800., 1280., 800.),
            ours_at(146, 3, 4288., -1600., 1280., 800.),
            ours_at(145, 2, 1728., 0., 1280., 800.),
        ];
        assert_eq!(
            put_back(&now, &before, 145),
            vec![(2, (1728., 0.)), (144, (4288., -800.))]
        );
    }

    #[test]
    fn parking_requires_the_target_and_user_to_be_enumerated() {
        assert!(!parked_safely(10, &desk(), R));
        assert!(!parked_safely(10, &[ours(10, 1, 1280., 800.)], R));
        assert!(!parked_safely(1, &desk(), R));
    }

    fn at(id: u32, x: f64, y: f64, w: f64, h: f64) -> Screen {
        Screen {
            id,
            rect: Rect::new(x, y, w, h),
            role: Role::Ours {
                order: u64::from(id),
            },
        }
    }
    /// Issue #155: a built-in display right of the main one, 190 lower.
    fn unaligned() -> Vec<Screen> {
        vec![
            user(1, 0., 0., 2560., 1440.),
            user(2, 2560., 190., 1728., 1117.),
        ]
    }
    /// On both sides, every planned display is safe, connected to a user
    /// display, overlaps none of the others, and leaves the opposite outer
    /// edge to the user's displays. `Left`'s plan for the mirrored screens
    /// is the mirror image of `Right`'s.
    fn assert_plan_safe(s: &[Screen]) {
        for side in Side::ALL {
            assert_side_safe(s, side);
            assert_side_safe(&mirrored(s), side);
        }
        assert_mirrors(s);
    }
    fn assert_side_safe(s: &[Screen], side: Side) {
        let planned = plan(s, side);
        let placed = rects(s, &planned);
        assert!(!placed.is_empty());
        let after = with_origins(s, &planned);
        assert!(
            connected(&after),
            "disconnected {side:?} plan {planned:?} for {s:?}"
        );
        assert!(
            outer_edge_is_users(&after, side),
            "{side:?} plan {planned:?} takes the user's outer edge in {s:?}"
        );
        for (i, r) in placed.iter().enumerate() {
            assert!(
                out_of_the_way(r, s, side),
                "{side:?}: {r:?} is in the way of {s:?}"
            );
            assert!(placed[i + 1..].iter().all(|o| !r.intersects(o)));
        }
    }
    /// `s` mirrored around x = 0.
    fn mirrored(s: &[Screen]) -> Vec<Screen> {
        facing(s, L)
    }
    /// `Left` on the mirrored screens is `Right` mirrored, display by display.
    fn assert_mirrors(s: &[Screen]) {
        let width = |id: u32| s.iter().find(|d| d.id == id).unwrap().rect.width;
        let expected: Vec<(u32, (f64, f64))> = plan(s, R)
            .into_iter()
            .map(|(id, (x, y))| (id, (flip(x, width(id)), y)))
            .collect();
        assert_eq!(plan(&mirrored(s), L), expected, "mirror of {s:?}");
    }

    #[test]
    fn where_macos_puts_a_display_on_unaligned_screens_is_parked_and_planned() {
        // macOS attaches the display to the built-in's top-right corner, 190
        // below the union's: displays.log in #155 had it at 4288,-610 for
        // 1280x800 and 4288,-530 for 1280x720, and both were released.
        for (h, y) in [(800., -610.), (720., -530.)] {
            let mut s = unaligned();
            s.push(at(10, 4288., y, 1280., h));
            assert!(parked_safely(10, &s, R), "{h} tall at 4288,{y}");
            assert_eq!(plan(&s, R), vec![(10, (4288., y))]);
        }
    }

    #[test]
    fn displays_on_unaligned_screens_stack_up_from_the_rightmost_corner() {
        let mut s = unaligned();
        for i in 0..5 {
            s.push(ours(10 + i, i as u64, 1280., 800.));
        }
        assert_eq!(
            plan(&s, R).iter().map(|p| p.1).collect::<Vec<_>>(),
            vec![
                (4288., -610.),
                (5568., -610.),
                (6848., -610.),
                (4288., -1410.),
                (5568., -1410.),
            ]
        );
        assert_plan_safe(&s);
    }

    #[test]
    fn aligned_tops_keep_the_union_corner() {
        let mut s = vec![
            user(1, 0., 0., 2560., 1440.),
            user(2, 2560., 0., 1728., 1117.),
        ];
        s.push(ours(10, 1, 1280., 800.));
        assert_eq!(plan(&s, R), vec![(10, (4288., -800.))]);
        assert_plan_safe(&s);
    }

    #[test]
    fn the_corner_follows_the_rightmost_screen_taller_shorter_or_lower() {
        // Taller, reaching above the main display: the union's corner.
        let mut s = vec![
            user(1, 0., 0., 2560., 1440.),
            user(2, 2560., -300., 1080., 1920.),
        ];
        s.push(ours(10, 1, 1280., 800.));
        assert_eq!(plan(&s, R), vec![(10, (3640., -1100.))]);
        assert_plan_safe(&s);
        // Shorter and lower than the main display's bottom.
        let mut s = vec![
            user(1, 0., 0., 2560., 1440.),
            user(2, 2560., 1000., 1728., 1117.),
        ];
        s.push(ours(10, 1, 1280., 800.));
        assert_eq!(plan(&s, R), vec![(10, (4288., 200.))]);
        assert_plan_safe(&s);
    }

    #[test]
    fn screens_left_of_main_and_vertical_stacks_use_the_rightmost_top_corner() {
        // A screen left of the main one, lower: the main one is rightmost.
        let mut s = vec![
            user(1, -1920., 300., 1920., 1080.),
            user(2, 0., 0., 2560., 1440.),
        ];
        s.push(ours(10, 1, 1280., 800.));
        assert_eq!(plan(&s, R), vec![(10, (2560., -800.))]);
        assert_plan_safe(&s);
        // A narrower screen above: the one below is rightmost.
        let mut s = vec![
            user(1, 0., 0., 2560., 1440.),
            user(2, 320., -1080., 1920., 1080.),
        ];
        s.push(ours(10, 1, 1280., 800.));
        assert_eq!(plan(&s, R), vec![(10, (2560., -800.))]);
        assert_plan_safe(&s);
        // Two of the same width, flush right: the top one's corner.
        let mut s = vec![
            user(1, 0., 0., 1728., 1117.),
            user(2, 0., -1080., 1728., 1080.),
        ];
        s.push(ours(10, 1, 1280., 800.));
        assert_eq!(plan(&s, R), vec![(10, (1728., -1880.))]);
        assert_plan_safe(&s);
    }

    #[test]
    fn three_screens_use_the_rightmost_ones_corner() {
        let mut s = vec![
            user(1, 0., 0., 2560., 1440.),
            user(2, 2560., -200., 1920., 1080.),
            user(3, 4480., 300., 1728., 1117.),
        ];
        for i in 0..4 {
            s.push(ours(10 + i, i as u64, 1280., 800.));
        }
        assert_eq!(plan(&s, R)[0], (10, (6208., -500.)));
        assert_plan_safe(&s);
    }

    #[test]
    fn a_display_sharing_an_edge_overlapping_or_between_screens_is_refused() {
        let s = unaligned();
        for (x, y) in [
            // Beside the main display's left edge, where #132's display stayed.
            (-1280., 0.),
            // Down the built-in's right edge, 210 of it shared.
            (4288., -400.),
            // On the built-in's top edge, between it and the main display.
            (2560., -610.),
            // Over the built-in.
            (4000., -500.),
            // Between the screens, meeting the main display at a corner only.
            (2560., -800.),
            // The built-in's bottom-right corner.
            (4288., 1307.),
        ] {
            let r = Rect::new(x, y, 1280., 800.);
            assert!(!out_of_the_way(&r, &s, R), "{r:?}");
            let mut placed = s.clone();
            placed.push(at(10, x, y, 1280., 800.));
            assert!(!parked_safely(10, &placed, R), "{r:?}");
        }
        // One pixel more and it shares no edge: macOS's corner placement.
        assert!(out_of_the_way(&Rect::new(4288., -610., 1280., 800.), &s, R));
        assert!(!out_of_the_way(
            &Rect::new(4288., -609., 1280., 800.),
            &s,
            R
        ));
    }

    #[test]
    fn a_display_dragged_next_to_the_users_is_in_the_way() {
        let s = desk();
        assert!(out_of_the_way(
            &Rect::new(2923., -1880., 1280., 800.),
            &s,
            R
        ));
        assert!(!out_of_the_way(&Rect::new(1728., 0., 1280., 800.), &s, R));
        assert!(!out_of_the_way(
            &Rect::new(-1280., -800., 1280., 800.),
            &s,
            R
        ));
    }

    #[test]
    fn a_new_display_with_a_lower_serial_leaves_parked_displays_where_they_are() {
        // Issue #204: displays 379 (serial 5) and 381 (serial 6) are already
        // parked with windows on them; new display 638 leases freed serial 1.
        let mut s = vec![
            user(1, 0., 0., 2560., 1440.),
            user(2, 2560., 0., 1728., 1117.),
            Screen {
                id: 379,
                rect: Rect::new(4288., -800., 1280., 800.),
                role: Role::Ours { order: 5 },
            },
            Screen {
                id: 381,
                rect: Rect::new(5568., -800., 1280., 800.),
                role: Role::Ours { order: 6 },
            },
            Screen {
                id: 638,
                rect: Rect::new(-1280., 0., 1280., 800.),
                role: Role::Ours { order: 1 },
            },
        ];
        let planned = plan(&s, R);
        assert!(planned.contains(&(379, (4288., -800.))), "{planned:?}");
        assert!(planned.contains(&(381, (5568., -800.))), "{planned:?}");
        assert!(planned.contains(&(638, (6848., -800.))), "{planned:?}");
        assert_plan_safe(&s);

        // When a new display arrives right as the corner slot was vacated, the
        // new display fills 4288,-800 so all three end up connected without
        // moving 379 or 381.
        s[2].rect = Rect::new(5568., -800., 1280., 800.);
        s[3].rect = Rect::new(6848., -800., 1280., 800.);
        let planned = plan(&s, R);
        assert!(planned.contains(&(638, (4288., -800.))), "{planned:?}");
        assert!(planned.contains(&(379, (5568., -800.))), "{planned:?}");
        assert!(planned.contains(&(381, (6848., -800.))), "{planned:?}");
        assert_plan_safe(&s);
    }

    #[test]
    fn vacating_the_corner_with_no_new_display_reconnects_floating_displays() {
        let s = vec![
            user(1, 0., 0., 2560., 1440.),
            user(2, 2560., 0., 1728., 1117.),
            Screen {
                id: 379,
                rect: Rect::new(5568., -800., 1280., 800.),
                role: Role::Ours { order: 5 },
            },
            Screen {
                id: 381,
                rect: Rect::new(6848., -800., 1280., 800.),
                role: Role::Ours { order: 6 },
            },
        ];
        assert!(!connected(&s));
        let planned = plan(&s, R);
        assert!(planned.contains(&(381, (4288., -800.))), "{planned:?}");
        assert!(planned.contains(&(379, (5568., -800.))), "{planned:?}");
        assert_plan_safe(&s);

        let single = vec![
            user(1, 0., 0., 2560., 1440.),
            Screen {
                id: 379,
                rect: Rect::new(3840., -800., 1280., 800.),
                role: Role::Ours { order: 5 },
            },
        ];
        assert!(!connected(&single));
        assert_eq!(plan(&single, R), vec![(379, (2560., -800.))]);
        assert_plan_safe(&single);
    }

    #[test]
    fn sequential_creates_and_ends_stay_connected_and_preserve_live_origins() {
        let mut s = vec![user(1, 0., 0., 2560., 1440.)];
        // Create four displays in a row with serials 1..=4.
        for (id, serial) in [(10, 1), (11, 2), (12, 3), (13, 4)] {
            s.push(ours(id, serial, 1280., 800.));
            let planned = plan(&s, R);
            s = with_origins(&s, &planned);
            assert_plan_safe(&s);
        }
        let d11_before = s.iter().find(|d| d.id == 11).unwrap().rect;
        let d12_before = s.iter().find(|d| d.id == 12).unwrap().rect;

        // End the two middle/far displays (13, then 10 at the corner), then
        // create 14 with recycled serial 1.
        s.retain(|d| d.id != 13);
        let planned = plan(&s, R);
        s = with_origins(&s, &planned);
        assert_plan_safe(&s);
        assert_eq!(s.iter().find(|d| d.id == 11).unwrap().rect, d11_before);
        assert_eq!(s.iter().find(|d| d.id == 12).unwrap().rect, d12_before);

        // Ending corner display 10 moves only the furthest display (12) into
        // the corner bridge so 11 never moves.
        s.retain(|d| d.id != 10);
        let planned = plan(&s, R);
        s = with_origins(&s, &planned);
        assert_plan_safe(&s);
        assert_eq!(s.iter().find(|d| d.id == 11).unwrap().rect, d11_before);

        // Creating 14 and 15 with lower serials parks into free slots without
        // disturbing 11 or 12.
        let d12_bridged = s.iter().find(|d| d.id == 12).unwrap().rect;
        for (id, serial) in [(14, 1), (15, 3)] {
            s.push(ours(id, serial, 1280., 800.));
            let planned = plan(&s, R);
            s = with_origins(&s, &planned);
            assert_plan_safe(&s);
        }
        assert_eq!(s.iter().find(|d| d.id == 11).unwrap().rect, d11_before);
        assert_eq!(s.iter().find(|d| d.id == 12).unwrap().rect, d12_bridged);
    }

    #[test]
    fn physical_display_layout_change_reanchors_displays_and_shifts_all_windows() {
        // User opens MacBook lid (1728x1117 at 0,0) beside 2560x1440 monitor,
        // shifting the rightmost user edge by +1728 pt (2560 -> 4288).
        let old_d1 = Rect::new(2560., -800., 1280., 800.);
        let old_d2 = Rect::new(3840., -800., 1280., 800.);
        let after_hotplug = vec![
            user(1, 0., 0., 1728., 1117.),
            user(2, 1728., 0., 2560., 1440.),
            Screen {
                id: 379,
                rect: old_d1,
                role: Role::Ours { order: 5 },
            },
            Screen {
                id: 381,
                rect: old_d2,
                role: Role::Ours { order: 6 },
            },
        ];
        // Old origins now overlap/lie left of the new rightmost user edge 4288,
        // so `plan` moves both into safe connected slots starting at 4288,-800.
        let planned = plan(&after_hotplug, R);
        assert_plan_safe(&after_hotplug);
        let settled = with_origins(&after_hotplug, &planned);
        let new_d1 = settled.iter().find(|s| s.id == 379).unwrap().rect;
        let new_d2 = settled.iter().find(|s| s.id == 381).unwrap().rect;
        assert_eq!(new_d1, Rect::new(4288., -800., 1280., 800.));
        assert_eq!(new_d2, Rect::new(5568., -800., 1280., 800.));

        let w1 = (
            WindowTarget {
                pid: 20,
                window_id: 101,
            },
            Rect::new(2660., -700., 800., 600.),
            Some(379),
        );
        let w2 = (
            WindowTarget {
                pid: 30,
                window_id: 102,
            },
            Rect::new(3940., -650., 700., 950.),
            None,
        );
        let user_win = (
            WindowTarget {
                pid: 40,
                window_id: 103,
            },
            Rect::new(1900., 100., 900., 700.),
            None,
        );
        let shifts: Vec<_> = window_shifts_with_owner(
            &[(379, old_d1, new_d1), (381, old_d2, new_d2)],
            &[
                Rect::new(0., 0., 1728., 1117.),
                Rect::new(1728., 0., 2560., 1440.),
            ],
            &[user_win, w1, w2],
        )
        .into_iter()
        .map(|(target, _, next)| (target, next))
        .collect();
        assert_eq!(
            shifts,
            vec![
                (w1.0, Rect::new(4388., -700., 800., 600.)),
                (w2.0, Rect::new(5668., -650., 700., 950.)),
            ]
        );
    }

    #[test]
    fn record_backed_ownership_wins_over_transient_viewport_overlap() {
        // While on a virtual display, an active placement/handover record on
        // 379 keeps ownership with 379 even if 638 transiently occupies the
        // window's coordinates.
        assert_eq!(resolve_display_owner(Some(638), true, Some(379)), Some(379));
        // Unrecorded dialogs fall back to geometric display.
        assert_eq!(resolve_display_owner(Some(638), true, None), Some(638));
        // Once returned to the user's physical screen, virtual ownership is None.
        assert_eq!(resolve_display_owner(None, false, Some(379)), None);
    }

    #[test]
    fn a_fixed_display_to_the_right_does_not_shove_parked_displays_past_it() {
        let s = vec![
            user(1, 0., 0., 2560., 1440.),
            user(2, 2560., 0., 1728., 1117.),
            Screen {
                id: 379,
                rect: Rect::new(4288., -800., 1280., 800.),
                role: Role::Ours { order: 5 },
            },
            Screen {
                id: 381,
                rect: Rect::new(5568., -800., 1280., 800.),
                role: Role::Ours { order: 6 },
            },
            Screen {
                id: 900,
                rect: Rect::new(6848., -800., 1280., 800.),
                role: Role::Fixed,
            },
            ours(638, 1, 1280., 800.),
        ];
        let planned = plan(&s, R);
        assert!(planned.contains(&(379, (4288., -800.))), "{planned:?}");
        assert!(planned.contains(&(381, (5568., -800.))), "{planned:?}");
        // 6848 is taken by Fixed 900, and 8128 + 1280 > 4288 + 4288, so 638
        // stacks onto the second row at 4288,-1600.
        assert!(planned.contains(&(638, (4288., -1600.))), "{planned:?}");
        assert_plan_safe(&s);
    }

    #[test]
    fn another_instances_corner_display_bridges_our_displays_without_moving_them() {
        // Another Agent Screen instance holds the corner slot (Role::Fixed at
        // 2560,-800); our display 379 sits to its right at 3840,-800 and stays
        // connected through the Fixed bridge when 380 is created at 5120,-800.
        let s = vec![
            user(1, 0., 0., 2560., 1440.),
            Screen {
                id: 900,
                rect: Rect::new(2560., -800., 1280., 800.),
                role: Role::Fixed,
            },
            Screen {
                id: 379,
                rect: Rect::new(3840., -800., 1280., 800.),
                role: Role::Ours { order: 2 },
            },
            ours(380, 1, 1280., 800.),
        ];
        let planned = plan(&s, R);
        assert!(planned.contains(&(379, (3840., -800.))), "{planned:?}");
        assert_plan_safe(&s);
    }

    #[test]
    fn overlapping_reparks_serialize_and_never_shift_unrecorded_windows_twice() {
        let user_rect = Rect::new(0., 0., 4288., 1440.);
        let r1 = Rect::new(4288., -800., 1280., 800.);
        let r2 = Rect::new(5568., -800., 1280., 800.);
        let r3 = Rect::new(6848., -800., 1280., 800.);

        let mut repark = ReparkState::default();
        repark.note_adopted(10, r1);
        repark.note_adopted(20, r2);

        let unrecorded_a = WindowTarget {
            pid: 1,
            window_id: 101,
        };
        let recorded_a = WindowTarget {
            pid: 1,
            window_id: 102,
        };
        let mut frame_unrec = Rect::new(4388., -700., 500., 400.);
        let mut frame_rec = Rect::new(4450., -650., 500., 400.);

        let (gen1, _) = repark.begin(&[10, 20]).expect("first repark starts");
        // Second ScreensChanged arrives while first is in flight: coalesces into rerun.
        assert_eq!(repark.begin(&[10, 20]), None);

        // Chain move: display 10 moves r1 -> r2, display 20 moves r2 -> r3.
        let settled = [(10, r2), (20, r3)];
        let windows1 = [
            (unrecorded_a, frame_unrec, None),
            (recorded_a, frame_rec, Some(10)),
        ];
        let (shifts1, moved1) =
            repark.plan_shifts(gen1, &[10, 20], &settled, &[user_rect], &windows1);
        assert_eq!(moved1.len(), 2);
        for (target, next) in shifts1 {
            if target == unrecorded_a {
                frame_unrec = next;
            } else if target == recorded_a {
                frame_rec = next;
            }
        }
        assert_eq!(frame_unrec.x, 5668.0);
        assert_eq!(frame_rec.x, 5730.0);

        // Stale generation cannot shift windows or overwrite parked_rects.
        let (stale_shifts, _) = repark.plan_shifts(
            gen1.wrapping_sub(1),
            &[10, 20],
            &[(10, r1), (20, r2)],
            &[user_rect],
            &windows1,
        );
        assert!(stale_shifts.is_empty());
        assert_eq!(repark.parked_rect(10), Some(r2));

        // Finish first pass: rerun was requested, so a second pass runs against
        // the updated baseline and shifts unrecorded_a zero times (stays at 5668,
        // never carried onto display 20 at 6948).
        assert!(repark.finish(gen1));
        let (gen2, _) = repark.begin(&[10, 20]).expect("coalesced rerun starts");
        let windows2 = [
            (unrecorded_a, frame_unrec, None),
            (recorded_a, frame_rec, Some(10)),
        ];
        let (shifts2, moved2) =
            repark.plan_shifts(gen2, &[10, 20], &settled, &[user_rect], &windows2);
        assert!(moved2.is_empty());
        assert!(shifts2.is_empty());
        assert_eq!(frame_unrec.x, 5668.0);
        assert!(!repark.finish(gen2));
    }

    /// A display that goes leaves no baseline and no failed shift behind,
    /// so its id, reused by a later display, never shifts that one's
    /// windows (#289).
    #[test]
    fn a_removed_display_leaves_no_pending_shift_or_baseline() {
        let user_rect = Rect::new(0., 0., 4288., 1440.);
        let old = Rect::new(4288., -800., 1280., 800.);
        let new = Rect::new(5568., -800., 1280., 800.);
        let window = WindowTarget {
            pid: 1,
            window_id: 101,
        };
        let frame = Rect::new(4388., -700., 500., 400.);
        let mut repark = ReparkState::default();
        repark.note_adopted(10, old);
        let (generation, _) = repark.begin(&[10]).unwrap();
        let (shifts, _) = repark.plan_shifts(
            generation,
            &[10],
            &[(10, new)],
            &[user_rect],
            &[(window, frame, None)],
        );
        assert_eq!(shifts.len(), 1);
        // The move failed: it waits to be tried again.
        repark.finish_with_failures(generation, &[window]);
        assert!(repark.has_pending_retries(&[10]));

        repark.remove_display(10);
        assert!(!repark.has_pending_retries(&[10]));
        assert_eq!(repark.parked_rect(10), None);
        let (_, snapshot) = repark.begin(&[10]).unwrap();
        assert!(snapshot.is_empty());
    }

    #[test]
    fn window_shifts_honors_recorded_owner_when_center_straddles_neighbor() {
        // M7 revert-4 guard: window 501 is recorded on display 379 (4288..5568)
        // while overhanging into neighbor 381 (5568..6848) so its center
        // (5250 + 400 = 5650) lies inside 381's old rect. Display 379 moves by
        // +400 in x; display 381 moves by +1280 in x. Without the `recorded_owner`
        // branch, geometry attributes 501 to 381 (+1280) instead of 379 (+400).
        let user_rect = Rect::new(0., 0., 4288., 1440.);
        let old_a = Rect::new(4288., -800., 1280., 800.);
        let new_a = Rect::new(4688., -800., 1280., 800.);
        let old_b = Rect::new(5568., -800., 1280., 800.);
        let new_b = Rect::new(6848., -800., 1280., 800.);
        let w = WindowTarget {
            pid: 9,
            window_id: 501,
        };
        let bounds = Rect::new(5250., -700., 800., 500.);
        assert!(old_b.contains(bounds.mid()));
        let shifts: Vec<_> = window_shifts_with_owner(
            &[(379, old_a, new_a), (381, old_b, new_b)],
            &[user_rect],
            &[(w, bounds, Some(379))],
        )
        .into_iter()
        .map(|(target, _, next)| (target, next))
        .collect();
        assert_eq!(shifts, vec![(w, Rect::new(5650., -700., 800., 500.))]);
    }

    #[test]
    fn effective_agent_display_centralizes_recorded_and_geometric_ownership() {
        let displays = [
            (1, Rect::new(0., 0., 2560., 1440.), false),
            (7, Rect::new(2560., -800., 1280., 800.), true),
            (8, Rect::new(3840., -800., 1280., 800.), true),
        ];
        // Window recorded on 7, transiently sitting on virtual display 8 -> owned by 7,
        // with owner 7's own base rect so display 8's origin never leaks into 7's coordinates (M2).
        let on_8 = Rect::new(3940., -700., 500., 400.);
        assert_eq!(
            effective_agent_display(&on_8, &displays, Some(7)),
            Some((7, Rect::new(2560., -800., 1280., 800.)))
        );
        // Unrecorded window on virtual display 8 -> owned by 8.
        assert_eq!(
            effective_agent_display(&on_8, &displays, None),
            Some((8, Rect::new(3840., -800., 1280., 800.)))
        );
        // Window back on user display 1 -> owned by no Agent Display even with record.
        let on_user = Rect::new(200., 200., 500., 400.);
        assert_eq!(effective_agent_display(&on_user, &displays, Some(7)), None);
    }

    // Side: Left mirrors Right.

    fn fixed(id: u32, x: f64, y: f64, w: f64, h: f64) -> Screen {
        Screen {
            id,
            rect: Rect::new(x, y, w, h),
            role: Role::Fixed,
        }
    }

    #[test]
    fn one_display_touches_the_users_only_at_the_top_left_corner() {
        let mut s = desk();
        s.push(ours(10, 1, 1280., 800.));
        // The built-in display is leftmost; its top-left corner is 0,0.
        assert_eq!(corner(&s, L), Some((0., 0.)));
        assert_eq!(plan(&s, L), vec![(10, (-1280., -800.))]);
        let r = Rect::new(-1280., -800., 1280., 800.);
        assert!(out_of_the_way(&r, &s, L));
        assert!(!out_of_the_way(&r, &s, R));
        assert!(desk().iter().all(|u| !shares_edge(&r, &u.rect)));
        assert_plan_safe(&s);
    }

    /// The placement tests above that pin coordinates, run mirrored.
    #[test]
    fn every_placement_test_holds_mirrored_on_the_left() {
        let mut scenarios: Vec<Vec<Screen>> = Vec::new();
        for n in [1, 5] {
            let mut s = desk();
            for i in 0..n {
                s.push(ours(10 + i, u64::from(i), 1280., 800.));
            }
            scenarios.push(s);
        }
        let mut s = desk();
        s.extend([
            ours(10, 3, 1280., 800.),
            ours(11, 1, 1728., 1117.),
            ours(12, 2, 1280., 800.),
        ]);
        scenarios.push(s);
        let mut s = vec![user(1, 0., 0., 1000., 800.)];
        s.extend([ours(10, 1, 1728., 1117.), ours(11, 2, 1728., 1117.)]);
        scenarios.push(s);
        let mut s = desk();
        s.push(fixed(50, 2923., -1880., 1280., 800.));
        s.push(fixed(82, 1728., 1117., 1728., 1117.));
        s.push(ours(10, 1, 1280., 800.));
        scenarios.push(s);
        for (h, y) in [(800., -610.), (720., -530.)] {
            let mut s = unaligned();
            s.push(at(10, 4288., y, 1280., h));
            assert!(parked_safely(10, &mirrored(&s), L), "{h} tall");
            scenarios.push(s);
        }
        for s in &scenarios {
            assert_plan_safe(s);
        }
        // Mirrored, another instance's display at the corner is kept clear
        // of, and the closet below is not in the way.
        let m = mirrored(&scenarios[4]);
        assert_eq!(plan(&m, L), vec![(10, (-5483., -1880.))]);
        // The same set lands in the same places whatever the order listed.
        let a = mirrored(&scenarios[2]);
        let mut b = a.clone();
        b.reverse();
        let (mut pa, mut pb) = (plan(&a, L), plan(&b, L));
        pa.sort_by_key(|p| p.0);
        pb.sort_by_key(|p| p.0);
        assert_eq!(pa, pb);
        assert!(plan(&[ours(10, 1, 1280., 800.)], L).is_empty());
    }

    #[test]
    fn on_the_left_a_display_sharing_an_edge_overlapping_or_between_screens_is_refused() {
        let s = mirrored(&unaligned());
        for (x, y) in [
            (-1280., 0.),
            (4288., -400.),
            (2560., -610.),
            (4000., -500.),
            (2560., -800.),
            (4288., 1307.),
        ] {
            let r = mirror(&Rect::new(x, y, 1280., 800.));
            assert!(!out_of_the_way(&r, &s, L), "{r:?}");
            let mut placed = s.clone();
            placed.push(at(10, r.x, r.y, 1280., 800.));
            assert!(!parked_safely(10, &placed, L), "{r:?}");
        }
        assert!(out_of_the_way(
            &mirror(&Rect::new(4288., -610., 1280., 800.)),
            &s,
            L
        ));
        assert!(!out_of_the_way(
            &mirror(&Rect::new(4288., -609., 1280., 800.)),
            &s,
            L
        ));
        // Dragged next to the user's displays, or parked on the right.
        let d = desk();
        assert!(!out_of_the_way(&Rect::new(-1280., 0., 1280., 800.), &d, L));
        assert!(!out_of_the_way(
            &Rect::new(2923., -1880., 1280., 800.),
            &d,
            L
        ));
        assert!(!parked_safely(10, &d, L));
        assert!(!parked_safely(1, &d, L));
    }

    #[test]
    fn the_left_corner_follows_the_leftmost_screen() {
        // A screen left of the main one, lower: its own top-left corner.
        let mut s = vec![
            user(1, -1920., 300., 1920., 1080.),
            user(2, 0., 0., 2560., 1440.),
        ];
        s.push(ours(10, 1, 1280., 800.));
        assert_eq!(plan(&s, L), vec![(10, (-3200., -500.))]);
        assert_plan_safe(&s);
        // Two flush left: the top one's corner.
        let mut s = vec![
            user(1, 0., 0., 1728., 1117.),
            user(2, 0., -1080., 1920., 1080.),
        ];
        s.push(ours(10, 1, 1280., 800.));
        assert_eq!(plan(&s, L), vec![(10, (-1280., -1880.))]);
        assert_plan_safe(&s);
    }

    #[test]
    fn the_outer_edge_belongs_to_the_user_only_on_the_side_away_from_ours() {
        let mut s = desk();
        s.push(ours(10, 1, 1280., 800.));
        let right = with_origins(&s, &plan(&s, R));
        assert!(outer_edge_is_users(&right, R));
        assert!(!outer_edge_is_users(&right, L));
        let left = with_origins(&s, &plan(&s, L));
        assert!(outer_edge_is_users(&left, L));
        assert!(!outer_edge_is_users(&left, R));
        // Another instance's grid and the closet on the right follow their
        // own rules; ours on the left still leave the edge to the user.
        let mut s = desk();
        s.push(fixed(50, 2923., -1880., 1280., 800.));
        s.push(fixed(82, 1728., 1117., 1728., 1117.));
        s.push(ours(10, 1, 1280., 800.));
        assert!(outer_edge_is_users(&with_origins(&s, &plan(&s, L)), L));
        assert!(!outer_edge_is_users(&[ours(10, 1, 1280., 800.)], L));
    }

    #[test]
    fn the_side_reads_and_writes_its_names() {
        for side in Side::ALL {
            assert_eq!(Side::parse(side.as_str()), Some(side));
            assert_eq!(side.other().other(), side);
        }
        assert_eq!(Side::default(), R);
        assert_eq!(Side::parse("auto"), None);
        assert_eq!(Side::parse(""), None);
    }

    /// The user's screen with three displays of ours parked on the right:
    /// 20 at the corner, 21 beside it, 22 above 20.
    fn parked_right() -> Vec<Screen> {
        vec![
            user(1, 0., 0., 2560., 1440.),
            at(20, 2560., -800., 1280., 800.),
            at(21, 3840., -800., 1280., 800.),
            at(22, 2560., -1600., 1280., 800.),
        ]
    }

    #[test]
    fn switching_sides_moves_every_display_when_none_is_busy() {
        let s = parked_right();
        let old = OldSide::new(&s, L, &[], &[]);
        assert!(old.frozen_ids().is_empty());
        assert!(old.thawed());
        assert!(!old.releases(20));
        let planned = plan(&as_fixed(&s, &old.frozen_ids()), L);
        let after = with_origins(&s, &planned);
        assert_eq!(planned.len(), 3);
        assert!(planned.iter().all(|&(_, (x, _))| x < 0.), "{planned:?}");
        assert!(outer_edge_is_users(&after, L));
        assert_plan_safe(&s);
    }

    #[test]
    fn a_busy_display_freezes_the_whole_old_side() {
        // 21 holds a session. 20 attaches it to the user's screen; 22
        // attaches nothing. All three stay, and only a new display moves.
        let s = parked_right();
        let old = OldSide::new(&s, L, &[21], &[]);
        assert_eq!(old.frozen_ids(), vec![20, 21, 22]);
        assert!(!old.thawed() && !old.releases(20));
        assert!(plan(&as_fixed(&s, &old.frozen_ids()), L).is_empty());
        let mut s2 = s.clone();
        s2.push(ours(30, 1, 1280., 800.));
        let planned = plan(&as_fixed(&s2, &old.frozen_ids()), L);
        assert_eq!(planned, vec![(30, (-1280., -800.))]);
        let after = with_origins(&s2, &planned);
        assert!(connected(&after));
        for d in &s {
            assert_eq!(after.iter().find(|a| a.id == d.id).unwrap().rect, d.rect);
        }
        // A busy display at the corner freezes the spares beside it too.
        let old = OldSide::new(&s, L, &[20], &[]);
        assert!([20, 21, 22].iter().all(|&id| old.frozen(id)));
        // A display of ours not parked there is never frozen.
        assert!(!old.frozen(30));
    }

    #[test]
    fn a_spare_with_a_stray_window_is_frozen_with_the_rest() {
        // 20 holds a stray window and attaches 21, which holds a session.
        // Tidy may not release 20 when it can't move the window back.
        let s = parked_right();
        let old = OldSide::new(&s, L, &[21], &[20]);
        assert!(old.frozen(20) && old.frozen(21) && old.frozen(22));
        assert!(!old.releases(20));
        // Only stray windows keep the old side: it goes all at once, by
        // release, so they come to the user's screen.
        let old = OldSide::new(&s, L, &[], &[21]);
        assert_eq!(old.frozen_ids(), vec![20, 21, 22]);
        assert!([20, 21, 22].iter().all(|&id| old.releases(id)));
        assert!(!old.releases(30) && !old.thawed());
    }

    #[test]
    fn the_last_busy_display_ending_thaws_the_old_side() {
        let s = parked_right();
        let old = OldSide::new(&s, L, &[20, 21], &[]);
        // 21 ends while 20 still has a session: 21 stays, frozen.
        assert!(old.ending(21, false).frozen(21));
        // Both end: nothing busy is left, and everything crosses.
        let after = old.ending(21, false).ending(20, false);
        assert!(!after.frozen(21) && after.thawed());
        // 21 ends with a window left on it: frozen, then released with the
        // rest once no session is left.
        let windowed = OldSide::new(&s, L, &[21], &[]).ending(21, true);
        assert!(windowed.frozen(21) && windowed.releases(22));
        // A display on the new side ending changes nothing there.
        assert!(old.ending(30, true).frozen(20));
        assert!(!old.ending(30, true).releases(20));
    }

    #[test]
    fn a_busy_display_in_the_users_way_is_not_on_the_old_side() {
        // Dragged against the user's right edge: unsafe on either side, so
        // the plan parks it as before.
        let s = vec![
            user(1, 0., 0., 2560., 1440.),
            at(20, 2560., 0., 1280., 800.),
        ];
        let old = OldSide::new(&s, L, &[20], &[]);
        assert!(old.frozen_ids().is_empty() && !old.thawed());
        assert_eq!(plan(&s, L), vec![(20, (-1280., -800.))]);
        // Already on the new side, busy or not: nothing is frozen.
        let s = vec![
            user(1, 0., 0., 2560., 1440.),
            at(20, -1280., -800., 1280., 800.),
        ];
        assert!(OldSide::new(&s, L, &[20], &[]).frozen_ids().is_empty());
        assert_eq!(plan(&s, L), vec![(20, (-1280., -800.))]);
    }

    #[test]
    fn switching_back_mirrors_the_rule() {
        let mut s = mirrored(&parked_right());
        let old = OldSide::new(&s, R, &[21], &[]);
        assert_eq!(old.frozen_ids(), vec![20, 21, 22]);
        s.push(ours(30, 1, 1280., 800.));
        assert_eq!(
            plan(&as_fixed(&s, &old.frozen_ids()), R),
            vec![(30, (0., -800.))]
        );
        // On the side the user picked, nothing is ever frozen.
        let old = OldSide::new(&parked_right(), R, &[21], &[20]);
        assert!(old.frozen_ids().is_empty() && !old.thawed());
    }

    #[test]
    fn a_new_display_restored_to_the_frozen_side_parks_on_the_current_side() {
        // 21 holds a session on the right. macOS restores the new display
        // 30 to the spot above 21, parked safely as the old side goes.
        let mut s = parked_right();
        s.push(at(30, 3840., -1600., 1280., 800.));
        let old = OldSide::new(&s, L, &[21], &[]);
        // Left to itself the old side would keep it: handed to an agent
        // there, or a spare that counts toward no pool.
        assert!(old.frozen(30));
        let arriving = old.arriving(&[30]);
        assert!(!arriving.frozen(30));
        assert_eq!(arriving.frozen_ids(), vec![20, 21, 22]);
        // The plan moves it, and only it, to the left.
        let planned = plan(&as_fixed(&s, &arriving.frozen_ids()), L);
        assert_eq!(planned, vec![(30, (-1280., -800.))]);
        let after = with_origins(&s, &planned);
        assert!(parked_safely(
            30,
            &as_fixed(&after, &arriving.frozen_ids()),
            L
        ));
        // Where macOS put it, it is not parked: the caller tries again or
        // releases it as unparked.
        assert!(!parked_safely(30, &as_fixed(&s, &arriving.frozen_ids()), L));
        // A new display alone there with nothing busy is not on a frozen
        // side either way.
        let s = vec![
            user(1, 0., 0., 2560., 1440.),
            at(30, 2560., -800., 1280., 800.),
        ];
        let old = OldSide::new(&s, L, &[], &[]).arriving(&[30]);
        assert!(!old.frozen(30) && !old.thawed());
        // Arriving on a side whose only busy display it would be: nothing
        // else there is frozen for its sake.
        let old = OldSide::new(&parked_right(), L, &[21], &[]).arriving(&[21]);
        assert!(old.frozen_ids().is_empty() && old.thawed());
    }

    #[test]
    fn an_old_side_nobody_probed_since_the_change_stays_whole() {
        // The user changed the side while a probe was under way: its
        // window counts are from before, when nothing was on an old side.
        let s = parked_right();
        let old = OldSide::unprobed(&s, L, &[]);
        // A fresh probe might find a window on any of them: none is handed
        // out, released or moved, and the old side neither goes nor crosses.
        assert_eq!(old.frozen_ids(), vec![20, 21, 22]);
        assert!([20, 21, 22].iter().all(|&id| old.stays(id)));
        assert!(!old.releases(20) && !old.thawed());
        assert!(old.ending(21, false).frozen(21));
        assert!(old.busy_ids().is_empty());
        // The sessions it knows of are named all the same.
        assert_eq!(OldSide::unprobed(&s, L, &[21]).busy_ids(), vec![21]);
        // With nothing of ours on the old side there is nothing to keep.
        let s = vec![
            user(1, 0., 0., 2560., 1440.),
            at(20, -1280., -800., 1280., 800.),
        ];
        let old = OldSide::unprobed(&s, L, &[20]);
        assert!(old.frozen_ids().is_empty() && !old.stays(20) && !old.thawed());
    }

    #[test]
    fn tidy_leaves_a_frozen_display_and_lets_the_whole_old_side_go() {
        let s = parked_right();
        // A session on 21: the spare 20, the ended 22 and a filler beside
        // them all stay.
        let old = OldSide::new(&s, L, &[21], &[]);
        assert!([20, 21, 22].iter().all(|&id| old.stays(id)));
        assert!(!old.stays(30));
        assert_eq!(old.busy_ids(), vec![21]);
        // Only a stray window on 20 keeps the side: all of it goes at once.
        let old = OldSide::new(&s, L, &[], &[20]);
        assert!(
            [20, 21, 22]
                .iter()
                .all(|&id| old.frozen(id) && !old.stays(id))
        );
        assert_eq!(old.busy_ids(), vec![20]);
        // Nothing busy: nothing stays, and the displays cross.
        let old = OldSide::new(&s, L, &[], &[]);
        assert!(!old.stays(20) && old.busy_ids().is_empty());
    }

    /// The built-in display of the audit's case: 1728 x 1117 alone.
    fn built_in() -> Screen {
        user(1, 0., 0., 1728., 1117.)
    }
    /// The size of the bounding box of every display once `planned` applies.
    fn union_after(s: &[Screen], planned: &[(u32, (f64, f64))]) -> (f64, f64) {
        let b = with_origins(s, planned)
            .iter()
            .map(|d| d.rect)
            .reduce(|a, b| a.union(&b))
            .unwrap();
        (b.width, b.height)
    }
    /// The `Right` plan with rows `columns` times `width` wide.
    fn forced(s: &[Screen], columns: usize, width: f64) -> Vec<(u32, (f64, f64))> {
        let grid = Grid::new(s).unwrap();
        grid.plan(grid.start + columns as f64 * width)
    }

    #[test]
    fn six_displays_beside_a_narrow_built_in_pack_into_two_columns() {
        let mut s = vec![built_in()];
        for i in 0..6 {
            s.push(ours(10 + i, i as u64, 1280., 800.));
        }
        // A row as wide as the built-in holds one display: a column six
        // high. The audit's numbers for two and three columns.
        assert_eq!(union_after(&s, &forced(&s, 1, 1280.)), (3008., 5917.));
        assert_eq!(union_after(&s, &forced(&s, 2, 1280.)), (4288., 3517.));
        assert_eq!(union_after(&s, &forced(&s, 3, 1280.)), (5568., 2717.));
        // Longer sides 5917, 4288 and 5568: two columns, three rows.
        let planned = plan(&s, R);
        assert_eq!(planned, forced(&s, 2, 1280.));
        assert_eq!(
            planned.iter().map(|p| p.1).collect::<Vec<_>>(),
            vec![
                (1728., -800.),
                (3008., -800.),
                (1728., -1600.),
                (3008., -1600.),
                (1728., -2400.),
                (3008., -2400.),
            ]
        );
        assert_plan_safe(&s);
    }

    #[test]
    fn on_the_left_the_packed_grid_is_the_mirror_image() {
        let mut s = vec![built_in()];
        for i in 0..6 {
            s.push(ours(10 + i, i as u64, 1280., 800.));
        }
        let left = plan(&s, L);
        assert_eq!(
            left.iter().map(|p| p.1).collect::<Vec<_>>(),
            vec![
                (-1280., -800.),
                (-2560., -800.),
                (-1280., -1600.),
                (-2560., -1600.),
                (-1280., -2400.),
                (-2560., -2400.),
            ]
        );
        assert_eq!(union_after(&s, &left), (4288., 3517.));
        assert!(outer_edge_is_users(&with_origins(&s, &left), L));
    }

    #[test]
    fn mixed_sizes_are_scored_by_the_box_they_make() {
        let mut s = vec![built_in()];
        s.extend([
            ours(10, 1, 1920., 1080.),
            ours(11, 2, 1280., 800.),
            ours(12, 3, 1440., 900.),
            ours(13, 4, 1280., 800.),
        ]);
        // Two of the widest a row would make a box 4928 wide; the column is
        // 4697 high. The column is closer to square, so it stays.
        assert_eq!(union_after(&s, &forced(&s, 1, 1920.)), (3648., 4697.));
        assert_eq!(union_after(&s, &forced(&s, 2, 1920.)), (4928., 3097.));
        assert_eq!(plan(&s, R), forced(&s, 1, 1920.));
        assert_plan_safe(&s);
        // A fifth makes the column 5417 high: rows two of the widest wide.
        // The 1280 one sits beside the taller 1920 one, the next row on the
        // taller's top, the last on the 1440 one.
        s.push(ours(14, 5, 1280., 720.));
        let planned = plan(&s, R);
        assert_eq!(union_after(&s, &forced(&s, 1, 1920.)), (3648., 5417.));
        assert_eq!(planned, forced(&s, 2, 1920.));
        assert_eq!(
            planned.iter().map(|p| p.1).collect::<Vec<_>>(),
            vec![
                (1728., -1080.),
                (3648., -800.),
                (1728., -1980.),
                (3168., -1880.),
                (1728., -2700.),
            ]
        );
        assert_eq!(union_after(&s, &planned), (4928., 3817.));
        assert_plan_safe(&s);
    }

    #[test]
    fn a_column_already_parked_stays_and_a_new_display_packs_beside_it() {
        // Six parked one above the other before rows widened, windows on
        // them: they stay six high until they end (#204).
        let mut s = vec![built_in()];
        for k in 0..6 {
            s.push(ours_at(
                10 + k,
                u64::from(k),
                1728.,
                -800. * f64::from(k + 1),
                1280.,
                800.,
            ));
        }
        let pinned: Vec<(u32, (f64, f64))> = s[1..]
            .iter()
            .map(|d| (d.id, (d.rect.x, d.rect.y)))
            .collect();
        assert_eq!(plan(&s, R), pinned);
        assert_plan_safe(&s);
        // A seventh goes beside the column's foot, not on its top.
        s.push(ours(16, 6, 1280., 800.));
        let planned = plan(&s, R);
        assert_eq!(planned[..6], pinned[..]);
        assert_eq!(planned[6], (16, (3008., -800.)));
        assert_plan_safe(&s);
    }

    /// The six-high parked column of the test above.
    fn parked_column() -> Vec<Screen> {
        let mut s = vec![built_in()];
        for k in 0..6 {
            s.push(ours_at(
                10 + k,
                u64::from(k),
                1728.,
                -800. * f64::from(k + 1),
                1280.,
                800.,
            ));
        }
        s
    }

    #[test]
    fn a_vacated_bridge_is_refilled_rather_than_a_live_display_moved() {
        // The column's second display ended and a new one arrives: it takes
        // the gap, and no live display moves, though wider rows would make
        // a smaller box by moving the four above (#204).
        let mut s = parked_column();
        s.remove(2);
        s.push(ours(16, 6, 1280., 800.));
        let planned = plan(&s, R);
        for d in &s[1..6] {
            assert!(
                planned.contains(&(d.id, (d.rect.x, d.rect.y))),
                "{} moved",
                d.id
            );
        }
        assert!(planned.contains(&(16, (1728., -1600.))));
        assert_plan_safe(&s);
    }

    #[test]
    fn a_vacated_bridge_moves_no_more_displays_than_the_users_width() {
        let mut s = parked_column();
        s.remove(2);
        let narrow = forced(&s, 1, 1280.);
        let still = |planned: &[(u32, (f64, f64))]| {
            s[1..]
                .iter()
                .filter(|d| planned.contains(&(d.id, (d.rect.x, d.rect.y))))
                .count()
        };
        assert!(still(&plan(&s, R)) >= still(&narrow));
        assert_plan_safe(&s);
    }

    #[test]
    fn the_users_outer_edge_holds_for_every_plan_and_every_row_width() {
        let layouts = [
            vec![built_in()],
            desk(),
            unaligned(),
            vec![
                user(1, 0., 0., 2560., 1440.),
                user(2, 2560., -200., 1920., 1080.),
                user(3, 4480., 300., 1728., 1117.),
            ],
            vec![
                user(1, 0., 0., 1728., 1117.),
                user(2, 0., -1080., 1728., 1080.),
            ],
        ];
        let sizes = [(1280., 800.), (1920., 1080.), (1440., 900.), (1280., 720.)];
        for layout in layouts {
            for n in 1..=8u32 {
                let mut s = layout.clone();
                for i in 0..n {
                    let (w, h) = sizes[i as usize % sizes.len()];
                    s.push(ours(10 + i, u64::from(i), w, h));
                }
                assert_plan_safe(&s);
                for side in Side::ALL {
                    let f = facing(&s, side);
                    for columns in 1..=n as usize {
                        let planned = forced(&f, columns, 1920.);
                        assert!(
                            outer_edge_is_users(&with_origins(&f, &planned), R),
                            "{columns} columns {side:?} for {s:?}"
                        );
                    }
                }
            }
        }
    }
}
