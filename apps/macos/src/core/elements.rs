//! What the numbered elements of each window hear about input and moves.

use super::Core;
use crate::loan::Report;
use crate::mac::ax;
use crate::model::{DisplayId, WindowId};
use crate::numbers::{Delivery, Numbers, Sent, Traffic};
use agent_screen_model::input_queue::Plan;
use rustc_hash::FxHashMap;
use std::hash::Hash;

type Windows<E> = FxHashMap<(DisplayId, WindowId), Numbers<E>>;

impl Core {
    pub(crate) fn numbers(&mut self, id: DisplayId, window: WindowId) -> &mut Numbers<ax::Element> {
        let traffic = self.traffic.entry(id).or_default();
        self.elements
            .entry((id, window))
            .or_insert_with(|| Numbers::on(traffic))
    }

    /// Input that may show another view is about to go out to display `id`.
    /// Until the delivery is dropped, after `note_sent`, no number read on
    /// the display vouches for its view.
    pub(crate) fn navigating(&mut self, id: DisplayId) -> Delivery {
        self.traffic(id).begin()
    }

    /// As [`Self::navigating`], for a loan that runs `plan`. One on a named
    /// element always holds a delivery, which its element allows for.
    pub(crate) fn navigating_loan(&mut self, id: DisplayId, plan: &Plan) -> Option<Delivery> {
        let navigates = !matches!(plan.sent(), None | Some(Sent::Scroll));
        (navigates || plan.on_element()).then(|| self.navigating(id))
    }

    pub(crate) fn traffic(&mut self, id: DisplayId) -> Traffic {
        self.traffic.entry(id).or_default().clone()
    }

    /// Input went out to display `id`, or may have. `hit` is the window a
    /// click landed in.
    pub(crate) fn note_sent(&mut self, id: DisplayId, what: Sent, hit: Option<WindowId>) {
        note_sent(&mut self.elements, id, what, hit);
        self.last_popup.input_sent(id);
    }

    /// A loan is over, and `sent` says whether any input went out.
    pub(crate) fn loan_reported(&mut self, id: DisplayId, report: Report, sent: bool) {
        if let Some(what) = report.sent.filter(|_| sent) {
            self.note_sent(id, what, report.hit);
        }
        if let Some((window, after)) = report.edited {
            self.numbers(id, window).edited(&after);
        }
        if let Some((grant, popup)) = self.input_queue.queue.grant().zip(report.popup) {
            self.last_popup.opened(grant.id, popup);
        }
    }

    /// `window` left display `id`, where the agent's numbers were read.
    pub(crate) fn window_left(&mut self, id: DisplayId, window: WindowId) {
        window_left(&mut self.elements, id, window);
    }
}

/// Input in one window can change another, as a pick in a list fills a
/// detail window, so every window of the display hears of it. Only the
/// window a click landed in can keep the text field under it.
fn note_sent<E: Hash + Eq + Clone>(
    windows: &mut Windows<E>,
    id: DisplayId,
    what: Sent,
    hit: Option<WindowId>,
) {
    for ((display, window), numbers) in windows {
        if *display != id {
            continue;
        }
        numbers.sent(match what {
            Sent::Click(_) if hit != Some(*window) => Sent::Navigate,
            what => what,
        });
    }
}

fn window_left<E: Hash + Eq + Clone>(windows: &mut Windows<E>, id: DisplayId, window: WindowId) {
    if let Some(numbers) = windows.get_mut(&(id, window)) {
        numbers.left();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Rect;
    use crate::numbers::{Face, Stale};

    fn field() -> Face {
        Face::new("AXTextArea", None, None, None)
    }

    /// Windows 1 and 2 of display 7 and window 1 of display 8, each with one
    /// text field at the same place.
    fn read() -> Windows<&'static str> {
        let mut windows = Windows::default();
        for key in [(7, 1), (7, 2), (8, 1)] {
            let numbers: &mut Numbers<&str> = windows.entry(key).or_default();
            let at = numbers.epoch();
            assert_eq!(numbers.renumber(vec!["field"]), [0]);
            let frame = Rect::new(0.0, 0.0, 100.0, 100.0);
            numbers.saw(&[(0, field(), Some(frame))], Some("A chat"), at);
        }
        windows
    }

    fn check(windows: &mut Windows<&str>, key: (DisplayId, WindowId)) -> Result<(), Stale> {
        windows
            .get_mut(&key)
            .unwrap()
            .check(0, &field(), Some("A chat"))
    }

    #[test]
    fn navigation_reaches_every_window_of_its_display_only() {
        let mut windows = read();
        note_sent(&mut windows, 7, Sent::Navigate, None);
        assert_eq!(check(&mut windows, (7, 1)), Err(Stale::Input));
        assert_eq!(check(&mut windows, (7, 2)), Err(Stale::Input));
        assert_eq!(check(&mut windows, (8, 1)), Ok(()));
    }

    #[test]
    fn a_click_keeps_the_field_it_landed_in_and_no_other_windows() {
        let mut windows = read();
        note_sent(&mut windows, 7, Sent::Click((50.0, 50.0)), Some(1));
        assert_eq!(check(&mut windows, (7, 1)), Ok(()));
        assert_eq!(check(&mut windows, (7, 2)), Err(Stale::Input));
    }

    #[test]
    fn a_click_in_an_unread_window_keeps_no_field() {
        for hit in [Some(3), None] {
            let mut windows = read();
            note_sent(&mut windows, 7, Sent::Click((50.0, 50.0)), hit);
            assert_eq!(check(&mut windows, (7, 1)), Err(Stale::Input));
        }
    }

    #[test]
    fn a_window_that_left_loses_its_own_numbers_only() {
        let mut windows = read();
        window_left(&mut windows, 7, 1);
        window_left(&mut windows, 9, 1);
        assert_eq!(check(&mut windows, (7, 1)), Err(Stale::View));
        assert_eq!(check(&mut windows, (7, 2)), Ok(()));
        assert_eq!(windows.len(), 3);
    }
}
