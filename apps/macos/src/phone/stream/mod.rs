//! High-performance live frame engine for connected phones.
//!
//! Dispatches every phone strictly by [`PhoneRoute`] through a uniform
//! [`tiers::StreamTransport`] seam supervised by [`TierPolicy`]:
//! - `IosCoreDevice`: `cd-hevc` (`CoreDevice` display stream).
//! - `Adb | AdbEndpoint`: `scrcpy` (H.264 -> VideoToolbox) -> `poll`.
//! - `IphoneMirroring | IosSimulator`: `sc-window` (zero-copy `SCStream`) -> `poll`.
//! - `Synthetic`: `poll`.
//! - `IosUsbPending | IosUsbUnsupported`: none.
//!
//! [`PhoneStreams`] keeps one entry per phone ([`entry`]) with a latest-only
//! frame slot ([`slot`]) and runs one [`supervisor`] per wanted phone.
//!
//! [`PhoneRoute`]: agent_screen_model::phone::PhoneRoute
//! [`TierPolicy`]: agent_screen_model::stream_policy::TierPolicy

mod entry;
mod slot;
mod streams;
mod supervisor;
pub(crate) mod tiers;

pub(crate) use slot::SendPixelBuffer;
pub(crate) use streams::PhoneStreams;

use super::WarnThrottle;
use agent_screen_model::phone::PhoneId;
use std::time::Duration;

/// Repeated per-frame stream warnings log at most once per path in this interval.
const STREAM_WARN_INTERVAL: Duration = Duration::from_secs(5);

static WARN: WarnThrottle = WarnThrottle::new(STREAM_WARN_INTERVAL);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PhoneSurface {
    Viewer,
    Peek,
    Card,
}

/// Emitted whenever a connected phone produces a new `CVPixelBuffer` frame or
/// its cached frame is cleared.
#[derive(Clone, Debug)]
pub(crate) struct PhoneFrame(pub(crate) PhoneId);
