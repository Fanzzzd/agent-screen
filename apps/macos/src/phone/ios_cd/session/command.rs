//! What callers ask a session for, and the cloneable handle that asks.
//!
//! Each request is a [`SessionCmd`] carrying a oneshot reply; the handle
//! sends it with [`CdSessionHandle::request`] and awaits the answer, so a
//! new request is one enum variant, not another send/await wrapper.

use super::super::secure::SecureOverlay;
use super::super::video::FrameCallback;
use super::telemetry::SharedTelemetry;
use super::{ChangedCallback, SessionState, actor};
use agent_screen_model::ios_coredevice::UsbChange;
use agent_screen_model::phone::PhoneKey;
use agent_screen_model::touch_scroll::WheelEvent;
use serde_json::Value;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::{Notify, mpsc, oneshot};

/// Where a request's answer goes.
pub(super) type Reply<T> = oneshot::Sender<Result<T, String>>;

/// One input to the phone's HID clients: an agent's whole gesture, or a
/// live Viewer pointer event.
#[derive(Clone, Debug)]
pub(crate) enum HidAction {
    Down((f64, f64), (u32, u32)),
    Move((f64, f64), (u32, u32)),
    Up((f64, f64), (u32, u32)),
    Wheel(WheelEvent),
    Tap((f64, f64), (u32, u32)),
    DoubleTap((f64, f64), (u32, u32)),
    LongPress((f64, f64), (u32, u32), u64),
    Drag((f64, f64), (f64, f64), (u32, u32), u64),
    Key(PhoneKey, (u32, u32)),
}

impl HidAction {
    /// A whole gesture an agent sent, safe to send again on a fresh tunnel.
    /// Live Viewer pointer events are not: the user's hand has moved on.
    pub(super) fn retryable(&self) -> bool {
        !matches!(
            self,
            Self::Down(..) | Self::Move(..) | Self::Up(..) | Self::Wheel(..)
        )
    }
}

pub(super) enum SessionCmd {
    Prepare {
        reply: Reply<()>,
    },
    SetViewerHeld {
        held: bool,
        frame_cb: Option<FrameCallback>,
        reply: Reply<()>,
    },
    Hid {
        action: HidAction,
        reply: Reply<()>,
    },
    TypeText {
        text: String,
        reply: Reply<()>,
    },
    CapturePng {
        reply: Reply<Vec<u8>>,
    },
    Release {
        reply: Reply<()>,
    },
    /// Discovery saw the phone's USB attachment change: unplugged
    /// (`present` false) or plugged back in under a new usbmuxd id.
    UsbChanged {
        present: bool,
    },
    Shutdown {
        reply: Reply<()>,
    },
}

/// The latest Viewer pointer move not yet sent: a newer move replaces an
/// older one, so fast mouse moves never back up the actor's queue.
#[derive(Default)]
pub(super) struct PendingMove {
    slot: Mutex<Option<HidAction>>,
    notify: Notify,
}

impl PendingMove {
    fn put(&self, pt: (f64, f64), size: (u32, u32)) {
        *self.slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(HidAction::Move(pt, size));
        self.notify.notify_one();
    }

    /// The waiting move as a HID action, leaving none.
    pub(super) fn take(&self) -> Option<HidAction> {
        self.slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    pub(super) fn clear(&self) {
        *self.slot.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    pub(super) async fn notified(&self) {
        self.notify.notified().await;
    }
}

/// Cloneable handle to one per-UDID `CdSession` actor running on [`super::rt`].
#[derive(Clone)]
pub(crate) struct CdSessionHandle {
    pub(super) udid: String,
    tx: mpsc::Sender<SessionCmd>,
    pending_move: Arc<PendingMove>,
    telemetry: SharedTelemetry,
}

impl CdSessionHandle {
    pub(super) fn spawn(udid: String) -> Self {
        let (tx, rx) = mpsc::channel(64);
        let pending_move = Arc::new(PendingMove::default());
        let telemetry = SharedTelemetry::new(&udid);
        actor::spawn(&udid, rx, pending_move.clone(), telemetry.clone());
        Self {
            udid,
            tx,
            pending_move,
            telemetry,
        }
    }

    /// Send the command `make` builds and await its reply.
    async fn request<T>(&self, make: impl FnOnce(Reply<T>) -> SessionCmd) -> Result<T, String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(make(reply))
            .await
            .map_err(|_| format!("CoreDevice session {} stopped", self.udid))?;
        rx.await
            .map_err(|_| format!("CoreDevice session {} dropped reply", self.udid))?
    }

    pub(crate) async fn prepare(&self) -> Result<(), String> {
        self.request(|reply| SessionCmd::Prepare { reply }).await
    }

    pub(crate) async fn set_viewer_held(
        &self,
        held: bool,
        frame_cb: Option<FrameCallback>,
    ) -> Result<(), String> {
        self.request(|reply| SessionCmd::SetViewerHeld {
            held,
            frame_cb,
            reply,
        })
        .await
    }

    /// Run an agent's gesture, reconnecting once if the tunnel died.
    pub(crate) async fn act(&self, action: HidAction) -> Result<(), String> {
        self.request(|reply| SessionCmd::Hid { action, reply })
            .await
    }

    /// Queue a live Viewer pointer event without waiting (Viewer UI thread).
    /// Pointer moves go through [`Self::enqueue_pointer_move`] instead.
    pub(crate) fn send_live(&self, action: HidAction) -> Result<(), String> {
        let (reply, _rx) = oneshot::channel();
        self.tx
            .try_send(SessionCmd::Hid { action, reply })
            .map_err(|e| format!("CoreDevice session {} live input failed: {e}", self.udid))
    }

    /// Non-blocking coalesced pointer-move enqueue: overwrites any older unconsumed move
    /// so high-frequency Viewer mouse moves never back up the actor queue.
    pub(crate) fn enqueue_pointer_move(&self, pt: (f64, f64), size: (u32, u32)) {
        self.pending_move.put(pt, size);
    }

    pub(crate) async fn type_text(&self, text: String) -> Result<(), String> {
        self.request(|reply| SessionCmd::TypeText { text, reply })
            .await
    }

    /// Capture a standalone PNG screenshot via `ScreenCaptureServiceClient` without taking a lease.
    pub(crate) async fn capture_png(&self) -> Result<Vec<u8>, String> {
        self.request(|reply| SessionCmd::CapturePng { reply }).await
    }

    pub(crate) async fn release(&self) {
        if let Err(err) = self.request(|reply| SessionCmd::Release { reply }).await {
            log::debug!("ios_cd {}: release not finished: {err}", self.udid);
        }
    }

    pub(super) async fn shutdown(&self) {
        if let Err(err) = self.request(|reply| SessionCmd::Shutdown { reply }).await {
            log::debug!("ios_cd {}: shutdown not finished: {err}", self.udid);
        }
    }

    /// Tell the session what discovery saw of its phone on USB.
    pub(super) fn observe_usb(&self, seen: Option<u32>) {
        let Some(change) = self.telemetry.usb_change(seen) else {
            return;
        };
        let present = change == UsbChange::Replugged;
        if let Err(err) = self.tx.try_send(SessionCmd::UsbChanged { present }) {
            log::debug!("ios_cd {}: USB change not delivered: {err}", self.udid);
        }
    }

    pub(crate) fn state(&self) -> SessionState {
        self.telemetry.state()
    }

    pub(crate) fn set_changed_callback(&self, cb: Option<ChangedCallback>) {
        self.telemetry.set_changed(cb);
    }

    /// Clear a `Failed` state back to `Idle` so the next `prepare()` starts over.
    pub(crate) fn clear_failure(&self) {
        if matches!(self.telemetry.state(), SessionState::Failed(_)) {
            self.telemetry.set_state(SessionState::Idle);
        }
    }

    /// Snapshot of `debugPhones.coredevice[udid]` fields (Fable §3c).
    pub(crate) fn debug_state(&self) -> Value {
        self.telemetry.debug_json()
    }

    /// Current picture size: decoded stream dimensions when a lease is on,
    /// otherwise the last known or default iPhone portrait size.
    pub(crate) fn known_dims(&self) -> Option<(u32, u32)> {
        self.telemetry.known_dims()
    }

    pub(crate) fn current_dims(&self) -> (u32, u32) {
        self.telemetry.current_dims()
    }

    /// What the stream leaves out while the phone is locked, if anything.
    pub(crate) fn secure_overlay(&self) -> Option<Arc<SecureOverlay>> {
        self.telemetry.secure()
    }

    /// Whether the phone refuses its stream because its microphone or
    /// camera is in use.
    pub(crate) fn media_busy(&self) -> bool {
        self.telemetry.media_busy()
    }

    /// True while a first-time DDI download is part of the current preparation run.
    pub(crate) fn is_first_download(&self) -> bool {
        self.telemetry.is_first_download()
    }

    /// Total HEVC frames decoded during the current media lease.
    pub(crate) fn frames_decoded(&self) -> u64 {
        self.telemetry.frames_decoded()
    }
}

/// Answer a request; the caller may have stopped waiting.
pub(super) fn send_reply<T>(tx: Reply<T>, val: Result<T, String>) {
    if tx.send(val).is_err() {
        log::debug!("ios_cd: session command caller dropped before receiving reply");
    }
}
