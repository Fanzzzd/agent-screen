//! A tap's thread tells its installer once the tap is made or could not
//! be, so taps inserted at the head register in the order they are
//! installed: the one installed last runs first.

use std::sync::mpsc;

/// The tap thread's end: signals once, at the latest when dropped, as
/// when the thread returns early because the tap could not be made.
pub(crate) struct Ready(Option<mpsc::SyncSender<()>>);

impl Ready {
    pub(crate) fn signal(&mut self) {
        if let Some(tx) = self.0.take() {
            // The installer stops waiting once it gives up; nobody then needs this.
            tx.send(()).ok();
        }
    }
}

impl Drop for Ready {
    fn drop(&mut self) {
        self.signal();
    }
}

/// The installer's end.
pub(crate) struct Made(mpsc::Receiver<()>);

impl Made {
    /// Wait for the tap thread's signal. `what` names the tap in the log.
    pub(crate) fn wait(self, what: &str) {
        if self.0.recv().is_err() {
            tracing::warn!("{what}: the tap thread ended before it reported");
        }
    }
}

pub(crate) fn channel() -> (Ready, Made) {
    let (tx, rx) = mpsc::sync_channel::<()>(1);
    (Ready(Some(tx)), Made(rx))
}

/// The private press's tap (ADR 0014), by name in `order`.
pub(crate) const PRIVATE_PRESS: &str = "private press";

/// Viewer Passthrough's tap (ADR 0029), which must run before it.
pub(crate) const PASSTHROUGH: &str = "passthrough";

/// The taps inserted at the head of the HID chain, in the order they
/// registered: the last one registered runs first.
static ORDER: parking_lot::Mutex<Vec<&'static str>> = parking_lot::Mutex::new(Vec::new());

/// The tap `name` registered, once its thread made and enabled it.
pub(crate) fn registered(name: &'static str) {
    ORDER.lock().push(name);
}

/// The head taps by name, in the order they registered.
pub(crate) fn order() -> Vec<&'static str> {
    ORDER.lock().clone()
}

/// Whether tap `first` sees each event before tap `then`: both at the head
/// of the chain, `first` registered after `then`. Both must exist.
pub(crate) fn runs_before(first: &str, then: &str) -> Option<bool> {
    let order = ORDER.lock();
    let first = order.iter().rposition(|n| *n == first)?;
    Some(first > order.iter().rposition(|n| *n == then)?)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_tap_registered_last_runs_first() {
        super::registered("test first");
        assert_eq!(super::runs_before("test second", "test first"), None);
        super::registered("test second");
        assert_eq!(super::runs_before("test second", "test first"), Some(true));
        assert_eq!(super::runs_before("test first", "test second"), Some(false));
        assert_eq!(super::runs_before("test first", "test never"), None);
    }
}
