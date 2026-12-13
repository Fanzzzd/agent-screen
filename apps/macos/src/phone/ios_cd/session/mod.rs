//! Per-UDID `CoreDevice` session actor: userspace `CoreDeviceProxy` + `jktcp`
//! (`mss = 1440`) tunnel, DDI mount + fresh-tunnel RSD discovery, bounded media/HID
//! lease (auto-releasing 15 s after last agent action when no Viewer/Peek holds it),
//! coalesced pointer moves, and structured `debug_state()` telemetry.

mod actor;
mod command;
mod registry;
mod secure;
mod telemetry;
mod tunnel;

pub(crate) use command::{CdSessionHandle, HidAction};
pub(crate) use registry::{debug_all, get, get_or_create, observe_usb, stop, stop_all};
pub(crate) use tunnel::{TunnelConn, open_tunnel};

use agent_screen_model::ios_coredevice::{CdFailure, CdStage};
use std::sync::Arc;

/// The phone backends' shared Tokio runtime. Handle calls and debug ops run on it;
/// each session actor keeps its own single-threaded `LocalSet` thread because
/// `idevice` service futures are not `Send`.
pub(crate) use crate::phone::runtime::rt;

/// The phone refused its screen's stream (`CoreDeviceError` 9022): its
/// microphone or camera is in use, as during a phone or `FaceTime` call.
pub(crate) fn is_media_busy(err: &str) -> bool {
    err.contains("Integer(9022)")
}

/// Callback fired on every session state transition so the Viewer refreshes immediately.
pub(crate) type ChangedCallback = Arc<dyn Fn() + Send + Sync>;

/// High-level lifecycle state of a [`CdSessionHandle`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SessionState {
    Idle,
    Preparing(CdStage),
    Ready,
    Failed(CdFailure),
}

impl SessionState {
    pub(crate) fn stage_tag(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Preparing(stage) => stage.as_str(),
            Self::Ready => "ready",
            Self::Failed(_) => "failed",
        }
    }
}

/// Media stream + HID client lease state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeaseState {
    Off,
    Starting,
    On,
}

impl LeaseState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Starting => "starting",
            Self::On => "on",
        }
    }
}
