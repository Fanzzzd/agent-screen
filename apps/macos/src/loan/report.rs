//! What a loan did to the view the agent read, for its element numbers.

use super::{Held, OpenedPopup};
use crate::mac::ax;
use crate::mac::real_input::Outcome;
use crate::model::{WindowId, WindowTarget};
use crate::numbers::{self, Live, Sent, Stamp};
use agent_screen_model::input_queue::Plan;
use std::cell::RefCell;

#[derive(Clone, Debug, Default)]
pub(crate) struct Report {
    /// What it sends once any of it goes out.
    pub sent: Option<Sent>,
    /// The window its click landed in.
    pub hit: Option<WindowId>,
    /// The window whose element it edited, with what the edit left there.
    pub edited: Option<(WindowId, Stamp)>,
    /// The records its input rested on.
    held: Held,
    /// The pop-up its click opened.
    pub popup: Option<OpenedPopup>,
}

impl Report {
    /// Before the loan runs. It presses in the request's own window or not
    /// at all, but a click on the user's screen in whatever is there then
    /// ([`Reporting::lands`]).
    pub(super) fn of(plan: &Plan, held: &Held) -> Self {
        let hit = match plan {
            Plan::Click(click) => Some(click.menu.map_or(click.target, |(menu, _)| menu).window_id),
            Plan::Direct(_) | Plan::Drag(_) | Plan::MenuItem(_) => None,
        };
        Self {
            sent: plan.sent(),
            hit,
            edited: None,
            held: held.clone(),
            popup: None,
        }
    }
}

/// A report as the loan's own thread fills it in.
#[derive(Default)]
pub(crate) struct Reporting(RefCell<Report>);

impl Reporting {
    pub(super) fn begin(&self, plan: &Plan, held: &Held) {
        self.0.replace(Report::of(plan, held));
    }

    /// The loan's click opened app `pid`'s pop-up `window_id`.
    pub(crate) fn opened(&self, pid: i32, window_id: WindowId) {
        let mut report = self.0.borrow_mut();
        let opener = std::mem::take(&mut report.held);
        let window = WindowTarget { pid, window_id };
        report.popup = Some(OpenedPopup { window, opener });
    }

    /// An element's action is about to go out through accessibility.
    pub(super) fn element(&self, action: &str, live: &Live) {
        self.0.borrow_mut().sent = Sent::of_action(action, &live.face, None);
    }

    /// A click is about to press in `window`, which it may close.
    pub(super) fn lands(&self, window: Option<WindowId>) {
        self.0.borrow_mut().hit = window;
    }

    /// A click stands in for an element's action.
    pub(super) fn clicks(&self, at: (f64, f64), window: WindowId) {
        let mut report = self.0.borrow_mut();
        report.sent = Some(Sent::Click(at));
        report.hit = Some(window);
    }

    /// An element's action is just over, and `after` asks the app what it
    /// left. An edit the app didn't confirm may run later or never, so a
    /// title that changed can be another view's.
    pub(super) fn finish(
        &self,
        action: &str,
        window: WindowTarget,
        outcome: &Outcome,
        after: impl FnOnce() -> ax::Named,
    ) {
        if numbers::edits(action) && matches!(outcome, Outcome::Done) {
            self.0.borrow_mut().edited = Some((window.window_id, after().stamp().clone()));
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

#[test]
fn only_an_edit_the_app_confirmed_adopts_the_windows_title() {
    let edited = |action, outcome| {
        let window = WindowTarget {
            pid: 0,
            window_id: 7,
        };
        let reporting = Reporting::default();
        let after = || ax::chat_field(&numbers::Traffic::default()).1;
        reporting.finish(action, window, &outcome, after);
        reporting.take().edited.map(|(window, _)| window)
    };
    assert_eq!(edited("set_value", Outcome::Done), Some(7));
    assert_eq!(edited("set_value", Outcome::Stopped("unsure")), None);
    assert_eq!(edited("set_value", Outcome::Refused("not settable")), None);
    assert_eq!(edited("press", Outcome::Done), None);
}

#[test]
fn a_direct_click_is_reported_in_the_window_it_pressed() {
    let reporting = Reporting::default();
    reporting.lands(Some(7));
    // The window that hid under it a moment before the press.
    reporting.lands(Some(8));
    assert_eq!(reporting.take().hit, Some(8));
}
