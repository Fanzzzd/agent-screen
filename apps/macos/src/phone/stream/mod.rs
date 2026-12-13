//! High-performance live frame engine for connected phones.
//!
//! Dispatches every phone strictly by [`PhoneRoute`] through a uniform
//! [`tiers::StreamTransport`] seam supervised by [`TierPolicy`]:
//! - `IosCoreDevice`: `cd-hevc` (`CoreDevice` display stream; never touches
//!   `CoreMediaIO` or Camera TCC).
//! - `IosWda`: `cmio` (60 FPS `CoreMediaIO`) -> `wda-mjpeg` (decoupled async
//!   WDA port 9100 MJPEG).
//! - `IosWdaEndpoint`: `wda-mjpeg`.
//! - `Adb | AdbEndpoint`: `scrcpy` (H.264 -> VideoToolbox) -> `poll`.
//! - `IphoneMirroring | IosSimulator`: `sc-window` (zero-copy `SCStream`) -> `poll`.
//! - `Synthetic`: `poll`.
//! - `IosUsbPending`: none.
//!
//! [`PhoneStreams`] keeps one entry per phone ([`entry`]) with a latest-only
//! frame slot ([`slot`]) and runs one [`supervisor`] per wanted phone.
//!
//! [`PhoneRoute`]: agent_screen_model::phone::PhoneRoute
//! [`TierPolicy`]: agent_screen_model::stream_policy::TierPolicy

mod entry;
mod notice;
mod slot;
mod streams;
mod supervisor;
pub(crate) mod tiers;

pub(crate) use notice::PhoneStreamNotice;
pub(crate) use slot::SendPixelBuffer;
pub(crate) use streams::PhoneStreams;

use super::WarnThrottle;
use agent_screen_model::phone::PhoneId;
use gpui::{Entity, WeakEntity};
use std::cell::RefCell;
use std::time::Duration;

/// Repeated per-frame stream warnings log at most once per path in this interval.
const STREAM_WARN_INTERVAL: Duration = Duration::from_secs(5);

static WARN: WarnThrottle = WarnThrottle::new(STREAM_WARN_INTERVAL);

/// Emitted whenever a connected phone produces a new `CVPixelBuffer` frame or
/// its stream notice / availability frame state changes.
#[derive(Clone, Debug)]
pub(crate) struct PhoneFrame(pub(crate) PhoneId);

thread_local! {
    static GLOBAL: RefCell<Option<WeakEntity<PhoneStreams>>> = const { RefCell::new(None) };
}

pub(crate) fn set_global(streams: &Entity<PhoneStreams>) {
    GLOBAL.with(|slot| *slot.borrow_mut() = Some(streams.downgrade()));
}

pub(crate) fn global() -> Option<Entity<PhoneStreams>> {
    GLOBAL.with(|slot| slot.borrow().as_ref().and_then(WeakEntity::upgrade))
}
