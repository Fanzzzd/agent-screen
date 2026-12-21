//! USB routes stay pinned until a phone disconnects.

use super::normalize_udid;
use super::scan::DiscoveredIos;
use agent_screen_model::phone::PhoneRoute;
use parking_lot::{Mutex, MutexGuard};
use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const WARN_INTERVAL: Duration = Duration::from_secs(30);

/// A lockdown failure discovery logs at most once per [`WARN_INTERVAL`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum LockdownWarn {
    Pairing,
    Error,
}

#[derive(Default)]
struct UsbTopology {
    last_seq: u64,
    routes: HashMap<String, PhoneRoute>,
    warned: HashMap<(String, LockdownWarn), Instant>,
}

impl UsbTopology {
    fn publish(&mut self, seq: u64, devices: &[DiscoveredIos]) {
        if seq < self.last_seq {
            return;
        }
        self.last_seq = seq;
        let connected: BTreeSet<_> = devices.iter().map(|d| d.udid.as_str()).collect();
        self.warned
            .retain(|(udid, _), _| connected.contains(udid.as_str()));
        self.routes
            .retain(|udid, _| connected.contains(udid.as_str()));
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
}

pub(super) fn publish(seq: u64, devices: &[DiscoveredIos]) {
    topology().publish(seq, devices);
}

pub(super) fn route_for(dev: &DiscoveredIos) -> PhoneRoute {
    let mut topo = topology();
    if let Some(&pinned) = topo.routes.get(&dev.udid) {
        return pinned;
    }
    let chosen = PhoneRoute::ios_usb(dev.raw_version.as_deref(), dev.has_pair_record);
    if chosen != PhoneRoute::IosUsbPending {
        topo.routes.insert(dev.udid.clone(), chosen);
    }
    chosen
}

/// Clear a pinned per-plug-in USB route for `udid` (called on disconnect).
pub(crate) fn clear_route(udid: &str) {
    topology().routes.remove(&normalize_udid(udid));
}

pub(super) fn should_warn(udid: &str, kind: LockdownWarn) -> bool {
    topology().should_warn(udid, kind, Instant::now())
}

pub(super) fn clear_warn(udid: &str, kind: LockdownWarn) {
    topology().warned.remove(&(udid.to_string(), kind));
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
    fn publish_clears_unplugged_routes_and_ignores_stale_passes() {
        let dev = |udid: &str| DiscoveredIos {
            udid: udid.into(),
            name: "iPhone".into(),
            os_version: None,
            raw_version: Some("18.4".into()),
            has_pair_record: true,
            locked: false,
            pairing_note: None,
        };
        let mut topo = UsbTopology::default();
        topo.publish(1, &[dev("A")]);
        topo.routes
            .insert("A".into(), PhoneRoute::IosUsbUnsupported);
        topo.publish(2, &[dev("A")]);
        topo.publish(1, &[dev("B")]);
        assert!(topo.routes.contains_key("A"));
        topo.publish(3, &[dev("B")]);
        assert!(!topo.routes.contains_key("A"));
    }
}
