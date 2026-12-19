//! Route-to-stream-tier table.
//!
//! Dispatches strictly by [`PhoneRoute`] (never `PhonePlatform`):
//! - `IosCoreDevice`: `["cd-hevc"]`.
//! - `Adb | AdbEndpoint`: `["scrcpy", "poll"]`.
//! - `IphoneMirroring | IosSimulator`: `["sc-window", "poll"]`.
//! - `Synthetic`: `["poll"]`.
//! - `IosUsbPending | IosUsbUnsupported`: `[]`.

use super::{TierOpener, cd_hevc, poll, scrcpy, window};
use agent_screen_model::phone::PhoneRoute;

/// Static descriptor for one capture tier in a route's fallback chain.
#[derive(Clone, Copy)]
pub(crate) struct StreamTier {
    pub(crate) name: &'static str,
    pub(crate) open: TierOpener,
}

const TIER_CD_HEVC: StreamTier = StreamTier {
    name: "cd-hevc",
    open: cd_hevc::open,
};
const TIER_SCRCPY: StreamTier = StreamTier {
    name: "scrcpy",
    open: scrcpy::open,
};
const TIER_SC_WINDOW: StreamTier = StreamTier {
    name: "sc-window",
    open: window::open,
};
const TIER_POLL: StreamTier = StreamTier {
    name: "poll",
    open: poll::open,
};

static TIERS_CD_HEVC: [StreamTier; 1] = [TIER_CD_HEVC];
static TIERS_ANDROID: [StreamTier; 2] = [TIER_SCRCPY, TIER_POLL];
static TIERS_WINDOW: [StreamTier; 2] = [TIER_SC_WINDOW, TIER_POLL];
static TIERS_POLL: [StreamTier; 1] = [TIER_POLL];
static TIERS_EMPTY: [StreamTier; 0] = [];

/// Ordered stream tiers for `route` (highest quality first).
pub(crate) fn tiers(route: PhoneRoute) -> &'static [StreamTier] {
    match route {
        PhoneRoute::IosCoreDevice => &TIERS_CD_HEVC,
        PhoneRoute::Adb | PhoneRoute::AdbEndpoint => &TIERS_ANDROID,
        PhoneRoute::IphoneMirroring | PhoneRoute::IosSimulator => &TIERS_WINDOW,
        PhoneRoute::Synthetic => &TIERS_POLL,
        PhoneRoute::IosUsbPending | PhoneRoute::IosUsbUnsupported => &TIERS_EMPTY,
    }
}

/// Whether `tier_name` is a real-time push stream (as opposed to screenshot
/// polling), used by `debugPhones.live`.
pub(crate) fn is_push_tier(tier_name: &str) -> bool {
    tier_name != "poll"
}

/// Backward-compatible `debugPhones.phoneStreams[id].transport` label for a
/// [`StreamTier::name`].
pub(crate) fn transport_label(tier_name: &'static str) -> &'static str {
    match tier_name {
        "sc-window" => "window",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_tier_table_matches_design_for_every_route() {
        let names = |route: PhoneRoute| -> Vec<&'static str> {
            tiers(route).iter().map(|t| t.name).collect()
        };

        assert_eq!(names(PhoneRoute::IosCoreDevice), vec!["cd-hevc"]);
        assert!(names(PhoneRoute::IosUsbUnsupported).is_empty());
        assert_eq!(names(PhoneRoute::Adb), vec!["scrcpy", "poll"]);
        assert_eq!(names(PhoneRoute::AdbEndpoint), vec!["scrcpy", "poll"]);
        assert_eq!(
            names(PhoneRoute::IphoneMirroring),
            vec!["sc-window", "poll"]
        );
        assert_eq!(names(PhoneRoute::IosSimulator), vec!["sc-window", "poll"]);
        assert_eq!(names(PhoneRoute::Synthetic), vec!["poll"]);
        assert!(names(PhoneRoute::IosUsbPending).is_empty());

        assert_eq!(transport_label("cd-hevc"), "cd-hevc");
        assert_eq!(transport_label("scrcpy"), "scrcpy");
        assert_eq!(transport_label("sc-window"), "window");
        assert_eq!(transport_label("poll"), "poll");

        for push in ["cd-hevc", "scrcpy", "sc-window"] {
            assert!(is_push_tier(push), "{push} is a push tier");
        }
        assert!(!is_push_tier("poll"));
    }
}
