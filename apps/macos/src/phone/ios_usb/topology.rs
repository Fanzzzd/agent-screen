//! The USB topology one discovery pass publishes: which iPhones usbmuxd
//! reports, the route each plugged-in phone is pinned to, and the usbmuxd
//! providers bound to them. Every iOS USB route reads it; no adapter owns it
//! (ADR 0037).

use super::scan::DiscoveredIos;
use agent_screen_model::phone::PhoneRoute;
use agent_screen_model::wda::normalize_udid;
use idevice::provider::UsbmuxdProvider;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const WARN_INTERVAL: Duration = Duration::from_secs(30);

/// A lockdown failure discovery logs at most once per [`WARN_INTERVAL`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum LockdownWarn {
    Pairing,
    Error,
}

/// The connected set a discovery pass published, handed to adapters that
/// cache per-device state so they can drop what belongs to unplugged phones.
pub(crate) struct TopologyChange {
    pub(crate) epoch: u64,
    pub(crate) connected: BTreeSet<String>,
}

#[derive(Default)]
struct UsbTopology {
    connected: BTreeSet<String>,
    last_seq: u64,
    epoch: u64,
    routes: HashMap<String, PhoneRoute>,
    providers: HashMap<String, (u64, Arc<UsbmuxdProvider>)>,
    warned: HashMap<(String, LockdownWarn), Instant>,
}

impl UsbTopology {
    /// Publish discovery pass `seq`'s phones. A pass older than the newest
    /// one changes nothing; a changed connected set bumps the epoch.
    fn publish(&mut self, seq: u64, devices: &[DiscoveredIos]) -> Option<TopologyChange> {
        if seq < self.last_seq {
            return None;
        }
        self.last_seq = seq;
        let udids: BTreeSet<String> = devices.iter().map(|d| d.udid.clone()).collect();
        let change = (self.connected != udids).then(|| {
            self.connected = udids;
            self.epoch = self.epoch.wrapping_add(1);
            let epoch = self.epoch;
            let connected = &self.connected;
            self.warned.retain(|(udid, _), _| connected.contains(udid));
            self.providers
                .retain(|udid, (cached, _)| *cached == epoch && connected.contains(udid));
            self.routes.retain(|udid, _| connected.contains(udid));
            TopologyChange {
                epoch,
                connected: self.connected.clone(),
            }
        });
        for dev in devices {
            if let Some(provider) = &dev.provider
                && self.connected.contains(&dev.udid)
            {
                self.providers
                    .insert(dev.udid.clone(), (self.epoch, Arc::clone(provider)));
            }
        }
        change
    }

    fn should_warn(&mut self, udid: &str, kind: LockdownWarn, now: Instant) -> bool {
        let key = (udid.to_string(), kind);
        if let Some(&last) = self.warned.get(&key)
            && now.saturating_duration_since(last) < WARN_INTERVAL
        {
            return false;
        }
        self.warned.insert(key, now);
        true
    }
}

fn topology() -> MutexGuard<'static, UsbTopology> {
    static TOPOLOGY: OnceLock<Mutex<UsbTopology>> = OnceLock::new();
    TOPOLOGY
        .get_or_init(|| Mutex::new(UsbTopology::default()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) fn publish(seq: u64, devices: &[DiscoveredIos]) -> Option<TopologyChange> {
    topology().publish(seq, devices)
}

/// Resolve or fix the per-plug-in route for a USB iPhone once from
/// `ProductVersion`. Once pinned to `IosCoreDevice` or `IosWda`, the route
/// stays fixed until the phone disconnects (Fable §2d).
pub(super) fn route_for(dev: &DiscoveredIos) -> PhoneRoute {
    let mut topo = topology();
    if let Some(&pinned) = topo.routes.get(&dev.udid) {
        return pinned;
    }
    if !dev.has_pair_record {
        return PhoneRoute::IosUsbPending;
    }
    let Some(raw_version) = &dev.raw_version else {
        return PhoneRoute::IosUsbPending;
    };
    let chosen = if agent_screen_model::ios_coredevice::is_ios_27_or_later(raw_version) {
        PhoneRoute::IosCoreDevice
    } else {
        PhoneRoute::IosWda
    };
    topo.routes.insert(dev.udid.clone(), chosen);
    chosen
}

/// Clear a pinned per-plug-in USB route for `udid` (called on disconnect).
pub(crate) fn clear_route(udid: &str) {
    topology().routes.remove(&normalize_udid(udid));
}

/// Number of local USB-connected iPhones the last discovery pass saw.
pub(crate) fn connected_usb_count() -> u32 {
    u32::try_from(topology().connected.len()).unwrap_or(u32::MAX)
}

pub(super) fn should_warn(udid: &str, kind: LockdownWarn) -> bool {
    topology().should_warn(udid, kind, Instant::now())
}

pub(super) fn clear_warn(udid: &str, kind: LockdownWarn) {
    topology().warned.remove(&(udid.to_string(), kind));
}

/// The provider cached for `udid` in the current epoch, or the current epoch
/// when there is none.
pub(super) fn cached_provider(udid: &str) -> Result<Arc<UsbmuxdProvider>, u64> {
    let topo = topology();
    match topo.providers.get(&normalize_udid(udid)) {
        Some((epoch, cached)) if *epoch == topo.epoch => Ok(Arc::clone(cached)),
        _ => Err(topo.epoch),
    }
}

/// Cache `provider` for `udid` unless the topology moved past `expected_epoch`.
pub(super) fn cache_provider(udid: &str, expected_epoch: u64, provider: Arc<UsbmuxdProvider>) {
    let key = normalize_udid(udid);
    let mut topo = topology();
    if topo.epoch == expected_epoch && (topo.connected.is_empty() || topo.connected.contains(&key))
    {
        topo.providers.insert(key, (expected_epoch, provider));
    }
}

/// Drop `udid`'s cached provider and return the epoch to re-cache under.
pub(super) fn invalidate_provider(udid: &str) -> u64 {
    let mut topo = topology();
    topo.providers.remove(&normalize_udid(udid));
    topo.epoch
}

/// Forget the cached provider and throttled warnings for `serial`.
pub(crate) fn forget(serial: &str) {
    let mut topo = topology();
    topo.providers.remove(serial);
    topo.warned.retain(|(udid, _), _| udid != serial);
}

/// Forget every cached provider and throttled warning (on quit).
pub(crate) fn forget_all() {
    let mut topo = topology();
    topo.providers.clear();
    topo.warned.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lockdown_warnings_throttle_per_kind_and_reset_on_clear() {
        let mut topo = UsbTopology::default();
        let udid = "00008130-00125586187A8D3A";
        let t0 = Instant::now();
        assert!(topo.should_warn(udid, LockdownWarn::Error, t0));
        assert!(!topo.should_warn(udid, LockdownWarn::Error, t0 + Duration::from_secs(5)));
        assert!(topo.should_warn(udid, LockdownWarn::Pairing, t0 + Duration::from_secs(5)));
        assert!(topo.should_warn(udid, LockdownWarn::Error, t0 + WARN_INTERVAL));
        topo.warned.remove(&(udid.to_string(), LockdownWarn::Error));
        assert!(topo.should_warn(
            udid,
            LockdownWarn::Error,
            t0 + WARN_INTERVAL + Duration::from_secs(1),
        ));
    }

    #[test]
    fn publish_bumps_epoch_only_on_change_and_ignores_stale_passes() {
        let dev = |udid: &str| DiscoveredIos {
            udid: udid.into(),
            name: "iPhone".into(),
            os_version: None,
            raw_version: Some("18.4".into()),
            has_pair_record: true,
            locked: false,
            pairing_note: None,
            provider: None,
        };
        let mut topo = UsbTopology::default();
        let first = topo.publish(1, &[dev("A")]).map(|c| c.epoch);
        assert_eq!(first, Some(1));
        topo.routes.insert("A".into(), PhoneRoute::IosWda);
        assert!(topo.publish(2, &[dev("A")]).is_none());
        assert!(topo.publish(1, &[dev("A"), dev("B")]).is_none());
        let change = topo.publish(3, &[dev("B")]).expect("B replaced A");
        assert_eq!(change.epoch, 2);
        assert!(change.connected.contains("B") && !change.connected.contains("A"));
        assert!(!topo.routes.contains_key("A"));
    }
}
