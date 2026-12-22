//! Where a loan's windows are before its real input, so a window the input
//! sends off its Agent Display can be put back and its escape explained.

use crate::mac::real_input::UserStill;
use crate::mac::{ax, cg, claims, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::input_queue::Plan;
use std::fmt;

pub(crate) struct Baseline {
    pub(crate) display: DisplayId,
    pub(crate) still: UserStill,
    /// The loan's windows that were physically on `display`.
    pub(crate) windows: Vec<(WindowTarget, Location)>,
}

impl Baseline {
    /// Read it before the first real input event. None for direct input,
    /// which works on the user's own windows. Blocking.
    pub(crate) fn read(display: DisplayId, plan: &Plan) -> Option<Self> {
        let targets = gesture_windows(plan)?;
        let still = UserStill::capture();
        let owners = windows::recorded_owners_snapshot();
        let windows = watched(
            &targets,
            |target| owners.get(&target.window_id) == Some(&display),
            ax::host_window_target,
        )
        .into_iter()
        .filter(|&target| windows::physically_on_display(display, target))
        .map(|target| (target, Location::read(target)))
        .collect();
        Some(Self {
            display,
            still,
            windows,
        })
    }
}

fn gesture_windows(plan: &Plan) -> Option<Vec<WindowTarget>> {
    match plan {
        Plan::Click(click) => Some(vec![click.target]),
        Plan::MenuItem(item) => Some(vec![item.target]),
        Plan::Drag(drag) => Some(vec![drag.target, drag.drop]),
        Plan::Direct(_) => None,
    }
}

/// Each window once. A sheet has no record of its own: its recorded host
/// stands in for it, as the two move together.
fn watched(
    targets: &[WindowTarget],
    recorded: impl Fn(WindowTarget) -> bool,
    host: impl Fn(WindowTarget) -> WindowTarget,
) -> Vec<WindowTarget> {
    let mut out: Vec<WindowTarget> = Vec::new();
    for &target in targets {
        let window = if recorded(target) {
            target
        } else {
            Some(host(target))
                .filter(|&h| recorded(h))
                .unwrap_or(target)
        };
        if !out.contains(&window) {
            out.push(window);
        }
    }
    out
}

/// A window's place, for the escape log. It holds no title.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Location {
    pub(crate) frame: Option<Rect>,
    pub(crate) display: Option<DisplayId>,
    pub(crate) claim: Option<(DisplayId, u64)>,
}

impl Location {
    pub(crate) fn read(target: WindowTarget) -> Self {
        let frame = cg::routing_window_bounds(target);
        Self {
            frame,
            display: frame.and_then(|frame| {
                cg::active_displays()
                    .into_iter()
                    .find(|&d| cg::display_bounds(d).contains(frame.mid()))
            }),
            claim: claims::live_claim(target.window_id),
        }
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.frame {
            Some(r) => write!(f, "{{frame={},{} {}x{}", r.x, r.y, r.width, r.height)?,
            None => f.write_str("{frame=none")?,
        }
        match self.display {
            Some(display) => write!(f, " display={display}")?,
            None => f.write_str(" display=none")?,
        }
        match self.claim {
            Some((display, generation)) => write!(f, " claim={display}#{generation}}}"),
            None => f.write_str(" claim=none}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(window_id: u32) -> WindowTarget {
        WindowTarget { pid: 40, window_id }
    }

    #[test]
    fn a_drag_within_one_window_watches_it_once() {
        assert_eq!(
            watched(&[window(1), window(1)], |_| true, |w| w),
            [window(1)]
        );
        assert_eq!(
            watched(&[window(1), window(2)], |_| true, |w| w),
            [window(1), window(2)]
        );
    }

    #[test]
    fn a_sheet_is_watched_through_its_recorded_host() {
        let recorded = |w| w == window(1);
        assert_eq!(watched(&[window(9)], recorded, |_| window(1)), [window(1)]);
        assert_eq!(
            watched(&[window(1), window(9)], recorded, |_| window(1)),
            [window(1)]
        );
    }

    #[test]
    fn an_unrecorded_host_never_replaces_the_clicked_window() {
        assert_eq!(watched(&[window(9)], |_| false, |_| window(1)), [window(9)]);
    }

    #[test]
    fn a_recorded_window_is_never_swapped_for_its_host() {
        assert_eq!(watched(&[window(1)], |_| true, |_| window(7)), [window(1)]);
    }

    #[test]
    fn a_location_reads_on_one_line() {
        let at = Location {
            frame: Some(Rect::new(10.0, 20.0, 400.0, 300.0)),
            display: Some(7),
            claim: Some((7, 3)),
        };
        assert_eq!(at.to_string(), "{frame=10,20 400x300 display=7 claim=7#3}");
        let nowhere = Location {
            frame: None,
            display: None,
            claim: None,
        };
        assert_eq!(nowhere.to_string(), "{frame=none display=none claim=none}");
    }
}
