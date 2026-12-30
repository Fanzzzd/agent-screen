//! A drag with the user's real pointer (ADR 0013, "Drags between
//! windows"). A drag may run from one window to another on the same Agent
//! Display, as a file from Finder onto a web page does (issue #166). A
//! system drag session follows only the real pointer, so such a drag can't
//! run in the background; it asks for the user's pointer instead.

use crate::model::{Rect, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;

/// Why a drag between two windows enters the Input Queue.
pub const BETWEEN_WINDOWS: &str = "A drag from one window to another, such as a file onto a web page, needs a system drag session, which follows only the user's pointer, so it can't run in the background.";

/// A drag the user allowed, in global points: its display, its ends, and
/// the windows under them when the agent asked. Both are the same window
/// for a drag within one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Path {
    pub area: Rect,
    pub from: (f64, f64),
    pub to: (f64, f64),
    pub source: WindowTarget,
    pub drop: WindowTarget,
}

/// Whether a background drag from a window to another must ask for the
/// user's pointer: both ends lie on windows, and not the same one.
pub fn between_windows(start: Option<WindowTarget>, end: Option<WindowTarget>) -> bool {
    matches!((start, end), (Some(a), Some(b)) if a != b)
}

/// Why the drag may not send its event at `at`, or None. `under` is the
/// topmost ordinary window there; `on_display`, the windows on the drag's
/// Agent Display when its loan began. The press must land on the source
/// window and the release on the drop window. On the way the pointer may
/// cross any window of that display, or none, but never leave it.
pub fn refusal(
    path: &Path,
    at: (f64, f64),
    under: Option<WindowTarget>,
    on_display: &[WindowTarget],
) -> Option<&'static str> {
    if !path.area.contains(at) {
        return Some("the drag would leave its Agent Display");
    }
    if at == path.from {
        return (under != Some(path.source)).then_some("the window was covered or left the screen");
    }
    if at == path.to {
        return (under != Some(path.drop))
            .then_some("the drop window was covered or left the screen");
    }
    under
        .is_some_and(|w| !on_display.contains(&w))
        .then_some("the drag would cross a window that isn't on its Agent Display")
}

/// A drag's travel never takes fewer events than this, so a short drag
/// still reaches the drop window as several moves, or more than this, so
/// a long one doesn't take longer than a person's.
pub const MIN_STEPS: usize = 12;
pub const MAX_STEPS: usize = 24;
/// Points of travel per event between the two limits.
const SPACING: f64 = 24.0;
/// How far from the press the source must see the pointer before the drag
/// waits for its system drag session: past `AppKit`'s few points of drag
/// threshold, which Finder's icons and the filedrag fixture use.
pub const SESSION_AFTER: f64 = 6.0;

/// How many events carry a drag of `distance` points from the press to
/// the release.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a positive step count bounded by the clamp"
)]
pub fn steps(distance: f64) -> usize {
    if distance <= 0.0 || !distance.is_finite() {
        return 1;
    }
    ((distance / SPACING).ceil() as usize).clamp(MIN_STEPS, MAX_STEPS)
}

/// At least this many moves of a drag land on its drop window, the
/// release point's included: a web page hears each as a dragover.
pub const MOVES_OVER_DROP: usize = 3;
/// The pointer is over the drop window at least this long before the
/// release, from its first move there. Chromium answers each dragover
/// from the page's process a moment later, and `AppKit` drops nothing when
/// the last answer it had was a refusal, which is what a page's answer is
/// until it has heard the drag.
pub const OVER_DROP_MS: u64 = 200;
/// The pointer rests on the release point at least this long.
pub const REST_MS: u64 = 50;

/// The points of a drag's travel after the press at `from`, the last
/// exactly `to`, which lies on the drop window's frame `drop`. They ease
/// in and out, as a person's hand does: the first moves are a few points,
/// so the source sees the drag start where it was pressed, and the last
/// ones land close to `to`. When fewer than `MOVES_OVER_DROP` land on
/// `drop`, as on a small drop window, the moves from where the path enters
/// it are spread evenly to `to` instead.
#[expect(clippy::cast_precision_loss, reason = "step counts are tiny")]
pub fn travel(from: (f64, f64), to: (f64, f64), drop: Rect) -> Vec<(f64, f64)> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let n = steps(dx.hypot(dy));
    let at = |t: f64| (from.0 + dx * t, from.1 + dy * t);
    let mut points: Vec<(f64, f64)> = (1..=n)
        .map(|i| {
            if i == n {
                return to;
            }
            let t = i as f64 / n as f64;
            at(t * t * (3.0 - 2.0 * t))
        })
        .collect();
    if points.iter().filter(|p| drop.contains(**p)).count() >= MOVES_OVER_DROP
        || !drop.contains(to)
        || drop.contains(from)
    {
        return points;
    }
    // The straight path enters the frame once, as a frame is convex and
    // `to` lies on it: find where, between the press and the release.
    let (mut outside, mut inside) = (0.0, 1.0);
    for _ in 0..40 {
        let mid = f64::midpoint(outside, inside);
        if drop.contains(at(mid)) {
            inside = mid;
        } else {
            outside = mid;
        }
    }
    points.retain(|p| !drop.contains(*p) && length(from, *p) < length(from, at(inside)));
    let k = MOVES_OVER_DROP as f64;
    points.extend((1..=MOVES_OVER_DROP).map(|i| {
        if i == MOVES_OVER_DROP {
            to
        } else {
            at(inside + (1.0 - inside) * i as f64 / k)
        }
    }));
    points
}

fn length(a: (f64, f64), b: (f64, f64)) -> f64 {
    (b.0 - a.0).hypot(b.1 - a.1)
}

/// How long the pointer rests on the release point, once it has been over
/// the drop window for `over_ms`: `REST_MS`, or longer until it has been
/// there `OVER_DROP_MS`.
pub fn rest_before_release(over_ms: u64) -> u64 {
    REST_MS.max(OVER_DROP_MS.saturating_sub(over_ms))
}

/// What a release at a point where one may go would reach.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spot {
    /// The window the press started in is there.
    pub source: bool,
    /// The window the press would end in is there.
    pub drop: bool,
    /// No window is there.
    pub empty: bool,
}

/// The pointer while it holds a button down that has to go up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Held {
    pub at: (f64, f64),
    /// The pointer may still be moved. Not once the loan's hold on the
    /// user's input is over: it is theirs then.
    pub may_move: bool,
}

/// Where on `display` the button of a press that has to stop goes up:
/// back at `from`, where the pointer is (`held`), or at a point that
/// drops nothing, one with no window first. Never a point off `display`:
/// the pointer goes there, and other displays are the user's. `look` gives
/// None where no release may go, as over a Protected App, and this gives
/// None when that is so everywhere. A pointer that may not move gives its
/// own place or None: where nothing drops, or for a click, whose ends are
/// one point, the window it pressed.
pub fn release_point(
    display: Rect,
    (from, to): ((f64, f64), (f64, f64)),
    held: Held,
    look: impl Fn((f64, f64)) -> Option<Spot>,
) -> Option<(f64, f64)> {
    const CELLS: u32 = 5;
    let current = held.at;
    let on_display = |p| Some(p).filter(|p| display.contains(*p)).and_then(&look);
    if !held.may_move {
        return on_display(current)
            .filter(|spot| !spot.drop || (spot.source && from == to))
            .map(|_| current);
    }
    let back = on_display(from);
    if back.is_some_and(|spot| spot.source) {
        return Some(from);
    }
    let drops_nothing = |p| on_display(p).filter(|spot| !spot.drop);
    if current != to && drops_nothing(current).is_some() {
        return Some(current);
    }
    let along = |start: f64, length: f64, cell: u32| {
        start + length * (f64::from(cell) + 0.5) / f64::from(CELLS)
    };
    let mut over_window = None;
    for cell in 0..CELLS * CELLS {
        let p = (
            along(display.x, display.width, cell % CELLS),
            along(display.y, display.height, cell / CELLS),
        );
        match drops_nothing(p) {
            Some(spot) if spot.empty => return Some(p),
            Some(_) => over_window = over_window.or(Some(p)),
            None => {}
        }
    }
    over_window.or_else(|| back.map(|_| from))
}

/// The index in `points` after which a drag between two windows waits for
/// the source's system drag session: the first point `SESSION_AFTER` from
/// the press, or the last point of a shorter drag.
pub fn session_step(from: (f64, f64), points: &[(f64, f64)]) -> Option<usize> {
    let last = points.last()?;
    let far = SESSION_AFTER.min((last.0 - from.0).hypot(last.1 - from.1));
    points
        .iter()
        .position(|p| (p.0 - from.0).hypot(p.1 - from.1) >= far)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: WindowTarget = WindowTarget {
        pid: 1,
        window_id: 10,
    };
    const DROP: WindowTarget = WindowTarget {
        pid: 2,
        window_id: 20,
    };
    const OTHER: WindowTarget = WindowTarget {
        pid: 3,
        window_id: 30,
    };
    const USERS: WindowTarget = WindowTarget {
        pid: 4,
        window_id: 40,
    };

    const RELEASE_AREA: Rect = Rect::new(2000.0, 0.0, 1280.0, 800.0);

    fn held(at: (f64, f64)) -> Held {
        Held { at, may_move: true }
    }

    #[test]
    fn a_release_never_leaves_the_display_for_the_users() {
        let users = (500.0, 300.0);
        let only_users_is_clear = |p| {
            (!RELEASE_AREA.contains(p)).then(|| Spot {
                source: p == users,
                empty: true,
                ..Spot::default()
            })
        };
        let item = (2300.0, 300.0);
        for ends in [(item, item), (users, item), (item, users)] {
            for current in [item, users] {
                assert_eq!(
                    release_point(RELEASE_AREA, ends, held(current), only_users_is_clear),
                    None,
                    "{ends:?} {current:?}"
                );
            }
        }
        let gone = Rect::new(0.0, 0.0, 0.0, 0.0);
        assert_eq!(
            release_point(gone, (item, item), held(users), |_| Some(Spot::default())),
            None
        );
    }

    #[test]
    fn release_probes_only_inside_the_target_even_at_shared_edges() {
        let left = Rect::new(-100.0, -50.0, 100.0, 100.0);
        let to = (-50.0, 0.0);
        let clear = |p| {
            assert!(left.contains(p));
            Some(Spot {
                empty: true,
                ..Spot::default()
            })
        };
        let ends = ((0.0, 0.0), to);
        assert_eq!(
            release_point(left, ends, held((-100.0, -50.0)), clear),
            Some((-100.0, -50.0))
        );
        assert_eq!(
            release_point(left, ends, held((-50.0, 50.0)), clear),
            Some((-90.0, -40.0))
        );
        assert_eq!(
            release_point(left, ends, held((0.0, 0.0)), |p| {
                assert!(left.contains(p));
                None
            }),
            None
        );
    }

    #[test]
    fn a_pointer_that_may_not_move_releases_where_it_is_or_nowhere() {
        let (from, to) = ((2300.0, 300.0), (2900.0, 300.0));
        let release_of = |ends, at, look: &dyn Fn((f64, f64)) -> Option<Spot>| {
            let held = Held {
                at,
                may_move: false,
            };
            release_point(RELEASE_AREA, ends, held, |p| {
                assert_eq!(p, at, "no other place is of use");
                look(p)
            })
        };
        let release =
            |at, look: &dyn Fn((f64, f64)) -> Option<Spot>| release_of((from, to), at, look);
        let spot = |source, drop| {
            move |_| {
                Some(Spot {
                    source,
                    drop,
                    empty: false,
                })
            }
        };
        let midway = (2600.0, 300.0);
        assert_eq!(release(midway, &spot(true, false)), Some(midway));
        for at in [from, midway, to] {
            assert_eq!(
                release(at, &spot(true, true)),
                None,
                "a drag within a window could drop there"
            );
        }
        let click = (from, from);
        assert_eq!(release_of(click, midway, &spot(true, true)), Some(midway));
        assert_eq!(release_of(click, midway, &spot(false, true)), None);
        assert_eq!(release(midway, &spot(false, false)), Some(midway));
        assert_eq!(release(midway, &spot(false, true)), None, "it would drop");
        assert_eq!(release(midway, &|_| None), None, "a Protected App");
        let off = (-5000.0, 0.0);
        assert_eq!(release(off, &|_| panic!("off the display")), None);
    }

    #[test]
    fn a_release_goes_back_or_to_a_point_that_drops_nothing() {
        let (from, to) = ((2300.0, 300.0), (2900.0, 300.0));
        let release = |current, look: &dyn Fn((f64, f64)) -> Option<Spot>| {
            release_point(RELEASE_AREA, (from, to), held(current), look)
        };
        let source = |_| {
            Some(Spot {
                source: true,
                ..Spot::default()
            })
        };
        assert_eq!(release(to, &source), Some(from));
        let midway = (2600.0, 300.0);
        assert_eq!(release(midway, &|_| Some(Spot::default())), Some(midway));
        let desktop_right = |p: (f64, f64)| {
            Some(Spot {
                drop: p.0 < 2900.0,
                empty: p.0 > 3000.0,
                ..Spot::default()
            })
        };
        assert!(release(to, &desktop_right).is_some_and(|p| p.0 > 3000.0));
        let all_drop = |_| {
            Some(Spot {
                drop: true,
                ..Spot::default()
            })
        };
        assert_eq!(release(to, &all_drop), Some(from));
    }

    fn path() -> Path {
        Path {
            area: Rect::new(2000.0, 0.0, 1280.0, 800.0),
            from: (2300.0, 300.0),
            to: (2900.0, 300.0),
            source: SOURCE,
            drop: DROP,
        }
    }

    #[test]
    fn a_drag_runs_from_one_window_to_another_on_its_display() {
        let on = [SOURCE, DROP, OTHER];
        let p = path();
        assert_eq!(refusal(&p, p.from, Some(SOURCE), &on), None);
        assert_eq!(refusal(&p, (2500.0, 300.0), Some(SOURCE), &on), None);
        assert_eq!(refusal(&p, (2600.0, 300.0), Some(OTHER), &on), None);
        // Between windows, or under the drag's own image.
        assert_eq!(refusal(&p, (2650.0, 300.0), None, &on), None);
        assert_eq!(refusal(&p, p.to, Some(DROP), &on), None);
    }

    #[test]
    fn the_press_and_the_release_land_only_on_their_windows() {
        let on = [SOURCE, DROP, OTHER];
        let p = path();
        assert!(refusal(&p, p.from, Some(OTHER), &on).is_some());
        assert!(refusal(&p, p.from, None, &on).is_some());
        assert!(refusal(&p, p.to, Some(OTHER), &on).is_some_and(|why| why.contains("drop window")));
        assert!(refusal(&p, p.to, None, &on).is_some());
    }

    #[test]
    fn the_path_never_leaves_its_display_or_crosses_a_window_not_on_it() {
        let on = [SOURCE, DROP];
        let p = path();
        assert!(refusal(&p, (1999.0, 300.0), None, &on).is_some());
        assert!(refusal(&p, (2600.0, 800.0), None, &on).is_some());
        assert!(refusal(&p, (2600.0, 300.0), Some(USERS), &on).is_some());
    }

    #[test]
    fn a_drag_within_one_window_keeps_its_rule() {
        let on = [SOURCE];
        let p = Path {
            to: (2400.0, 300.0),
            drop: SOURCE,
            ..path()
        };
        assert_eq!(refusal(&p, p.to, Some(SOURCE), &on), None);
        assert!(refusal(&p, p.to, None, &on).is_some());
    }

    #[test]
    fn the_number_of_moves_follows_the_distance_within_its_limits() {
        assert_eq!(steps(0.0), 1);
        assert_eq!(steps(f64::NAN), 1);
        assert_eq!(steps(5.0), MIN_STEPS);
        assert_eq!(steps(80.0), MIN_STEPS);
        assert_eq!(steps(400.0), 17);
        assert_eq!(steps(580.0), MAX_STEPS);
        assert_eq!(steps(5000.0), MAX_STEPS);
    }

    #[test]
    fn the_travel_eases_from_the_press_to_exactly_the_release() {
        let (from, to) = ((320.0, 268.0), (900.0, 268.0));
        let drop = Rect::new(700.0, 120.0, 400.0, 300.0);
        let points = travel(from, to, drop);
        assert_eq!(points.len(), MAX_STEPS);
        assert_eq!(*points.last().unwrap(), to);
        // Each move goes further, none back, and none sits on the press.
        let far: Vec<f64> = points.iter().map(|p| length(from, *p)).collect();
        assert!(far.windows(2).all(|w| w[1] > w[0]));
        assert!(far[0] > 0.0);
        // The first move stays under the drag threshold, as a hand's does.
        assert!(far[0] < 4.0);
        // Several moves land near the drop point before the release.
        let near = points.iter().filter(|p| length(**p, to) < 16.0).count();
        assert!(near >= 3, "{near} points near the end");
        assert!(points.iter().filter(|p| drop.contains(**p)).count() >= MOVES_OVER_DROP);
        // A zero-length drag releases where it pressed.
        assert_eq!(travel(from, from, drop), vec![from]);
    }

    #[test]
    fn a_small_drop_window_still_gets_several_moves_over_it() {
        let (from, to) = ((100.0, 300.0), (900.0, 300.0));
        // 16 points wide around the end: the eased path puts 2 moves on it.
        let drop = Rect::new(892.0, 290.0, 16.0, 20.0);
        let eased = travel(from, to, Rect::new(0.0, 0.0, 0.0, 0.0));
        assert!(eased.iter().filter(|p| drop.contains(**p)).count() < MOVES_OVER_DROP);
        let points = travel(from, to, drop);
        assert_eq!(*points.last().unwrap(), to);
        let over = points.iter().filter(|p| drop.contains(**p)).count();
        assert_eq!(over, MOVES_OVER_DROP);
        // Still ever further from the press, and the ones over the window
        // come last.
        let far: Vec<f64> = points.iter().map(|p| length(from, *p)).collect();
        assert!(far.windows(2).all(|w| w[1] > w[0]));
        assert!(
            points[points.len() - MOVES_OVER_DROP..]
                .iter()
                .all(|p| drop.contains(*p))
        );
        // A drag within one window keeps its eased path.
        let window = Rect::new(0.0, 0.0, 1000.0, 600.0);
        assert_eq!(travel(from, to, window), eased);
    }

    #[test]
    fn the_pointer_waits_over_the_drop_window_before_the_release() {
        assert_eq!(rest_before_release(0), OVER_DROP_MS);
        assert_eq!(rest_before_release(120), OVER_DROP_MS - 120);
        assert_eq!(rest_before_release(180), REST_MS);
        assert_eq!(rest_before_release(5_000), REST_MS);
    }

    #[test]
    fn the_session_wait_comes_once_the_drag_is_past_its_threshold() {
        let from = (100.0, 100.0);
        let points = travel(from, (700.0, 100.0), Rect::new(600.0, 0.0, 200.0, 200.0));
        let i = session_step(from, &points).unwrap();
        assert!(length(from, points[i]) >= SESSION_AFTER);
        assert!(length(from, points[i - 1]) < SESSION_AFTER);
        assert!(i <= 3, "the session wait comes at move {i}");
        // A drag shorter than the threshold waits after its last move.
        let short = travel(from, (103.0, 100.0), Rect::new(0.0, 0.0, 200.0, 200.0));
        assert_eq!(session_step(from, &short), Some(short.len() - 1));
        assert_eq!(session_step(from, &[]), None);
    }

    #[test]
    fn only_a_drag_between_two_windows_asks_for_the_pointer() {
        assert!(between_windows(Some(SOURCE), Some(DROP)));
        assert!(!between_windows(Some(SOURCE), Some(SOURCE)));
        assert!(!between_windows(Some(SOURCE), None));
        assert!(!between_windows(None, Some(DROP)));
    }
}
