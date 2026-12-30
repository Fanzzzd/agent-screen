//! Where a loan's windows are before its real input, so a window the input
//! sends off its Agent Display can be put back and its escape explained.

use super::{OpenedPopup, Permit};
use crate::mac::input::Forwarder;
use crate::mac::real_input::UserStill;
use crate::mac::{ax, cg, claims, windows};
use crate::model::{Display, DisplayId, DisplayKind, Rect, WindowTarget};
use agent_screen_model::input_queue::Plan;
use std::fmt;

/// The live display a loan's real input goes to, with its Takeover and the
/// windows it held then.
pub(crate) struct Stage {
    pub(super) display: DisplayId,
    pub(super) lifetime: (DisplayKind, u64),
    /// Each window held, with its record's serial.
    pub(super) records: Vec<(WindowTarget, u64)>,
    /// Those of `records` that prove the window is the session's.
    pub(super) own: Vec<(WindowTarget, u64)>,
    /// The pop-up the grant's last real click opened there.
    pub(super) popup: Option<OpenedPopup>,
    pub(super) forwarder: Forwarder,
    pub(super) takeover_epoch: u64,
}

impl Stage {
    pub(crate) fn new<H>(d: &Display<H>, forwarder: Forwarder, popup: Option<OpenedPopup>) -> Self {
        Self {
            display: d.id,
            lifetime: (d.kind, d.lifetime),
            records: d.settled_records(),
            own: d.proven_records(),
            popup,
            takeover_epoch: forwarder.takeover_epoch(),
            forwarder,
        }
    }
}

pub(crate) struct Baseline {
    pub(crate) display: DisplayId,
    pub(crate) lifetime: (DisplayKind, u64),
    /// The loan's windows that were physically on `display`.
    pub(crate) windows: Vec<Watched>,
}

pub(crate) struct Watched {
    pub(crate) target: WindowTarget,
    pub(crate) before: Location,
    /// The window's record in the `Stage`. None for one the display did not
    /// hold then, which is never moved.
    pub(crate) record: Option<u64>,
    pub(crate) permit: Permit,
}

impl Baseline {
    /// Read it before the first real input event. None for direct input,
    /// which works on the user's own windows, and for a display that ended.
    /// Blocking.
    pub(crate) fn read(stage: Option<&Stage>, plan: &Plan) -> Option<Self> {
        let stage = stage?;
        let targets = gesture_windows(plan)?;
        let still = UserStill::capture();
        let (display, lifetime) = (stage.display, stage.lifetime);
        let windows = watched(&targets, &stage.records, ax::host_window_target)
            .into_iter()
            .filter(|&(target, _)| windows::physically_on_display(display, target))
            .map(|(target, record)| Watched {
                target,
                before: Location::read(target),
                record,
                permit: Permit::begin(still, stage, target.window_id),
            })
            .collect();
        Some(Self {
            display,
            lifetime,
            windows,
        })
    }
}

pub(crate) fn gesture_windows(plan: &Plan) -> Option<Vec<WindowTarget>> {
    match plan {
        Plan::Click(click) => Some(vec![click.target]),
        Plan::MenuItem(item) => Some(vec![item.target]),
        Plan::Drag(drag) => Some(vec![drag.target, drag.drop]),
        Plan::Direct(_) => None,
    }
}

/// Each window once, with its record's serial. A sheet has no record of its
/// own: its recorded host stands in for it, as the two move together. Asking
/// for the host blocks, so whether a window is recorded comes from `records`
/// alone, read before.
pub(super) fn watched(
    targets: &[WindowTarget],
    records: &[(WindowTarget, u64)],
    host: impl Fn(WindowTarget) -> WindowTarget,
) -> Vec<(WindowTarget, Option<u64>)> {
    let recorded = |target| records.iter().find(|&&(held, _)| held == target);
    let mut out: Vec<(WindowTarget, Option<u64>)> = Vec::new();
    for &target in targets {
        let window = recorded(target)
            .or_else(|| recorded(host(target)))
            .map_or((target, None), |&(held, serial)| (held, Some(serial)));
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
    use crate::model::{DEFAULT_SIZE, Displays, Origin, Owner};
    use std::cell::RefCell;

    fn window(window_id: u32) -> WindowTarget {
        WindowTarget { pid: 40, window_id }
    }

    #[test]
    fn a_drag_within_one_window_watches_it_once() {
        let records = [(window(1), 5), (window(2), 6)];
        let (one, two) = ((window(1), Some(5)), (window(2), Some(6)));
        assert_eq!(watched(&[window(1), window(1)], &records, |w| w), [one]);
        assert_eq!(
            watched(&[window(1), window(2)], &records, |w| w),
            [one, two]
        );
    }

    #[test]
    fn a_sheet_is_watched_through_its_recorded_host() {
        let records = [(window(1), 5)];
        let host = [(window(1), Some(5))];
        assert_eq!(watched(&[window(9)], &records, |_| window(1)), host);
        assert_eq!(
            watched(&[window(1), window(9)], &records, |_| window(1)),
            host
        );
    }

    #[test]
    fn an_unrecorded_host_never_replaces_the_clicked_window() {
        let clicked = [(window(9), None)];
        assert_eq!(watched(&[window(9)], &[], |_| window(1)), clicked);
    }

    #[test]
    fn a_recorded_window_is_never_swapped_for_its_host() {
        let records = [(window(1), 5), (window(7), 6)];
        let clicked = [(window(1), Some(5))];
        assert_eq!(watched(&[window(1)], &records, |_| window(7)), clicked);
    }

    #[test]
    fn a_window_recorded_while_its_host_is_looked_up_stays_unrecorded() {
        let mut displays = Displays::<()>::default();
        let owner = Owner {
            session_key: "session".into(),
            client: "Codex".into(),
            title: "Task".into(),
            connection: 1,
        };
        displays.add(7, "Task".into(), DEFAULT_SIZE, Some(owner), ());
        let stage = Stage::new(displays.get(7).unwrap(), Forwarder::for_display(7), None);
        let displays = RefCell::new(displays);
        let claimed_meanwhile = |target| {
            let mut displays = displays.borrow_mut();
            let d = displays.get_mut(7).unwrap();
            d.claim(target, Origin::Launched, None);
            target
        };
        let clicked = [(window(9), None)];
        assert_eq!(
            watched(&[window(9)], &stage.records, claimed_meanwhile),
            clicked
        );
        let displays = displays.borrow();
        assert!(displays.get(7).unwrap().settled_serial(window(9)).is_some());
    }

    #[test]
    fn a_record_of_another_process_with_the_same_window_number_is_not_the_targets() {
        let records = [(window(1), 5)];
        let recycled = WindowTarget {
            pid: 41,
            window_id: 1,
        };
        assert_eq!(watched(&[recycled], &records, |w| w), [(recycled, None)]);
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
