//! A `place_window` call waiting in line for another session's window
//! (ADR 0030): when it stops waiting, and when it may drop a window it
//! no longer finds on screen.

use super::{DisplayId, Turns, WindowId};

/// How long past its `timeout_seconds` a call waits for a move to its
/// display that already started. A normal delivery confirms in about
/// 1.5 s (six checks 250 ms apart) and up to a few seconds when the app
/// or AeroSpace moves the window back; past this the mover is stuck.
pub const DELIVERY_GRACE_MS: u64 = 10_000;

/// What a call waiting in line for a window does at a given moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// A newer call by the same display replaced this one.
    Replaced,
    /// The window is on the caller's display, with no move running.
    Arrived,
    /// Wait on: the timeout has not passed, or the window is moving to the
    /// caller's display and the grace has not run out.
    Keep,
    /// The timeout passed while the caller was still in line, including
    /// while the window moved to another display: `window_pending`.
    Pending,
    /// The window started moving to the caller's display but has not
    /// arrived [`DELIVERY_GRACE_MS`] past the timeout.
    Stuck,
}

/// What a window lookup started with: the turn slot and how many moves had
/// started, so a result read after the lookup counts only for that state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    slot_id: u64,
    moves: u64,
}

impl Turns {
    /// The call with `token` by display `waiter` for `window` waits in line
    /// until `until_ms`: after that the mover starts no move to it, so the
    /// timeout holds even while the call is busy looking the window up.
    pub fn set_call_until(
        &mut self,
        window: WindowId,
        waiter: DisplayId,
        token: u64,
        until_ms: u64,
    ) {
        if let Some(w) = self.slots.get_mut(&window).and_then(|s| {
            s.waiters
                .iter_mut()
                .find(|w| w.display == waiter && w.call_token == token)
        }) {
            w.until_ms = Some(until_ms);
        }
    }
}

impl Turns {
    /// Display `waiter`'s call `token` for `window`, whose queue timeout is
    /// `deadline_ms`, at `now_ms`. The timeout limits the wait in line
    /// only: once the window moves to `waiter`, the call waits for the
    /// outcome, up to [`DELIVERY_GRACE_MS`] past the timeout.
    pub fn wait_verdict(
        &self,
        window: WindowId,
        waiter: DisplayId,
        token: u64,
        now_ms: u64,
        deadline_ms: u64,
    ) -> Wait {
        let slot = self.slot(window);
        if let Some(s) = slot {
            if s.waiters
                .iter()
                .any(|w| w.display == waiter && w.call_token != token)
            {
                return Wait::Replaced;
            }
            if s.holder == waiter && !s.moving {
                return match s.arrived_call {
                    Some(call) if call != token => Wait::Replaced,
                    _ => Wait::Arrived,
                };
            }
        }
        if now_ms < deadline_ms {
            return Wait::Keep;
        }
        // Only a move that started while this call still waited in line
        // earns the grace; an automatic return to an expired call does not.
        let moving_to_us = slot.is_some_and(|s| {
            s.moving && s.moving_to == Some(waiter) && s.moving_call == Some(token)
        });
        if !moving_to_us {
            Wait::Pending
        } else if now_ms < deadline_ms.saturating_add(DELIVERY_GRACE_MS) {
            Wait::Keep
        } else {
            Wait::Stuck
        }
    }

    /// The call token of `waiter`'s `place_window` call for `window`, while
    /// that call still waits in line at `now_ms`: the call a move to
    /// `waiter` starting now answers, also when the move takes a visiting
    /// window back to it.
    pub fn waiting_call(&self, window: WindowId, waiter: DisplayId, now_ms: u64) -> Option<u64> {
        self.slot(window)?
            .waiters
            .iter()
            .find(|w| w.display == waiter && w.calling(now_ms))
            .map(|w| w.call_token)
    }

    /// A lookup of whether `window` is still on screen may start: `None`
    /// while it moves, since a window between displays can read as gone.
    pub fn look_start(&self, window: WindowId) -> Option<Look> {
        let slot = self.slot(window).filter(|s| !s.moving)?;
        Some(Look {
            slot_id: slot.slot_id,
            moves: slot.moves,
        })
    }

    /// A lookup started with `look` did not find `window`: forget its turn
    /// only if it is the same slot, no move runs, and no move of this window
    /// started since the lookup began. Otherwise the result is stale and the slot stays,
    /// so a mover's rollback still finds its own move.
    pub fn forget_unseen(&mut self, window: WindowId, look: Look) -> bool {
        let still = self
            .slot(window)
            .is_some_and(|s| s.slot_id == look.slot_id && !s.moving && s.moves == look.moves);
        if still {
            self.forget(window);
        }
        still
    }
}
