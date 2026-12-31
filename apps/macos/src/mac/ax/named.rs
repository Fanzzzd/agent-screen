//! An element an agent named by its number, with what the agent saw there.

use super::{Belongs, Element, Sendable, belongs, frame, says};
use crate::model::WindowTarget;
use crate::numbers::{Live, Stale, Stamp};

/// Holds the stamp the action was asked with, so whatever the action waits
/// for, and whatever the agent reads meanwhile, it runs only on what the
/// agent saw.
pub(crate) struct Named {
    number: usize,
    element: Sendable,
    window: WindowTarget,
    stamp: Stamp,
}

impl Clone for Named {
    fn clone(&self) -> Self {
        Self {
            number: self.number,
            element: Sendable(self.element.get().clone()),
            window: self.window,
            stamp: self.stamp.clone(),
        }
    }
}

/// Why an element can't take the action asked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unfit {
    Stale(Stale),
    /// It left its window.
    Gone,
    /// It left the point a click was asked at.
    Moved,
    /// The app didn't answer in time.
    Unanswered,
}

impl Named {
    pub(crate) fn new(number: usize, element: Element, window: WindowTarget, stamp: Stamp) -> Self {
        Self {
            number,
            element: Sendable(element),
            window,
            stamp,
        }
    }

    pub(crate) fn number(&self) -> usize {
        self.number
    }

    pub(crate) fn element(&self) -> &Element {
        self.element.get()
    }

    pub(crate) fn window(&self) -> WindowTarget {
        self.window
    }

    pub(crate) fn stamp(&self) -> &Stamp {
        &self.stamp
    }

    /// For the loan that runs its action, within a delivery of its own.
    pub(crate) fn delivering(self) -> Self {
        Self {
            stamp: self.stamp.delivering(),
            ..self
        }
    }

    /// The element once the app took its action's own edit, for what is left
    /// of the action. Asks the app, right after the edit.
    pub(crate) fn edited(&self) -> Self {
        self.edited_in(&belongs(self.element(), self.window, true))
    }

    pub(crate) fn edited_in(&self, found: &Belongs) -> Self {
        let named = self.clone();
        let Belongs::Here(live) = found else {
            return named;
        };
        Self {
            stamp: named.stamp.edited(live),
            ..named
        }
    }

    /// How the element looks now, if it still is what the agent saw, and
    /// is still at `at` for a click there. Asks the app, so it belongs off
    /// the main thread, right before the input goes out.
    pub(crate) fn look(&self, at: Option<(f64, f64)>) -> Result<Live, Unfit> {
        if let Some(at) = at
            && !frame(self.element()).is_some_and(|f| f.contains(at))
        {
            // An element that left its window has no frame either.
            self.judge(belongs(self.element(), self.window, true))?;
            return Err(Unfit::Moved);
        }
        // The name first: the window's title, read last, then vouches for the
        // view the name was read in.
        let says = self.says();
        let live = self.judge(belongs(self.element(), self.window, true))?;
        says.then_some(live).ok_or(Unfit::Stale(Stale::Face))
    }

    /// Whether it still has the name it was asked for by. Asks the app.
    pub(crate) fn says(&self) -> bool {
        let said = self.stamp.said();
        said.is_none_or(|name| says(self.element(), self.window, name))
    }

    /// The stamp is read after the app answered, so it knows of all input
    /// that went out while the app was asked.
    pub(crate) fn judge(&self, found: Belongs) -> Result<Live, Unfit> {
        match found {
            Belongs::Here(live) => {
                self.stamp.check(&live).map_err(Unfit::Stale)?;
                Ok(live)
            }
            Belongs::Gone => Err(Unfit::Gone),
            Belongs::Unanswered => Err(Unfit::Unanswered),
        }
    }
}

/// A named text area of a window titled "Alice", and its numbers. The
/// handle is this process's own application element, which asks no app.
#[cfg(test)]
pub(crate) fn chat_field(
    traffic: &crate::numbers::Traffic,
) -> (crate::numbers::Numbers<&'static str>, Named) {
    use crate::numbers::{Face, Numbers};
    let mut numbers = Numbers::on(traffic);
    let number = numbers.renumber(vec!["message"])[0];
    let face = Face::new("AXTextArea", None, Some("Message"), None);
    numbers.saw(&[(number, face, None)], Some("Alice"), numbers.epoch());
    let stamp = numbers.stamp(number).expect("just seen").clone();
    let pid = std::process::id().cast_signed();
    let window = WindowTarget { pid, window_id: 1 };
    let named = Named::new(number, super::application(pid), window, stamp);
    (numbers, named)
}

/// What the app answers of [`chat_field`] while its view looks the same.
#[cfg(test)]
pub(crate) fn chat_field_here() -> Belongs {
    Belongs::Here(Live {
        face: crate::numbers::Face::new("AXTextArea", None, Some("Message"), None),
        title: Some("Alice".into()),
    })
}

#[test]
fn a_read_after_navigation_does_not_vouch_for_a_waiting_action() {
    use crate::numbers::{Face, Sent, Traffic};
    let (mut numbers, asked) = chat_field(&Traffic::default());
    assert!(asked.judge(chat_field_here()).is_ok());
    numbers.sent(Sent::Navigate);
    let face = Face::new("AXTextArea", None, Some("Message"), None);
    let now = numbers.epoch();
    numbers.saw(&[(asked.number(), face, None)], Some("Alice"), now);
    let stale = Err(Unfit::Stale(Stale::Input));
    assert_eq!(asked.judge(chat_field_here()), stale);
    assert_eq!(asked.judge(Belongs::Gone), Err(Unfit::Gone));
    assert_eq!(asked.judge(Belongs::Unanswered), Err(Unfit::Unanswered));
}
