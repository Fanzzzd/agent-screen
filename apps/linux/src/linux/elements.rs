//! What the numbered elements of each window on a display hear about input.

use super::AtspiRef;
use agent_screen_model::numbers::{Delivery, Numbers, Sent, Traffic};
use parking_lot::{Mutex, MutexGuard};
use std::collections::HashMap;
use std::sync::Arc;

type Tables = HashMap<i64, Numbers<AtspiRef>>;

/// One display's numbered elements, by window, and the input on its way there.
#[derive(Clone, Default)]
pub(crate) struct Elements {
    tables: Arc<Mutex<Tables>>,
    traffic: Traffic,
}

impl Elements {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Tables> {
        self.tables.lock()
    }

    /// The numbers of `window`, which hear of all input to the display.
    pub(crate) fn numbers<R>(
        &self,
        window: i64,
        with: impl FnOnce(&mut Numbers<AtspiRef>) -> R,
    ) -> R {
        with(
            self.lock()
                .entry(window)
                .or_insert_with(|| Numbers::on(&self.traffic)),
        )
    }

    /// Input in one window can change another, so every window hears of it.
    /// Only `hit`, the window a click landed in, can keep the text field
    /// under it.
    pub(crate) fn sent(&self, what: Sent, hit: Option<i64>) {
        for (window, numbers) in &mut *self.lock() {
            numbers.sent(match what {
                Sent::Click(_) if hit != Some(*window) => Sent::Navigate,
                what => what,
            });
        }
    }

    /// Input that does `what` is about to go out.
    pub(crate) fn outgoing(&self, what: Sent, hit: Option<i64>) -> Outgoing {
        Outgoing {
            elements: self.clone(),
            what: Some(what),
            hit,
            _delivery: (what != Sent::Scroll).then(|| self.traffic.begin()),
        }
    }
}

/// Input on its way to a display. While it lasts, no number vouches for the
/// view it may leave. Once dropped it counts as sent, since it may have
/// reached the app even where its call failed. Drop it unlocked.
#[must_use]
pub(crate) struct Outgoing {
    elements: Elements,
    what: Option<Sent>,
    hit: Option<i64>,
    /// Over only after `drop` counted the input.
    _delivery: Option<Delivery>,
}

impl Outgoing {
    /// Nothing went out.
    pub(crate) fn withdraw(mut self) {
        self.what = None;
    }
}

impl Drop for Outgoing {
    fn drop(&mut self) {
        if let Some(what) = self.what {
            self.elements.sent(what, self.hit);
        }
    }
}
