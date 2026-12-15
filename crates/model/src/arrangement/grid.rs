use super::{Role, Screen, Side, user_bounds};
use crate::model::Rect;
#[cfg(not(test))]
use crate::prelude::*;

/// `rect` mirrored around x = 0. Mirroring twice gives `rect` back.
pub(super) fn mirror(rect: &Rect) -> Rect {
    Rect::new(flip(rect.x, rect.width), rect.y, rect.width, rect.height)
}

/// The mirrored x of a span starting at `x`, `width` wide; never -0.
pub(super) fn flip(x: f64, width: f64) -> f64 {
    -(x + width) + 0.0
}

/// `screens` as the `Right` rule sees them for `side`: as they are for
/// `Right`, mirrored around x = 0 for `Left`.
pub(super) fn facing(screens: &[Screen], side: Side) -> Vec<Screen> {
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
/// and `AeroSpace` places its closet. False without a user display.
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

/// The `Right` rule's corner: the top-right corner of the rightmost user
/// display, the topmost one when several end at the same x.
fn corner_right(screens: &[Screen]) -> Option<(f64, f64)> {
    screens
        .iter()
        .filter(|s| s.role == Role::User)
        .map(|s| (s.rect.max_x(), s.rect.y))
        .reduce(|a, b| match b.0.total_cmp(&a.0) {
            core::cmp::Ordering::Greater => b,
            core::cmp::Ordering::Equal if b.1 < a.1 => b,
            _ => a,
        })
}

/// The `Right` rule's plan: where each of Agent Screen's displays goes, as
/// origins.
///
/// Displays of ours that are already `out_of_the_way`, overlap neither a fixed
/// display nor an earlier display of ours, and stay attached to the user's
/// screens keep their origins: moving a live display in CoreGraphics moves only
/// its viewport while `WindowServer` leaves windows at their global coordinates,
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
    fn new(screens: &'a [Screen]) -> Option<Self> {
        let user = user_bounds(screens)?;
        let (right, top) = corner_right(screens)?;
        // Keep clear of fixed displays above the corner: another instance's
        // grid. AeroSpace's closet hangs below, out of the way.
        let fixed: Vec<Rect> = screens
            .iter()
            .filter(|s| s.role == Role::Fixed && s.rect.y < top && s.rect.max_x() > right)
            .map(|s| s.rect)
            .collect();
        // Only advance `start` across fixed displays that reach down to `top`;
        // a wider fixed display sitting strictly above `top` stays in `fixed`
        // for collision checks, so a shorter display of ours can still attach
        // to the narrower fixed display below it instead of starting in mid-air.
        let mut start = right;
        while let Some(end) = fixed
            .iter()
            .filter(|f| f.x <= start && f.max_x() > start && f.max_y() >= top)
            .map(Rect::max_x)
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
                    let rect_of = |want: u32| {
                        ours.iter()
                            .find(|&&(_, id, _)| id == want)
                            .expect("a pinned id is one of ours")
                            .2
                    };
                    let (ra, rb) = (rect_of(a), rect_of(b));
                    (-ra.y, ra.x)
                        .partial_cmp(&(-rb.y, rb.x))
                        .unwrap_or(core::cmp::Ordering::Equal)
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
    let baseline = with_origins(grid.screens, &planned);
    let mut best = users_width;
    let mut best_connected = connected(&baseline);
    let mut best_rank = (moved(&planned), score(&baseline));
    for columns in 1..=grid.ours.len() {
        let row_width = count_f64(columns) * widest;
        if row_width <= users_width {
            continue;
        }
        let planned = grid.plan(grid.start + row_width);
        let after = with_origins(grid.screens, &planned);
        let rank = (moved(&planned), score(&after));
        if connected(&after)
            && (!best_connected
                || rank.0 < best_rank.0
                || (rank.0 == best_rank.0 && rank.1 < best_rank.1))
        {
            (best, best_connected, best_rank) = (row_width, true, rank);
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
            let candidate = settle_floating(candidate, start, top, &obstacles, screens);
            let y = candidate.y;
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

/// If `candidate` would float with an air gap above a shorter display in the
/// previous row (touching neither an already-placed obstacle nor a user
/// display), drop it straight down toward `top` until it rests on the highest
/// obstacle under its horizontal span, or aligns with its left neighbor when
/// nothing sits underneath.
fn settle_floating(
    candidate: Rect,
    start: f64,
    top: f64,
    obstacles: &[Rect],
    screens: &[Screen],
) -> Rect {
    let attached = obstacles.iter().any(|o| touches(&candidate, o))
        || screens
            .iter()
            .any(|s| s.role == Role::User && touches(&candidate, &s.rect));
    if attached {
        return candidate;
    }
    let bottom = candidate.max_y();
    let floor = obstacles
        .iter()
        .filter(|o| o.x < candidate.max_x() && o.max_x() > candidate.x && o.y >= bottom)
        .map(|o| o.y)
        .fold(top, f64::min);
    let settled_bottom = if candidate.x > start {
        #[expect(
            clippy::float_cmp,
            reason = "exact horizontal abutment from x += width / hit.max_x()"
        )]
        let left_support = obstacles
            .iter()
            .filter(|o| o.max_x() == candidate.x && o.y >= bottom)
            .map(Rect::max_y)
            .fold(top, f64::min);
        floor.min(left_support)
    } else {
        floor
    };
    Rect::new(
        candidate.x,
        settled_bottom - candidate.height,
        candidate.width,
        candidate.height,
    )
}

pub(super) fn with_origins(screens: &[Screen], origins: &[(u32, (f64, f64))]) -> Vec<Screen> {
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
pub(super) fn touches(a: &Rect, b: &Rect) -> bool {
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
/// the lid closed with no external screen, where only `AeroSpace`'s closet,
/// which is no user display, holds the main display's place (#363). There
/// is nothing to keep clear, but a display parked anywhere could land on
/// the main display when it comes back. So a stand-in user display takes
/// the closet's bounds, at 0,0 where macOS put it in the main display's
/// place. Only parking sees it (tuck, `parked_safely`, the old side,
/// `connected`), never the landing check or the snapshot of the user's
/// displays: there is no user display there to land on or put back.
///
/// The stand-in is the closet and no larger. `WindowServer` keeps a display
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
pub(super) fn shares_edge(a: &Rect, b: &Rect) -> bool {
    let overlap = |a0: f64, a1: f64, b0: f64, b1: f64| a1.min(b1) > a0.max(b0);
    #[expect(
        clippy::float_cmp,
        reason = "exact comparison is the rule: an epsilon misses real changes of small values"
    )]
    let same = |p: f64, q: f64| p == q;
    ((same(a.x, b.max_x()) || same(a.max_x(), b.x)) && overlap(a.y, a.max_y(), b.y, b.max_y()))
        || ((same(a.y, b.max_y()) || same(a.max_y(), b.y))
            && overlap(a.x, a.max_x(), b.x, b.max_x()))
}

fn count_f64(n: usize) -> f64 {
    f64::from(u32::try_from(n).unwrap_or(u32::MAX))
}

#[cfg(test)]
/// The `Right` plan with rows `columns` times `width` wide.
pub(super) fn forced(s: &[Screen], columns: usize, width: f64) -> Vec<(u32, (f64, f64))> {
    let grid = Grid::new(s).unwrap();
    grid.plan(grid.start + count_f64(columns) * width)
}
