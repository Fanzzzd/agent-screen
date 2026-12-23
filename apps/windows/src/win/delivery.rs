//! Whether any event of an input action reached Windows before it failed.

use super::windows::WindowError;
use std::cell::Cell;

/// Set once the action's first event is out.
#[derive(Default)]
pub(super) struct Began(Cell<bool>);

impl Began {
    pub(super) fn set(&self) {
        self.0.set(true);
    }

    pub(super) fn get(&self) -> bool {
        self.0.get()
    }
}

/// Run `send`, which tells of its first event. A failure before that is a
/// [`WindowError::NotSent`]; after it, the app may have acted on the input.
pub(super) fn deliver(
    send: impl FnOnce(&Began) -> Result<(), WindowError>,
) -> Result<(), WindowError> {
    let began = Began::default();
    send(&began).map_err(|why| {
        if began.get() {
            why
        } else {
            WindowError::NotSent(Box::new(why))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_failure_before_the_first_event_counts_as_not_sent() {
        let lost = || WindowError::InvalidHandle(7);
        let unsent = deliver(|_| Err(lost())).unwrap_err();
        assert!(unsent.is_not_sent());
        assert_eq!(unsent.to_string(), lost().to_string());

        let partial = deliver(|began| {
            began.set();
            Err(lost())
        });
        assert!(!partial.unwrap_err().is_not_sent());
        assert!(deliver(|_| Ok(())).is_ok());
    }
}
