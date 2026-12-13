//! Per-phone WebDriverAgent connection state: one [`WdaConn`] per serial, so
//! forgetting a phone is a single remove.

use super::route::{RouteKind, WdaRoute};
use crate::phone::ios_usb::TopologyChange;
use agent_screen_model::phone::allow_shared_wda_port;
use agent_screen_model::remote_phone::parse_remote_ios_serial;
use idevice::Idevice;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// How long discovery caches a probe answer before checking again.
const PROBE_TTL: Duration = Duration::from_secs(4);
const ENV_WARN_INTERVAL: Duration = Duration::from_secs(30);

/// One pooled keep-alive HTTP socket to a phone's WDA server.
pub(super) type HttpConnSlot = Arc<tokio::sync::Mutex<Option<Idevice>>>;

/// The accessibility snapshot limits a session currently runs with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum SnapshotMode {
    #[default]
    Interactive,
    FullTree,
}

/// Point size and scale WDA reports for the main screen.
pub(super) type ScreenMetric = (f64, f64, f64);

type RouteKey = (RouteKind, u16);

/// What one route to a phone's WDA server has learned.
#[derive(Default)]
struct RouteConn {
    session: Option<String>,
    /// Session ids whose low-latency settings were applied.
    configured: HashSet<String>,
    snapshot_mode: Option<SnapshotMode>,
    metric: Option<ScreenMetric>,
    /// Last warning that an `AGENTSCREEN_WDA_*_URL` override was ignored.
    env_warned: Option<Instant>,
}

struct Probe {
    at: Instant,
    answer: Option<(u32, u32)>,
    error: Option<String>,
}

/// Everything cached for one phone's WDA server.
#[derive(Default)]
struct WdaConn {
    routes: HashMap<RouteKey, RouteConn>,
    /// Pooled sockets, keyed by route kind and HTTP port.
    http: HashMap<RouteKey, HttpConnSlot>,
    probe: Option<Probe>,
}

impl WdaConn {
    fn is_empty(&self) -> bool {
        self.routes.is_empty() && self.http.is_empty() && self.probe.is_none()
    }
}

#[derive(Default)]
pub(super) struct WdaState {
    conns: HashMap<String, WdaConn>,
    /// Mirror of the USB topology `phone::ios_usb` last published.
    connected: BTreeSet<String>,
    epoch: u64,
}

impl WdaState {
    fn route(&self, serial: &str, route: WdaRoute) -> Option<&RouteConn> {
        self.conns.get(serial)?.routes.get(&route.cache_key())
    }

    fn route_mut(&mut self, serial: &str, route: WdaRoute) -> &mut RouteConn {
        self.conns
            .entry(serial.to_string())
            .or_default()
            .routes
            .entry(route.cache_key())
            .or_default()
    }

    pub(super) fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Mirror a USB topology change; drop state for phones that left and
    /// every shared-port route, which the change invalidates.
    pub(super) fn observe_topology(&mut self, epoch: u64, connected: BTreeSet<String>) {
        if epoch <= self.epoch {
            return;
        }
        self.epoch = epoch;
        self.connected = connected;
        let connected = &self.connected;
        for (serial, conn) in &mut self.conns {
            if parse_remote_ios_serial(serial).is_none() {
                conn.probe = None;
            }
            let keep = |kind: RouteKind| {
                kind == RouteKind::RemoteTcp
                    || (kind == RouteKind::Usbmux && connected.contains(serial))
            };
            conn.routes.retain(|(kind, _), _| keep(*kind));
            conn.http.retain(|(kind, _), _| keep(*kind));
        }
        self.conns.retain(|_, conn| !conn.is_empty());
    }

    pub(super) fn allows_shared_port_for(&self, udid: &str) -> bool {
        allow_shared_wda_port(&self.connected, udid)
    }

    pub(super) fn route_is_valid(&self, serial: &str, route: WdaRoute) -> bool {
        match route {
            WdaRoute::Usbmux { .. } | WdaRoute::RemoteTcp { .. } => true,
            WdaRoute::SharedTcp { epoch, .. } => {
                self.epoch == epoch && self.allows_shared_port_for(serial)
            }
        }
    }

    fn can_cache(&self, serial: &str, route: WdaRoute) -> bool {
        match route {
            WdaRoute::RemoteTcp { .. } => true,
            WdaRoute::Usbmux { .. } => self.connected.contains(serial),
            WdaRoute::SharedTcp { epoch, .. } => {
                self.epoch == epoch && self.allows_shared_port_for(serial)
            }
        }
    }

    pub(super) fn session(&self, serial: &str, route: WdaRoute) -> Option<String> {
        self.route(serial, route)?.session.clone()
    }

    pub(super) fn record_session(&mut self, serial: &str, route: WdaRoute, sid: String) {
        if self.can_cache(serial, route) {
            let entry = self.route_mut(serial, route);
            if entry.session.as_deref() != Some(sid.as_str()) {
                entry.configured.retain(|existing| *existing == sid);
            }
            entry.session = Some(sid);
        }
    }

    pub(super) fn is_session_configured(&self, serial: &str, route: WdaRoute, sid: &str) -> bool {
        self.route(serial, route).is_some_and(|entry| {
            entry.configured.contains(sid)
                && entry.snapshot_mode.unwrap_or_default() == SnapshotMode::Interactive
        })
    }

    pub(super) fn mark_session_configured(&mut self, serial: &str, route: WdaRoute, sid: &str) {
        if self.can_cache(serial, route) {
            let entry = self.route_mut(serial, route);
            entry.configured.insert(sid.to_string());
            entry.snapshot_mode = Some(SnapshotMode::Interactive);
        }
    }

    pub(super) fn unmark_session_configured(&mut self, serial: &str, route: WdaRoute, sid: &str) {
        if let Some(entry) = self
            .conns
            .get_mut(serial)
            .and_then(|conn| conn.routes.get_mut(&route.cache_key()))
        {
            entry.configured.remove(sid);
        }
    }

    #[cfg(test)]
    pub(super) fn snapshot_mode(&self, serial: &str, route: WdaRoute) -> Option<SnapshotMode> {
        self.route(serial, route)?.snapshot_mode
    }

    pub(super) fn set_snapshot_mode(&mut self, serial: &str, route: WdaRoute, mode: SnapshotMode) {
        if self.can_cache(serial, route) {
            self.route_mut(serial, route).snapshot_mode = Some(mode);
        }
    }

    pub(super) fn metric(&self, serial: &str, route: WdaRoute) -> Option<ScreenMetric> {
        self.route(serial, route)?.metric
    }

    pub(super) fn record_metric(&mut self, serial: &str, route: WdaRoute, metric: ScreenMetric) {
        if self.can_cache(serial, route) {
            self.route_mut(serial, route).metric = Some(metric);
        }
    }

    /// Whether to log that an env override was ignored, at most once per
    /// [`ENV_WARN_INTERVAL`] per route.
    pub(super) fn should_warn_env(&mut self, serial: &str, route: WdaRoute, now: Instant) -> bool {
        let entry = self.route_mut(serial, route);
        if let Some(last) = entry.env_warned
            && now.saturating_duration_since(last) < ENV_WARN_INTERVAL
        {
            return false;
        }
        entry.env_warned = Some(now);
        true
    }

    pub(super) fn clear_session(&mut self, serial: &str, route: WdaRoute) {
        if let Some(entry) = self
            .conns
            .get_mut(serial)
            .and_then(|conn| conn.routes.get_mut(&route.cache_key()))
        {
            entry.session = None;
            entry.snapshot_mode = None;
            entry.configured.clear();
        }
    }

    pub(super) fn http_conn_slot(
        &mut self,
        serial: &str,
        route: WdaRoute,
        port: u16,
    ) -> Option<HttpConnSlot> {
        if !self.route_is_valid(serial, route) {
            return None;
        }
        let (kind, _) = route.cache_key();
        let slot = self
            .conns
            .entry(serial.to_string())
            .or_default()
            .http
            .entry((kind, port))
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None)));
        Some(Arc::clone(slot))
    }

    /// The discovery probe answer for `serial` if it is younger than
    /// [`PROBE_TTL`].
    pub(super) fn fresh_probe(&self, serial: &str) -> Option<Result<(u32, u32), String>> {
        let probe = self.conns.get(serial)?.probe.as_ref()?;
        (probe.at.elapsed() < PROBE_TTL).then(|| {
            probe
                .answer
                .ok_or_else(|| probe.error.clone().unwrap_or_default())
        })
    }

    /// Cache a probe answer taken in topology `epoch`, unless the phone
    /// left the USB topology since.
    pub(super) fn record_probe(
        &mut self,
        serial: &str,
        epoch: u64,
        result: &Result<(u32, u32), String>,
    ) {
        if parse_remote_ios_serial(serial).is_some()
            || (self.epoch == epoch && self.connected.contains(serial))
        {
            self.conns.entry(serial.to_string()).or_default().probe = Some(Probe {
                at: Instant::now(),
                answer: result.as_ref().ok().copied(),
                error: result.as_ref().err().cloned(),
            });
        }
    }

    fn invalidate_probe(&mut self, serial: &str) {
        if let Some(conn) = self.conns.get_mut(serial) {
            conn.probe = None;
        }
    }
}

fn state() -> MutexGuard<'static, WdaState> {
    static STATE: OnceLock<Mutex<WdaState>> = OnceLock::new();
    STATE
        .get_or_init(|| Mutex::new(WdaState::default()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Run `f` on the shared WDA state under its lock.
pub(super) fn with_state<R>(f: impl FnOnce(&mut WdaState) -> R) -> R {
    f(&mut state())
}

/// Mirror the USB topology `phone::ios_usb` just published.
pub(crate) fn observe_usb_topology(change: &TopologyChange) {
    state().observe_topology(change.epoch, change.connected.clone());
}

pub(super) fn http_conn_slot(serial: &str, route: WdaRoute, port: u16) -> Option<HttpConnSlot> {
    state().http_conn_slot(serial, route, port)
}

pub(super) fn ensure_route_valid(serial: &str, route: WdaRoute) -> Result<(), String> {
    if state().route_is_valid(serial, route) {
        Ok(())
    } else {
        Err("iPhone USB connection list changed; refusing shared WDA port".into())
    }
}

/// Clear the cached discovery probe for `serial` so the next scan re-checks.
pub(crate) fn invalidate_probe(serial: &str) {
    state().invalidate_probe(serial);
}

/// Forget everything cached for `serial`.
pub(super) fn forget(serial: &str) {
    state().conns.remove(serial);
}

/// Forget everything cached for every phone.
pub(super) fn forget_all() {
    state().conns.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::remote_phone::DEFAULT_WDA_PORT;

    fn udids(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn second_usb_device_invalidates_shared_tcp_override_but_keeps_usbmux_and_remote_routes() {
        let mut st = WdaState::default();
        st.observe_topology(1, udids(&["A"]));
        let shared = WdaRoute::SharedTcp {
            port: 8100,
            epoch: st.epoch,
        };
        let usbmux = WdaRoute::Usbmux {
            device_port: DEFAULT_WDA_PORT,
        };
        let remote = WdaRoute::RemoteTcp {
            http_port: 8100,
            mjpeg_port: 9100,
        };
        assert!(st.route_is_valid("A", shared));
        assert!(st.route_is_valid("A", usbmux));
        assert!(st.route_is_valid("remote://10.223.179.181:8100", remote));

        st.record_session("A", shared, "shared-sess".into());
        st.record_session("A", usbmux, "usb-sess".into());
        assert_eq!(st.session("A", shared).as_deref(), Some("shared-sess"));
        assert_eq!(st.session("A", usbmux).as_deref(), Some("usb-sess"));

        st.observe_topology(2, udids(&["A", "B"]));
        assert!(!st.route_is_valid("A", shared));
        assert!(st.route_is_valid("A", usbmux));
        assert!(st.route_is_valid("B", usbmux));
        assert!(st.route_is_valid("remote://10.223.179.181:8100", remote));
        assert!(st.session("A", shared).is_none());
        assert_eq!(st.session("A", usbmux).as_deref(), Some("usb-sess"));

        // A stale mirror update (an older epoch) changes nothing.
        st.observe_topology(1, udids(&["A"]));
        assert!(st.route_is_valid("B", usbmux));
        assert_eq!(st.epoch, 2);
    }

    #[test]
    fn env_override_warning_throttles_per_route() {
        let mut st = WdaState::default();
        let usbmux = WdaRoute::Usbmux {
            device_port: DEFAULT_WDA_PORT,
        };
        let t0 = Instant::now();
        assert!(st.should_warn_env("A", usbmux, t0));
        assert!(!st.should_warn_env("A", usbmux, t0 + Duration::from_secs(5)));
        assert!(st.should_warn_env("A", WdaRoute::Usbmux { device_port: 9100 }, t0));
        assert!(st.should_warn_env("A", usbmux, t0 + ENV_WARN_INTERVAL));
    }

    #[test]
    fn new_session_id_drops_settings_applied_to_the_old_one() {
        let mut st = WdaState::default();
        let remote = WdaRoute::RemoteTcp {
            http_port: 8100,
            mjpeg_port: 9100,
        };
        let serial = "remote://127.0.0.1:8100";
        st.record_session(serial, remote, "a".into());
        st.mark_session_configured(serial, remote, "a");
        assert!(st.is_session_configured(serial, remote, "a"));
        st.set_snapshot_mode(serial, remote, SnapshotMode::FullTree);
        assert!(!st.is_session_configured(serial, remote, "a"));
        st.record_session(serial, remote, "b".into());
        assert!(!st.is_session_configured(serial, remote, "a"));
        st.clear_session(serial, remote);
        assert!(st.session(serial, remote).is_none());
        assert!(st.snapshot_mode(serial, remote).is_none());
    }
}
