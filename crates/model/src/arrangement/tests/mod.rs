use super::grid::{facing, flip, forced, mirror, shares_edge, touches, with_origins};
use super::*;
use crate::model::WindowTarget;

mod before_change;
mod display_holding;
mod grid;
mod old_side;
mod packed_grid;
mod park_setting;
mod repark;
mod stand_in;

const R: Side = Side::Right;

const L: Side = Side::Left;

/// The edge of all non-Fixed displays' bounding box opposite `side` belongs to
/// a user display (ADR 0026).
fn outer_edge_is_users(screens: &[Screen], side: Side) -> bool {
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

/// The built-in display on this Mac, and the closet `AeroSpace` leaves in
/// its place at 0,0 with the lid closed. Parking sees neither the
/// closet, which `active_displays` leaves out, nor a user display
/// (#363).
const MAIN: (f64, f64) = (1728., 1117.);

/// The closet as the main display, which no list of screens holds.
const CLOSET: (u32, Rect) = (1759, Rect::new(0., 0., MAIN.0, MAIN.1));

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

fn fixed(id: u32, x: f64, y: f64, w: f64, h: f64) -> Screen {
    Screen {
        id,
        rect: Rect::new(x, y, w, h),
        role: Role::Fixed,
    }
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
