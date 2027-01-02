//! Whether any event of an input action reached Windows before it failed.

#[cfg(any(windows, test))]
use super::windows::WindowError;
use parking_lot::Mutex;
use std::sync::Arc;

/// Whether the action's first event is out, which being allowed to send it does not mean. Clones
/// report the same action, for the threads that send its input.
#[derive(Clone, Default)]
pub struct Began(Arc<Mutex<Progress>>);

#[derive(Default)]
struct Progress {
    sent: usize,
    closed: bool,
}

impl Began {
    #[cfg(any(windows, test))]
    pub(super) fn set(&self) {
        self.0.lock().sent += 1;
    }

    pub(crate) fn get(&self) -> bool {
        self.0.lock().sent > 0
    }

    pub(crate) fn sent(&self) -> usize {
        self.0.lock().sent
    }

    /// Send an event of the action to `window` with `send`, which must not wait. It counts only
    /// once `send` worked. An action that was closed first sends nothing.
    #[cfg(any(windows, test))]
    pub(crate) fn post(
        &self,
        window: u64,
        send: impl FnOnce() -> Result<(), WindowError>,
    ) -> Result<(), WindowError> {
        let mut progress = self.0.lock();
        if progress.closed && progress.sent == 0 {
            return Err(WindowError::Unresponsive(window));
        }
        send()?;
        progress.sent += 1;
        Ok(())
    }

    /// Take back one event that counted as out and then never went. Others still count.
    #[cfg(any(windows, test))]
    pub(super) fn take_back(&self) {
        let mut progress = self.0.lock();
        progress.sent = progress.sent.saturating_sub(1);
    }

    /// Nobody waits for the action any more, so it may not begin after this. Whether it had.
    pub(crate) fn close(&self) -> bool {
        let mut progress = self.0.lock();
        progress.closed = true;
        progress.sent > 0
    }
}

/// Run `send`, which tells of its first event. A failure before that is a
/// [`WindowError::NotSent`]; after it, the app may have acted on the input.
#[cfg(any(windows, test))]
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

    const LOST: WindowError = WindowError::InvalidHandle(7);

    #[test]
    fn only_a_failure_before_the_first_event_counts_as_not_sent() {
        let unsent = deliver(|_| Err(LOST)).unwrap_err();
        assert!(unsent.is_not_sent());
        assert_eq!(unsent.to_string(), LOST.to_string());

        let partial = deliver(|began| {
            began.set();
            Err(LOST)
        });
        assert!(!partial.unwrap_err().is_not_sent());
        assert!(deliver(|_| Ok(())).is_ok());
    }

    #[test]
    fn an_event_that_windows_refuses_does_not_begin_the_action() {
        let refused = deliver(|began| began.post(7, || Err(LOST)));
        assert!(refused.unwrap_err().is_not_sent());
        let later = deliver(|began| {
            began.post(7, || Ok(()))?;
            began.post(7, || Err(LOST))
        });
        assert!(!later.unwrap_err().is_not_sent());
    }

    #[test]
    fn an_action_nobody_waits_for_may_end_but_not_begin() {
        let (idle, under_way) = (Began::default(), Began::default());
        under_way.post(7, || Ok(())).unwrap();
        assert!(!idle.close());
        assert!(under_way.close());
        idle.post(7, || panic!("it went out late")).unwrap_err();
        assert!(!idle.get());
        // The button that is down still has to come up.
        under_way.post(7, || Ok(())).unwrap();
    }
}
