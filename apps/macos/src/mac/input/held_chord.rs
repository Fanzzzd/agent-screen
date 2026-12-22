//! A chord an agent keeps down (`hold_key`), and the release it owes.

use super::focus::KeyDelivery;
use super::forwarder::Forwarder;
use super::stamping::post_now;
use super::worker::Worker;
use crate::mac::app_turn;
use crate::model::WindowTarget;
use agent_screen_model::app_turn::What;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGEvent;
use std::time::Instant;

/// A key that is down in process `pid`. Its release is built before the press,
/// and the turns at `pid` and its host app stay with it, so the release can
/// neither fail to build nor be refused a turn.
pub(super) struct HeldKey {
    id: u64,
    pid: i32,
    up: CFRetained<CGEvent>,
    turns: Vec<app_turn::Held>,
}

impl Worker {
    /// Run `press`, the key-down, in the turns at `target` and `host`, and
    /// keep both until [`Self::release_key`] when it went out.
    fn hold_key(
        &mut self,
        (target, host): (WindowTarget, WindowTarget),
        up: CFRetained<CGEvent>,
        stopped: &dyn Fn() -> bool,
        press: impl FnOnce(&mut Self) -> KeyDelivery,
    ) -> Result<u64, KeyDelivery> {
        let pids = [host.pid, target.pid];
        if !app_turn::take_all_while(&pids, What::Keys, || !stopped()) {
            return Err(if stopped() {
                KeyDelivery::Stopped
            } else {
                KeyDelivery::Busy
            });
        }
        match press(self) {
            KeyDelivery::Sent => {}
            refused => return Err(refused),
        }
        self.last_held += 1;
        let id = self.last_held;
        self.held_keys.push(HeldKey {
            id,
            pid: target.pid,
            up,
            turns: app_turn::keep(&pids),
        });
        Ok(id)
    }

    /// Let go of held key `id` where it was pressed, even if keys go
    /// elsewhere now or its window left the display. False when it isn't down.
    fn release_key(&mut self, id: u64) -> bool {
        self.release_key_with(id, |up, pid| post_now(up, pid, true))
    }

    pub(super) fn release_key_with(&mut self, id: u64, post: impl FnOnce(&CGEvent, i32)) -> bool {
        let Some(at) = self.held_keys.iter().position(|k| k.id == id) else {
            return false;
        };
        let HeldKey { pid, up, turns, .. } = self.held_keys.swap_remove(at);
        post(&up, pid);
        self.last_key = Some(Instant::now());
        // Only now may another display's input reach either process.
        drop(turns);
        true
    }
}

/// A chord that is down. [`Self::release`] lets it go; dropped, as when the
/// call that held it ends early, it lets go on its own.
#[must_use = "dropping it releases the chord at once"]
pub(crate) struct HeldChord {
    forwarder: Forwarder,
    pub(super) id: Option<u64>,
}

impl HeldChord {
    /// Release the chord. False when the display's input thread is gone, so
    /// the release never went out.
    pub(crate) async fn release(mut self) -> bool {
        let Some(id) = self.id.take() else {
            return false;
        };
        let released = self.forwarder.run(move |w| w.release_key(id)).await;
        released.unwrap_or(false)
    }
}

impl Drop for HeldChord {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.forwarder.send(move |w| {
                w.release_key(id);
            });
        }
    }
}

impl Forwarder {
    /// On this display's input thread, `press` a chord in `target`, hosted by
    /// `host`, and hold it: both turns outlast the job.
    pub(super) fn hold_pressed(
        &self,
        w: &mut Worker,
        keys_to: (WindowTarget, WindowTarget),
        up: CFRetained<CGEvent>,
        stopped: &dyn Fn() -> bool,
        press: impl FnOnce(&mut Worker) -> KeyDelivery,
    ) -> Result<HeldChord, KeyDelivery> {
        let id = w.hold_key(keys_to, up, stopped, press)?;
        Ok(HeldChord {
            forwarder: self.clone(),
            id: Some(id),
        })
    }
}
