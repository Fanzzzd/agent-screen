//! The [`StreamTransport`] seam every live-video tier implements, the
//! route-to-tier table ([`table`]), and one adapter module per tier.

mod cd_hevc;
mod cmio;
mod poll;
mod scrcpy;
mod table;
mod wda_mjpeg;
mod window;

pub(crate) use table::{StreamTier, is_push_tier, tiers, transport_label};

use super::PhoneStreamNotice;
use super::slot::FrameSink;

/// Surface driving stream resolution and frame-rate budgets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SurfaceMode {
    Viewer,
    Peek,
}

/// Context passed into each tier's `open` constructor.
pub(crate) struct StreamCtx {
    pub(crate) sink: FrameSink,
    pub(crate) mode: SurfaceMode,
}

/// Liveness snapshot returned by [`StreamTransport::health`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StreamHealth {
    /// Transport is connecting or waiting for its first (or resumed) frame.
    Starting,
    /// Transport is actively streaming frames.
    Live,
    /// Transport failed or disconnected and must be torn down.
    Ended(StreamFault),
}

/// Failure detail reported when a tier cannot open or ends unexpectedly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StreamFault {
    pub(crate) notice: Option<PhoneStreamNotice>,
    pub(crate) detail: String,
}

impl StreamFault {
    /// A fault with no user-visible notice.
    pub(crate) fn plain(detail: impl Into<String>) -> Self {
        Self {
            notice: None,
            detail: detail.into(),
        }
    }
}

/// Uniform interface for every phone live-video transport.
///
/// Dropping a transport stops it and guarantees no further frames publish
/// into its [`FrameSink`].
pub(crate) trait StreamTransport: Send {
    /// Poll liveness off the main thread (at most every 250 ms once live).
    fn health(&mut self) -> StreamHealth;

    /// Apply a Peek <-> Viewer mode switch in place; returning `false` asks
    /// the supervisor to reopen the tier for the new mode.
    fn set_mode(&mut self, _mode: SurfaceMode) -> bool {
        true
    }
}

/// Constructor function for one stream tier.
pub(crate) type TierOpener = fn(
    &agent_screen_model::phone::PhoneInfo,
    StreamCtx,
) -> Result<Box<dyn StreamTransport>, StreamFault>;

#[cfg(test)]
pub(super) mod test_support {
    use super::super::slot::{FrameSink, LatestPhoneFrame};
    use agent_screen_model::phone::{PhoneInfo, PhoneRoute};
    use futures::channel::mpsc;
    use std::sync::Arc;

    pub(in crate::phone::stream) fn sample_info_for_route(route: PhoneRoute) -> PhoneInfo {
        let platform = route
            .platform()
            .unwrap_or_else(|| PhoneRoute::Adb.platform().unwrap());
        PhoneInfo {
            id: format!("test:{}", route.as_str()),
            platform,
            route,
            name: "Test Phone".into(),
            serial: "serial-1".into(),
            os_version: None,
            screen_size: (390, 844),
            available: true,
            status_note: None,
            is_physical: true,
        }
    }

    pub(in crate::phone::stream) fn dummy_sink() -> FrameSink {
        let latest = Arc::new(LatestPhoneFrame::new());
        let (tx, _rx) = mpsc::unbounded();
        FrameSink::new(latest, 0, tx, "test:phone".into())
    }
}
