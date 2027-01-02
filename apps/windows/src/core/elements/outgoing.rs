//! What the numbered elements of a display's windows hear about input.

use super::{ElementNumbers, ElementTable};
use crate::core::WindowsCore;
use agent_screen_model::numbers::{Delivery, Sent};
use parking_lot::Mutex;
use std::sync::Arc;

impl ElementTable {
    /// The numbers of a window, which hear of all input to its display.
    pub(in crate::core) fn entry_mut(&mut self, display_id: u64, hwnd: u64) -> &mut ElementNumbers {
        let traffic = self.traffic.entry(display_id).or_default();
        self.tables
            .entry((display_id, hwnd))
            .or_insert_with(|| ElementNumbers::on(traffic))
    }

    /// Input in one window can change another, so every window of the
    /// display hears of it. Only `hit`, the window a click landed in, can
    /// keep the text field under it.
    pub(in crate::core) fn sent(&mut self, id: u64, what: Sent, hit: Option<u64>) {
        for ((display, hwnd), numbers) in &mut self.tables {
            if *display != id {
                continue;
            }
            numbers.ids.sent(match what {
                Sent::Click(_) if hit != Some(*hwnd) => Sent::Navigate,
                what => what,
            });
        }
    }

    /// Input that does `what` is about to go out to display `id`, whose
    /// numbers are in `tables`.
    pub(in crate::core) fn outgoing(
        &mut self,
        tables: &Arc<Mutex<Self>>,
        id: u64,
        what: Sent,
        hit: Option<u64>,
    ) -> Outgoing {
        let traffic = self.traffic.entry(id).or_default();
        Outgoing {
            tables: tables.clone(),
            display: id,
            what: Some(what),
            hit,
            _delivery: (what != Sent::Scroll).then(|| traffic.begin()),
        }
    }
}

/// Input on its way to a display. While it lasts, no number vouches for the
/// view it may leave. Once dropped it counts as sent, since it may have
/// reached the app even where its call failed. Drop it unlocked.
#[must_use]
pub(in crate::core) struct Outgoing {
    tables: Arc<Mutex<ElementTable>>,
    display: u64,
    what: Option<Sent>,
    hit: Option<u64>,
    /// Over only after `drop` counted the input.
    _delivery: Option<Delivery>,
}

impl Outgoing {
    /// Whether this holds an active display-wide navigating delivery.
    pub(super) const fn is_navigating(&self) -> bool {
        self._delivery.is_some()
    }

    /// Nothing went out.
    pub(in crate::core) fn withdraw(mut self) {
        self.what = None;
    }

    /// End the delivery unlocked: count the input if `sent`, or withdraw it otherwise.
    pub(in crate::core) fn finalize(self, sent: bool) {
        if !sent {
            self.withdraw();
        }
    }
}

impl Drop for Outgoing {
    fn drop(&mut self) {
        if let Some(what) = self.what {
            self.tables.lock().sent(self.display, what, self.hit);
        }
    }
}

impl WindowsCore {
    /// Take before `what` goes out to `display`, and keep until it has.
    pub(in crate::core) fn outgoing(&self, display: u64, what: Sent, hit: Option<u64>) -> Outgoing {
        self.elements
            .lock()
            .outgoing(&self.elements, display, what, hit)
    }
}
