//! What a loan did to the view the agent read, for its element numbers.

use crate::mac::{ax, cg};
use crate::model::{WindowId, WindowTarget};
use crate::numbers::{self, Live, Sent};
use agent_screen_model::input_queue::{DirectAction, Plan};
use std::cell::RefCell;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Report {
    /// What it sends once any of it goes out.
    pub sent: Option<Sent>,
    /// The window its click lands in.
    pub hit: Option<WindowId>,
    /// The window whose element it edited, with the title it has after.
    pub edited: Option<(WindowId, Option<String>)>,
}

impl Report {
    /// Read before the loan runs: a click may close the window it lands in.
    pub(super) fn of(plan: &Plan) -> Self {
        let hit = match plan {
            Plan::Click(click) => Some(click.menu.map_or(click.target, |(menu, _)| menu).window_id),
            Plan::Direct(direct) => match direct.action {
                DirectAction::Click { at, .. } => {
                    cg::user_display_hit_at(at).map(|hit| hit.target.window_id)
                }
                _ => None,
            },
            Plan::Drag(_) | Plan::MenuItem(_) => None,
        };
        Self {
            sent: plan.sent(),
            hit,
            edited: None,
        }
    }
}

/// A report as the loan's own thread fills it in.
#[derive(Default)]
pub(crate) struct Reporting(RefCell<Report>);

impl Reporting {
    pub(super) fn begin(&self, plan: &Plan) {
        self.0.replace(Report::of(plan));
    }

    /// An element's action is about to go out through accessibility.
    pub(super) fn element(&self, action: &str, live: &Live) {
        self.0.borrow_mut().sent = Sent::of_action(action, &live.face, None);
    }

    /// A click stands in for an element's action.
    pub(super) fn clicks(&self, at: (f64, f64), window: WindowId) {
        let mut report = self.0.borrow_mut();
        report.sent = Some(Sent::Click(at));
        report.hit = Some(window);
    }

    /// An element's action is over.
    pub(super) fn finish(&self, action: &str, window: WindowTarget) {
        if numbers::edits(action) {
            self.0.borrow_mut().edited = Some((window.window_id, ax::window_title(window)));
        }
    }

    pub(crate) fn take(self) -> Report {
        self.0.into_inner()
    }
}

#[test]
fn a_click_that_stands_in_for_a_press_is_reported_as_one() {
    use crate::numbers::Face;
    let live = |role: &str| Live {
        face: Face::new(role, None, Some("Send"), None),
        title: None,
    };
    let reporting = Reporting::default();
    reporting.element("press", &live("AXButton"));
    assert_eq!(reporting.0.borrow().sent, None);
    reporting.clicks((3.0, 4.0), 7);
    let report = reporting.take();
    assert_eq!(report.sent, Some(Sent::Click((3.0, 4.0))));
    assert_eq!(report.hit, Some(7));

    let reporting = Reporting::default();
    reporting.element("press", &live("AXRow"));
    assert_eq!(reporting.take().sent, Some(Sent::Navigate));
}
