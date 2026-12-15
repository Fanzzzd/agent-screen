//! A tap's thread tells its installer once the tap is made or could not
//! be, so taps inserted at the head register in the order they are
//! installed: the one installed last runs first.

use std::sync::mpsc;

/// Dropping the sender on any setup failure also releases the installer.
pub(crate) fn wait(made: &mpsc::Receiver<()>, what: &str) {
    if made.recv().is_err() {
        tracing::warn!("{what}: the tap thread ended before it reported");
    }
}

/// The private press's tap (ADR 0014), by name in `order`.
pub(crate) const PRIVATE_PRESS: &str = "private press";

/// Viewer Passthrough's tap (ADR 0029), which must run before it.
pub(crate) const PASSTHROUGH: &str = "passthrough";

/// The taps inserted at the head of the HID chain, in the order they
/// registered: the last one registered runs first.
static ORDER: parking_lot::Mutex<Vec<&'static str>> = parking_lot::Mutex::new(Vec::new());

/// The tap `name` registered, once its thread made and enabled it.
pub(crate) fn registered(name: &'static str, ready: &mpsc::Sender<()>) {
    ORDER.lock().push(name);
    ready.send(()).ok();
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
        super::registered("test first", &std::sync::mpsc::channel().0);
        assert_eq!(super::runs_before("test second", "test first"), None);
        super::registered("test second", &std::sync::mpsc::channel().0);
        assert_eq!(super::runs_before("test second", "test first"), Some(true));
        assert_eq!(super::runs_before("test first", "test second"), Some(false));
        assert_eq!(super::runs_before("test first", "test never"), None);
    }
}
