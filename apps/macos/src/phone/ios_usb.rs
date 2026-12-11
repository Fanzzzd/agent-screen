//! Physical iPhone/iPad control via WebDriverAgent (WDA / XCUITest) powered by
//! the pure-Rust `idevice` library.
//!
//! Zero external CLI dependencies (`libimobiledevice` / `iproxy` are not used):
//! - Discovers USB devices over macOS `/var/run/usbmuxd` (`UsbmuxdConnection`)
//!   and reads device metadata over `LockdownClient`.
//! - Drives WDA HTTP (port 8100) and MJPEG live video (port 9100) directly
//!   through `idevice`'s `IdeviceProvider` + `WdaClient` — for BOTH local USB
//!   iPhones (`UsbmuxdProvider`) and remote EraMesh/Tailscale TCP WDA endpoints
//!   (`TcpWdaProvider`).
//! - Launches any already-installed `WebDriverAgentRunner` in pure Rust via
//!   `InstallationProxyClient` + `XCUITestService` (iOS 17+ userspace RSD
//!   tunnel and iOS 11-16 lockdown, zero `xcodebuild` / zero sudo).

use super::driver::{Changed, PhoneDriver, PhoneError};
use super::setup::{SetupAction, SetupPlan, plan_for_ios_wda};
use super::{ActionKind, ActionOutput, ActionRequest, DirectInput, PhoneShot, frame};
use agent_screen_model::phone::{
    PhoneId, PhoneInfo, PhoneKey, PhonePlatform, PhoneRoute, allow_shared_wda_port, ios_usb_id,
    is_leftover_tunnel, parse_tunnel_ledger, scroll_to_swipe, wda_type_timeout,
};
use agent_screen_model::phone_caps::{PhoneCaps, WdaKey, base_caps, ios_edge_back_path, wda_key};
use agent_screen_model::phone_tree::{PhoneTree, parse_ios_xml};
use agent_screen_model::remote_phone::{
    DEFAULT_MJPEG_PORT, DEFAULT_WDA_PORT, RemoteEndpoint, RemoteIosTarget, RemoteKind,
    parse_remote_ios_serial,
};
use agent_screen_model::wda::{normalize_udid, select_installed_wda_bundle};
use base64::Engine as _;
use idevice::provider::{IdeviceProvider, UsbmuxdProvider};
use idevice::services::dvt::xctest::listener::XCUITestListener;
use idevice::services::dvt::xctest::{TestConfig, WdaRunHandle, XCUITestService};
use idevice::services::installation_proxy::InstallationProxyClient;
use idevice::services::lockdown::LockdownClient;
use idevice::services::wda::WdaPorts;
use idevice::usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdDevice};
use idevice::{Idevice, IdeviceError, IdeviceService, ReadWrite, pairing_file::PairingFile};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const UI_TREE_TIMEOUT: Duration = Duration::from_secs(25);
const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// How long discovery caches a negative probe before checking again.
const PROBE_TTL: Duration = Duration::from_secs(4);
const FALLBACK_WARN_INTERVAL: Duration = Duration::from_secs(30);
const MAX_WDA_HEADER_BYTES: usize = 64 * 1024;
const MAX_WDA_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Low-depth interactive snapshot limits so XCUICoordinate touch/swipe calls do
/// not walk the full SpringBoard AX hierarchy (NEVER pass 0: XCTest treats 0 as
/// unlimited).
const SNAPSHOT_INTERACTIVE_DEPTH: i32 = 1;
const SNAPSHOT_INTERACTIVE_CHILDREN: i32 = 1;
/// Full-tree snapshot limits temporarily enabled only around `GET /source`.
const SNAPSHOT_FULL_TREE_DEPTH: i32 = 50;
const SNAPSHOT_FULL_TREE_CHILDREN: i32 = i32::MAX;

/// Shared Tokio runtime re-exported from `phone::runtime` for `stream/mod.rs`
/// compatibility.
pub(crate) use super::runtime::rt;

/// Type-level proof that an iPhone is on a WebDriverAgent route (`IosWda` or
/// `IosWdaEndpoint`), preventing iOS 27+ `IosCoreDevice` or `IosUsbPending`
/// phones from ever reaching WDA probing, routing, or managed startup (ADR 0037).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WdaTarget {
    serial: String,
    remote: bool,
}

impl WdaTarget {
    /// Construct a [`WdaTarget`] ONLY from `PhoneRoute::IosWda` or
    /// `PhoneRoute::IosWdaEndpoint`. Returns `None` for `IosCoreDevice`,
    /// `IosUsbPending`, and every non-WDA route.
    pub(crate) fn from_info(info: &PhoneInfo) -> Option<Self> {
        match info.route {
            PhoneRoute::IosWda => Some(Self {
                serial: info.serial.clone(),
                remote: false,
            }),
            PhoneRoute::IosWdaEndpoint => Some(Self {
                serial: info.serial.clone(),
                remote: true,
            }),
            PhoneRoute::Adb
            | PhoneRoute::AdbEndpoint
            | PhoneRoute::IosCoreDevice
            | PhoneRoute::IosUsbPending
            | PhoneRoute::IphoneMirroring
            | PhoneRoute::IosSimulator
            | PhoneRoute::Synthetic => None,
        }
    }

    pub(crate) fn from_remote_endpoint(endpoint: &RemoteEndpoint) -> Option<Self> {
        (endpoint.kind == RemoteKind::IosWda).then(|| Self {
            serial: endpoint.serial(),
            remote: true,
        })
    }

    pub(crate) fn usb_wda(udid: impl Into<String>) -> Self {
        Self {
            serial: udid.into(),
            remote: false,
        }
    }

    pub(crate) fn remote_wda(serial: impl Into<String>) -> Self {
        Self {
            serial: serial.into(),
            remote: true,
        }
    }

    fn from_wda_serial(serial: &str) -> Self {
        if parse_remote_ios_serial(serial).is_some() {
            Self::remote_wda(serial)
        } else {
            Self::usb_wda(serial)
        }
    }

    pub(crate) fn serial(&self) -> &str {
        &self.serial
    }

    pub(crate) fn is_remote(&self) -> bool {
        self.remote
    }
}

/// TCP `IdeviceProvider` for remote EraMesh/Tailscale WDA endpoints and local
/// `AGENTSCREEN_WDA_URL` overrides.
#[derive(Clone, Debug)]
struct TcpWdaProvider {
    host: String,
    connect_timeout: Duration,
    label: String,
}

impl IdeviceProvider for TcpWdaProvider {
    fn connect(
        &self,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Idevice, IdeviceError>> + Send>> {
        let host = self.host.clone();
        let label = self.label.clone();
        let connect_timeout = self.connect_timeout;
        Box::pin(async move {
            let stream =
                crate::phone::remote::connect_tcp_maybe_proxy(&host, port, connect_timeout)
                    .await
                    .map_err(|msg| IdeviceError::Socket(io::Error::other(msg)))?;
            Ok(Idevice::new(Box::new(stream), label))
        })
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn get_pairing_file(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
        Box::pin(async { Err(IdeviceError::NoEstablishedConnection) })
    }
}

/// Endpoint addressing a specific iOS device's WDA server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WdaRoute {
    /// Direct `/var/run/usbmuxd` connection bound to this exact UDID.
    Usbmux { device_port: u16 },
    /// Remote TCP WDA endpoint over EraMesh, Tailscale, or LAN.
    RemoteTcp { http_port: u16, mjpeg_port: u16 },
    /// Localhost TCP override (`AGENTSCREEN_WDA_URL` / `AGENTSCREEN_WDA_MJPEG_URL`),
    /// guarded by `topology_epoch` so plugging in a second iPhone invalidates it.
    SharedTcp { port: u16, epoch: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RouteKind {
    Usbmux,
    RemoteTcp,
    SharedTcp,
}

impl WdaRoute {
    fn cache_key(self) -> (RouteKind, u16) {
        match self {
            Self::Usbmux { device_port } => (RouteKind::Usbmux, device_port),
            Self::RemoteTcp { http_port, .. } => (RouteKind::RemoteTcp, http_port),
            Self::SharedTcp { port, .. } => (RouteKind::SharedTcp, port),
        }
    }
}

type HttpConnSlot = Arc<tokio::sync::Mutex<Option<Idevice>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum SnapshotMode {
    #[default]
    Interactive,
    FullTree,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FallbackWarnKind {
    LockdownPairing,
    LockdownError,
    EnvOverride,
}

#[derive(Default)]
struct WdaState {
    sessions: HashMap<(String, RouteKind, u16), String>,
    configured_sessions: HashSet<(String, RouteKind, u16, String)>,
    snapshot_modes: HashMap<(String, RouteKind, u16), SnapshotMode>,
    metrics: HashMap<(String, RouteKind, u16), (f64, f64, f64)>,
    fallback_warned: HashMap<(String, RouteKind, u16, FallbackWarnKind), Instant>,
    usb_providers: HashMap<String, (u64, Arc<UsbmuxdProvider>)>,
    usb_routes: HashMap<String, PhoneRoute>,
    http_conns: HashMap<(String, RouteKind, u16), HttpConnSlot>,
    probes: HashMap<String, (Instant, Option<(u32, u32)>)>,
    probe_errors: HashMap<String, String>,
    connected_udids: BTreeSet<String>,
    last_discover_seq: u64,
    topology_epoch: u64,
}

impl WdaState {
    fn session_key(serial: &str, route: WdaRoute) -> (String, RouteKind, u16) {
        let (kind, port) = route.cache_key();
        (serial.to_string(), kind, port)
    }

    fn conn_key(serial: &str, route: WdaRoute, port: u16) -> (String, RouteKind, u16) {
        let (kind, _) = route.cache_key();
        (serial.to_string(), kind, port)
    }

    fn configured_session_key(
        serial: &str,
        route: WdaRoute,
        sid: &str,
    ) -> (String, RouteKind, u16, String) {
        let (kind, port) = route.cache_key();
        (serial.to_string(), kind, port, sid.to_string())
    }

    fn allows_shared_port_for(&self, udid: &str) -> bool {
        allow_shared_wda_port(&self.connected_udids, udid)
    }

    fn publish_connected_udids(&mut self, seq: u64, udids: BTreeSet<String>) -> bool {
        if seq < self.last_discover_seq {
            return false;
        }
        self.last_discover_seq = seq;
        if self.connected_udids == udids {
            return false;
        }
        self.connected_udids = udids;
        self.topology_epoch = self.topology_epoch.wrapping_add(1);
        let epoch = self.topology_epoch;
        self.probes
            .retain(|k, _| parse_remote_ios_serial(k).is_some());
        self.probe_errors
            .retain(|k, _| parse_remote_ios_serial(k).is_some());
        let connected = &self.connected_udids;
        self.sessions.retain(|(serial, kind, _), _| {
            *kind == RouteKind::RemoteTcp
                || (*kind == RouteKind::Usbmux && connected.contains(serial))
        });
        self.configured_sessions.retain(|(serial, kind, _, _)| {
            *kind == RouteKind::RemoteTcp
                || (*kind == RouteKind::Usbmux && connected.contains(serial))
        });
        self.snapshot_modes.retain(|(serial, kind, _), _| {
            *kind == RouteKind::RemoteTcp
                || (*kind == RouteKind::Usbmux && connected.contains(serial))
        });
        self.metrics.retain(|(serial, kind, _), _| {
            *kind == RouteKind::RemoteTcp
                || (*kind == RouteKind::Usbmux && connected.contains(serial))
        });
        self.fallback_warned.retain(|(serial, kind, _, _), _| {
            *kind == RouteKind::RemoteTcp
                || (*kind == RouteKind::Usbmux && connected.contains(serial))
        });
        self.http_conns.retain(|(serial, kind, _), _| {
            *kind == RouteKind::RemoteTcp
                || (*kind == RouteKind::Usbmux && connected.contains(serial))
        });
        self.usb_providers
            .retain(|udid, (cached_epoch, _)| *cached_epoch == epoch && connected.contains(udid));
        self.usb_routes.retain(|udid, _| connected.contains(udid));
        true
    }

    fn route_is_valid(&self, serial: &str, route: WdaRoute) -> bool {
        match route {
            WdaRoute::Usbmux { .. } | WdaRoute::RemoteTcp { .. } => true,
            WdaRoute::SharedTcp { epoch, .. } => {
                self.topology_epoch == epoch && self.allows_shared_port_for(serial)
            }
        }
    }

    fn can_cache(&self, serial: &str, route: WdaRoute) -> bool {
        match route {
            WdaRoute::RemoteTcp { .. } => true,
            WdaRoute::Usbmux { .. } => self.connected_udids.contains(serial),
            WdaRoute::SharedTcp { epoch, .. } => {
                self.topology_epoch == epoch && self.allows_shared_port_for(serial)
            }
        }
    }

    fn record_session(&mut self, serial: &str, route: WdaRoute, sid: String) {
        if self.can_cache(serial, route) {
            let key = Self::session_key(serial, route);
            let prev = self.sessions.insert(key.clone(), sid.clone());
            if prev.as_deref() != Some(sid.as_str()) {
                self.configured_sessions.retain(|(s, k, p, existing_sid)| {
                    !(s == &key.0 && *k == key.1 && *p == key.2 && existing_sid != &sid)
                });
            }
        }
    }

    fn is_session_configured(&self, serial: &str, route: WdaRoute, sid: &str) -> bool {
        let key = Self::session_key(serial, route);
        self.configured_sessions
            .contains(&Self::configured_session_key(serial, route, sid))
            && self
                .snapshot_modes
                .get(&key)
                .copied()
                .unwrap_or(SnapshotMode::Interactive)
                == SnapshotMode::Interactive
    }

    fn mark_session_configured(&mut self, serial: &str, route: WdaRoute, sid: &str) {
        if self.can_cache(serial, route) {
            self.configured_sessions
                .insert(Self::configured_session_key(serial, route, sid));
            self.snapshot_modes
                .insert(Self::session_key(serial, route), SnapshotMode::Interactive);
        }
    }

    fn unmark_session_configured(&mut self, serial: &str, route: WdaRoute, sid: &str) {
        self.configured_sessions
            .remove(&Self::configured_session_key(serial, route, sid));
    }

    fn set_snapshot_mode(&mut self, serial: &str, route: WdaRoute, mode: SnapshotMode) {
        if self.can_cache(serial, route) {
            self.snapshot_modes
                .insert(Self::session_key(serial, route), mode);
        }
    }

    fn record_metric(&mut self, serial: &str, route: WdaRoute, metric: (f64, f64, f64)) {
        if self.can_cache(serial, route) {
            self.metrics
                .insert(Self::session_key(serial, route), metric);
        }
    }

    fn should_warn_fallback(
        &mut self,
        serial: &str,
        route: WdaRoute,
        kind: FallbackWarnKind,
        now: Instant,
    ) -> bool {
        let (route_kind, port) = route.cache_key();
        let key = (serial.to_string(), route_kind, port, kind);
        if let Some(&last) = self.fallback_warned.get(&key)
            && now.saturating_duration_since(last) < FALLBACK_WARN_INTERVAL
        {
            return false;
        }
        self.fallback_warned.insert(key, now);
        true
    }

    fn clear_fallback_warn(&mut self, serial: &str, route: WdaRoute, kind: FallbackWarnKind) {
        let (route_kind, port) = route.cache_key();
        self.fallback_warned
            .remove(&(serial.to_string(), route_kind, port, kind));
    }

    fn clear_session(&mut self, serial: &str, route: WdaRoute) {
        let key = Self::session_key(serial, route);
        self.sessions.remove(&key);
        self.snapshot_modes.remove(&key);
        self.configured_sessions
            .retain(|(s, k, p, _)| !(s == &key.0 && *k == key.1 && *p == key.2));
    }

    fn http_conn_slot(&mut self, serial: &str, route: WdaRoute, port: u16) -> Option<HttpConnSlot> {
        if !self.route_is_valid(serial, route) {
            return None;
        }
        let slot = self
            .http_conns
            .entry(Self::conn_key(serial, route, port))
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None)));
        Some(Arc::clone(slot))
    }

    fn record_probe(
        &mut self,
        serial: &str,
        epoch: u64,
        answer: Option<(u32, u32)>,
        error: Option<String>,
    ) {
        if parse_remote_ios_serial(serial).is_some()
            || (self.topology_epoch == epoch && self.connected_udids.contains(serial))
        {
            self.probes
                .insert(serial.to_string(), (Instant::now(), answer));
            match (answer, error) {
                (None, Some(msg)) => {
                    self.probe_errors.insert(serial.to_string(), msg);
                }
                _ => {
                    self.probe_errors.remove(serial);
                }
            }
        }
    }
}

fn state() -> &'static Mutex<WdaState> {
    static STATE: OnceLock<Mutex<WdaState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(WdaState::default()))
}

fn usbmuxd_addr() -> UsbmuxdAddr {
    match UsbmuxdAddr::from_env_var() {
        Ok(addr) => addr,
        Err(err) => {
            log::warn!(
                "ios_usb: invalid USBMUXD_SOCKET_ADDRESS ({err}); falling back to default usbmuxd socket"
            );
            UsbmuxdAddr::default()
        }
    }
}

fn should_warn_fallback(serial: &str, route: WdaRoute, kind: FallbackWarnKind) -> bool {
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .should_warn_fallback(serial, route, kind, Instant::now())
}

fn clear_fallback_warn(serial: &str, route: WdaRoute, kind: FallbackWarnKind) {
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear_fallback_warn(serial, route, kind);
}

fn http_conn_slot(serial: &str, route: WdaRoute, port: u16) -> Option<HttpConnSlot> {
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .http_conn_slot(serial, route, port)
}

/// Clear cached discovery probe for `serial` so the next scan re-checks immediately.
pub fn invalidate_probe(serial: &str) {
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    st.probes.remove(serial);
    st.probe_errors.remove(serial);
}

/// Fast async liveness check for a WDA-routed target (bypasses discovery probe
/// cache). Safe to `.await` from inside `rt().block_on(...)` (e.g. `share-ios`).
pub(crate) async fn probe_now_async(target: &WdaTarget) -> bool {
    let serial = target.serial();
    let route = resolve_wda_route(target);
    let (provider, ports) = match resolve_provider(serial, route, PROBE_TIMEOUT).await {
        Ok(resolved) => resolved,
        Err(err) => {
            log::debug!("ios_usb {serial}: probe_now resolve_provider failed: {err}");
            return false;
        }
    };
    let pool = http_conn_slot(serial, route, ports.http);
    match raw_wda_json_pooled(
        &*provider,
        pool.as_ref(),
        ports.http,
        "GET",
        "/status",
        None,
        PROBE_TIMEOUT,
    )
    .await
    {
        Ok(_) => true,
        Err(err) => {
            log::debug!("ios_usb {serial}: probe_now GET /status failed: {err}");
            false
        }
    }
}

/// Fast synchronous liveness check for a WDA-routed target (bypasses discovery
/// probe cache).
pub(crate) fn probe_now(target: &WdaTarget) -> bool {
    rt().block_on(probe_now_async(target))
}

/// Probe a remote EraMesh/Tailscale iOS WDA endpoint and return its pixel size
/// when reachable, or a human-actionable failure reason when unreachable.
pub(crate) fn probe_remote_endpoint_detailed(
    endpoint: &RemoteEndpoint,
) -> Result<(u32, u32), String> {
    let target = WdaTarget::from_remote_endpoint(endpoint)
        .ok_or_else(|| "endpoint is not a remote iOS WDA target".to_string())?;
    rt().block_on(probe_for_discovery_detailed_async(&target))
        .map_err(|err| {
            if err.is_empty() {
                format!(
                    "Remote iPhone WDA at {} is unreachable over {}. Verify WebDriverAgent (or `AgentScreen share-ios`) is running and reachable over the mesh.",
                    endpoint.addr_string(),
                    endpoint.network.label(),
                )
            } else {
                err
            }
        })
}

/// Outcome of trying to start an already-installed WDA runner over `idevice`.
pub(crate) enum IdeviceWdaStart {
    Started(WdaRunHandle),
    NotInstalled,
    Failed(String),
}

/// Outcome of starting an already-installed WDA runner whose Tokio task can be
/// both awaited and explicitly aborted by `wda.rs`.
pub(crate) enum ManagedIdeviceWdaStart {
    Started(tokio::task::JoinHandle<Result<(), IdeviceError>>),
    NotInstalled,
    Failed(String),
}

enum PreparedWda {
    Ready {
        provider: Arc<UsbmuxdProvider>,
        cfg: Box<TestConfig>,
    },
    NotInstalled,
    Failed(String),
}

struct WdaBootstrapListener;

impl XCUITestListener for WdaBootstrapListener {
    async fn initialization_for_ui_testing_did_fail(
        &mut self,
        description: &str,
    ) -> Result<(), IdeviceError> {
        Err(IdeviceError::UnexpectedResponse(format!(
            "UI testing initialization failed: {description}"
        )))
    }
}

async fn prepare_installed_wda(udid: &str) -> PreparedWda {
    let provider = match usb_provider_for(udid, CONNECT_TIMEOUT).await {
        Ok(p) => p,
        Err(e) => return PreparedWda::Failed(e),
    };
    let mut install_proxy = match InstallationProxyClient::connect(&*provider).await {
        Ok(c) => c,
        Err(e) => {
            let detail = match lockdown_pairing_note(&e) {
                Some(note) => format!("installation_proxy failed ({note}): {e}"),
                None => format!("installation_proxy failed: {e}"),
            };
            return PreparedWda::Failed(detail);
        }
    };
    let apps = match install_proxy.get_apps(Some("User"), None).await {
        Ok(a) => a,
        Err(e) => {
            return PreparedWda::Failed(format!("failed to list installed iOS apps: {e}"));
        }
    };
    let pairs: Vec<(String, String)> = apps
        .iter()
        .filter_map(|(bundle_id, val)| {
            let exec = val
                .as_dictionary()?
                .get("CFBundleExecutable")?
                .as_string()?
                .to_string();
            Some((bundle_id.clone(), exec))
        })
        .collect();
    let refs: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(b, e)| (b.as_str(), e.as_str()))
        .collect();
    let Some(runner_bundle_id) = select_installed_wda_bundle(&refs).map(ToOwned::to_owned) else {
        return PreparedWda::NotInstalled;
    };
    log::info!(
        "wda {udid}: found installed runner {runner_bundle_id}; launching via idevice XCTest"
    );
    let cfg = match TestConfig::from_installation_proxy(&mut install_proxy, &runner_bundle_id, None)
        .await
    {
        Ok(c) => c,
        Err(e) => {
            return PreparedWda::Failed(format!(
                "failed to build XCTest config for {runner_bundle_id}: {e}"
            ));
        }
    };
    drop(install_proxy);
    PreparedWda::Ready {
        provider,
        cfg: Box::new(cfg),
    }
}

/// Discover an already-installed `WebDriverAgentRunner` on USB iPhone `udid`
/// via `InstallationProxyClient` and launch it directly in pure Rust via
/// `XCUITestService::run_until_wda_ready` (zero `xcodebuild`, zero sudo).
/// Safe to `.await` inside `rt()` (used by `share-ios --start-wda`).
pub(crate) async fn start_installed_wda_async(
    udid: &str,
    readiness_timeout: Duration,
) -> IdeviceWdaStart {
    let (provider, cfg) = match prepare_installed_wda(udid).await {
        PreparedWda::Ready { provider, cfg } => (provider, *cfg),
        PreparedWda::NotInstalled => return IdeviceWdaStart::NotInstalled,
        PreparedWda::Failed(e) => return IdeviceWdaStart::Failed(e),
    };
    let service = XCUITestService::new(provider);
    match service.run_until_wda_ready(cfg, readiness_timeout).await {
        Ok(handle) => IdeviceWdaStart::Started(handle),
        Err(e) => IdeviceWdaStart::Failed(format!("idevice XCTest launch failed: {e}")),
    }
}

/// Start an already-installed `WebDriverAgentRunner` on USB iPhone `udid` and
/// return the spawned runner `JoinHandle` so `wda.rs` can both await unexpected
/// exit and abort it cleanly on `stop_for_device` / `shutdown_all`.
pub(crate) fn start_installed_wda_managed(
    udid: &str,
    readiness_timeout: Duration,
) -> ManagedIdeviceWdaStart {
    let udid_owned = udid.to_string();
    rt().block_on(async move {
        let (provider, cfg) = match prepare_installed_wda(&udid_owned).await {
            PreparedWda::Ready { provider, cfg } => (provider, *cfg),
            PreparedWda::NotInstalled => return ManagedIdeviceWdaStart::NotInstalled,
            PreparedWda::Failed(e) => return ManagedIdeviceWdaStart::Failed(e),
        };
        let runner_provider: Arc<dyn IdeviceProvider> = provider.clone();
        let task = tokio::spawn(async move {
            let service = XCUITestService::new(runner_provider);
            let mut listener = WdaBootstrapListener;
            Box::pin(service.run(cfg, &mut listener, None)).await
        });
        let deadline = Instant::now() + readiness_timeout;
        loop {
            if task.is_finished() {
                let result = match task.await {
                    Ok(res) => res,
                    Err(e) => {
                        return ManagedIdeviceWdaStart::Failed(format!(
                            "idevice XCTest task join failed: {e}"
                        ));
                    }
                };
                return match result {
                    Ok(()) => ManagedIdeviceWdaStart::Failed(
                        "idevice XCTest runner exited before WebDriverAgent answered".into(),
                    ),
                    Err(e) => {
                        ManagedIdeviceWdaStart::Failed(format!("idevice XCTest launch failed: {e}"))
                    }
                };
            }
            let last_err = match raw_wda_json(
                &*provider,
                DEFAULT_WDA_PORT,
                "GET",
                "/status",
                None,
                PROBE_TIMEOUT,
            )
            .await
            {
                Ok(_) => return ManagedIdeviceWdaStart::Started(task),
                Err(err) => err,
            };
            if Instant::now() >= deadline {
                task.abort();
                return ManagedIdeviceWdaStart::Failed(format!(
                    "idevice XCTest timed out waiting {}s for WebDriverAgent (last /status error: {last_err})",
                    readiness_timeout.as_secs()
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
}

/// Clear a pinned per-plug-in USB route for `udid` (called on disconnect).
pub(crate) fn clear_route(udid: &str) {
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .usb_routes
        .remove(&normalize_udid(udid));
}

/// Resolve or fix the per-plug-in route for a USB iPhone once from `ProductVersion`.
/// Once pinned to `IosCoreDevice` or `IosWda`, the route stays fixed until the
/// phone disconnects (Fable §2d).
fn resolve_usb_route(dev: &DiscoveredIos) -> PhoneRoute {
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&pinned) = st.usb_routes.get(&dev.udid) {
        return pinned;
    }
    if !dev.has_pair_record {
        return PhoneRoute::IosUsbPending;
    }
    let Some(ref raw_version) = dev.raw_version else {
        return PhoneRoute::IosUsbPending;
    };
    let chosen = if agent_screen_model::ios_coredevice::is_ios_27_or_later(raw_version) {
        PhoneRoute::IosCoreDevice
    } else {
        PhoneRoute::IosWda
    };
    st.usb_routes.insert(dev.udid.clone(), chosen);
    chosen
}

/// Discover physical iPhones/iPads connected over USB via `idevice`'s
/// `UsbmuxdConnection` + `LockdownClient`, fixing each plugged-in phone's route
/// (`IosUsbPending`, `IosCoreDevice` for iOS 27+, or `IosWda` for iOS 17–26).
///
/// Discovery is strictly read-only: never pairs, mounts DDI, starts WDA,
/// shells out to `xcrun devicectl`, or initializes CoreMediaIO (ADR 0037).
pub fn discover() -> Vec<PhoneInfo> {
    static DISCOVER_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = DISCOVER_SEQ.fetch_add(1, Ordering::Relaxed) + 1;

    let raw_devices = match discover_via_usbmux() {
        Ok((devices, attached)) => {
            // Before reading readiness below: a session on a replugged or
            // unplugged phone stops calling itself ready in this same pass.
            super::ios_cd::session::observe_usb(&attached);
            devices
        }
        Err(err) => {
            log::warn!("ios_usb: usbmuxd discovery failed: {err}");
            return Vec::new();
        }
    };

    let udids: BTreeSet<String> = raw_devices.iter().map(|d| d.udid.clone()).collect();
    {
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        st.publish_connected_udids(seq, udids);
        if st.last_discover_seq == seq {
            let epoch = st.topology_epoch;
            for dev in &raw_devices {
                if let Some(ref provider) = dev.provider
                    && st.connected_udids.contains(&dev.udid)
                {
                    st.usb_providers
                        .insert(dev.udid.clone(), (epoch, Arc::clone(provider)));
                }
            }
        }
    }

    rt().block_on(futures::future::join_all(raw_devices.into_iter().map(
        |dev| async move {
            let route = resolve_usb_route(&dev);
            // Leave unknown dimensions as `(0, 0)` when unavailable so
            // `Phones::sync` preserves any previously known resolution.
            let (available, status_note, screen_size) = match route {
                PhoneRoute::IosUsbPending => {
                    super::ios_cd::pair::note_discovered(&dev.udid, dev.locked);
                    let note = dev.pairing_note.or_else(|| {
                        Some(if dev.locked {
                            "Unlock your iPhone to connect over USB.".to_string()
                        } else {
                            "Unlock your iPhone and tap Trust This Computer to connect.".to_string()
                        })
                    });
                    (false, note, (0, 0))
                }
                PhoneRoute::IosCoreDevice => {
                    // Strictly bypass WDA on iOS 27+: never construct WdaTarget or probe port 8100.
                    let ready = super::ios_cd::is_ready(&dev.udid);
                    // Lockdown's size before the session is ready, so a
                    // Viewer opened now takes the phone's shape.
                    let dims = super::ios_cd::current_dims(&dev.udid)
                        .or_else(|| super::ios_cd::pair::screen_size(&dev.udid))
                        .unwrap_or((0, 0));
                    let note = if ready {
                        None
                    } else {
                        super::ios_cd::status_note(&dev.udid)
                            .or_else(|| Some("Open this iPhone to prepare USB control.".into()))
                    };
                    (ready, note, dims)
                }
                _ => {
                    if let Some(lock_note) = dev.pairing_note {
                        (false, Some(lock_note), (0, 0))
                    } else {
                        let target = WdaTarget::usb_wda(&dev.udid);
                        match probe_for_discovery_detailed_async(&target).await {
                            Ok(size) => (true, None, size),
                            Err(err) => {
                                log::debug!("ios_usb {}: WDA discovery probe failed: {err}", dev.udid);
                                (
                                    false,
                                    Some(
                                        "Connected over USB, but WebDriverAgent isn't running on this iPhone. Click Start USB Control in Agent Screen, or open iPhone Mirroring on this Mac."
                                            .to_string(),
                                    ),
                                    (0, 0),
                                )
                            }
                        }
                    }
                }
            };
            PhoneInfo {
                id: ios_usb_id(&dev.udid),
                platform: PhonePlatform::IosUsb,
                route,
                name: dev.name,
                serial: dev.udid,
                os_version: dev.os_version,
                screen_size,
                available,
                status_note,
                is_physical: true,
            }
        },
    )))
}

struct DiscoveredIos {
    udid: String,
    name: String,
    os_version: Option<String>,
    raw_version: Option<String>,
    has_pair_record: bool,
    locked: bool,
    pairing_note: Option<String>,
    provider: Option<Arc<UsbmuxdProvider>>,
}

struct LockdownMeta {
    class: Option<String>,
    name: Option<String>,
    version: Option<String>,
    has_pair_record: bool,
    locked: bool,
    pairing_note: Option<String>,
}

fn dedup_usb_devices_max_id(devices: Vec<UsbmuxdDevice>) -> Vec<UsbmuxdDevice> {
    let mut by_udid: HashMap<String, UsbmuxdDevice> = HashMap::new();
    for dev in devices {
        if dev.connection_type != Connection::Usb {
            continue;
        }
        let key = normalize_udid(&dev.udid);
        match by_udid.get(&key) {
            Some(existing) if existing.device_id >= dev.device_id => {}
            _ => {
                by_udid.insert(key, dev);
            }
        }
    }
    let mut out: Vec<UsbmuxdDevice> = by_udid.into_values().collect();
    out.sort_by_key(|a| normalize_udid(&a.udid));
    out
}

fn select_usb_device_for_udid(devices: Vec<UsbmuxdDevice>, udid: &str) -> Option<UsbmuxdDevice> {
    let want = normalize_udid(udid);
    devices
        .into_iter()
        .filter(|d| d.connection_type == Connection::Usb && normalize_udid(&d.udid) == want)
        .max_by_key(|d| d.device_id)
}

fn lockdown_pairing_note(err: &IdeviceError) -> Option<String> {
    match err {
        IdeviceError::InvalidHostID => {
            Some("Unlock your iPhone and tap Trust This Computer to connect.".to_string())
        }
        IdeviceError::DeviceLocked => Some("Unlock your iPhone to connect over USB.".to_string()),
        IdeviceError::UnknownErrorType(msg) => {
            let lower = msg.to_ascii_lowercase();
            if lower.contains("passwordprotected")
                || lower.contains("devicelocked")
                || lower.contains("device locked")
            {
                Some("Unlock your iPhone to connect over USB.".to_string())
            } else if lower.contains("invalidhostid")
                || lower.contains("userdeniedpairing")
                || lower.contains("pairing")
                || lower.contains("trust")
            {
                Some("Unlock your iPhone and tap Trust This Computer to connect.".to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// The USB iPhones discovery lists, and every USB attachment usbmuxd reports
/// (normalized UDID to `DeviceID`), listed or not.
type UsbmuxScan = (Vec<DiscoveredIos>, HashMap<String, u32>);

fn discover_via_usbmux() -> Result<UsbmuxScan, String> {
    rt().block_on(async {
        let addr = usbmuxd_addr();
        let mut mux = tokio::time::timeout(CONNECT_TIMEOUT, addr.connect(0))
            .await
            .map_err(|_| "usbmuxd connect timed out".to_string())?
            .map_err(|e| format!("usbmuxd connect failed: {e}"))?;
        let devices = tokio::time::timeout(CONNECT_TIMEOUT, mux.get_devices())
            .await
            .map_err(|_| "usbmuxd get_devices timed out".to_string())?
            .map_err(|e| format!("usbmuxd get_devices failed: {e}"))?;

        let usb_devices = dedup_usb_devices_max_id(devices);
        let attached: HashMap<String, u32> = usb_devices
            .iter()
            .map(|d| (normalize_udid(&d.udid), d.device_id))
            .collect();
        if usb_devices.is_empty() {
            return Ok((Vec::new(), attached));
        }

        let lookups = usb_devices.into_iter().map(|dev| {
            let addr = addr.clone();
            async move {
                let normalized_udid = normalize_udid(&dev.udid);
                let provider = Arc::new(dev.to_provider(addr, "agent-screen"));
                let meta = match tokio::time::timeout(
                    CONNECT_TIMEOUT,
                    read_lockdown_metadata(&provider, &normalized_udid),
                )
                .await
                {
                    Ok(res) => res,
                    Err(_) => Err("lockdown metadata timed out".to_string()),
                };
                (normalized_udid, provider, meta)
            }
        });
        let results = futures::future::join_all(lookups).await;

        let mut out = Vec::new();
        for (normalized_udid, provider, meta) in results {
            let route = WdaRoute::Usbmux {
                device_port: DEFAULT_WDA_PORT,
            };
            let meta = match meta {
                Ok(m) => {
                    clear_fallback_warn(&normalized_udid, route, FallbackWarnKind::LockdownError);
                    m
                }
                Err(err) => {
                    let lower = err.to_ascii_lowercase();
                    let is_locked = lower.contains("passwordprotected")
                        || lower.contains("devicelocked")
                        || lower.contains("device locked");
                    let is_trust = lower.contains("invalidhostid")
                        || lower.contains("userdeniedpairing")
                        || lower.contains("pairing")
                        || lower.contains("trust");
                    if is_locked || is_trust {
                        LockdownMeta {
                            class: Some("iPhone".to_string()),
                            name: None,
                            version: None,
                            has_pair_record: false,
                            locked: is_locked,
                            pairing_note: Some(if is_locked {
                                "Unlock your iPhone to connect over USB.".to_string()
                            } else {
                                "Unlock your iPhone and tap Trust This Computer to connect."
                                    .to_string()
                            }),
                        }
                    } else {
                        if should_warn_fallback(
                            &normalized_udid,
                            route,
                            FallbackWarnKind::LockdownError,
                        ) {
                            log::warn!(
                                "ios_usb {normalized_udid}: skipping USB device because lockdown metadata failed: {err}"
                            );
                        }
                        continue;
                    }
                }
            };
            if let Some(cls) = meta.class.as_deref()
                && !matches!(cls, "iPhone" | "iPad")
            {
                continue;
            }
            if meta.class.is_none() && meta.has_pair_record && !meta.locked {
                continue;
            }
            let short: String = normalized_udid.chars().take(8).collect();
            let display_name = meta.name.unwrap_or_else(|| format!("iPhone ({short})"));
            let raw_version = meta.version.clone();
            let os_version = match (meta.class.as_deref(), meta.version) {
                (Some("iPad"), Some(v)) => Some(format!("iPadOS {v}")),
                (Some("iPad"), None) => Some("iPadOS".to_string()),
                (_, Some(v)) => Some(format!("iOS {v}")),
                _ => None,
            };
            out.push(DiscoveredIos {
                udid: normalized_udid,
                name: display_name,
                os_version,
                raw_version,
                has_pair_record: meta.has_pair_record,
                locked: meta.locked,
                pairing_note: meta.pairing_note,
                provider: Some(provider),
            });
        }
        Ok((out, attached))
    })
}

async fn read_lockdown_string(
    lockdown: &mut LockdownClient,
    key: &str,
) -> Result<Option<String>, IdeviceError> {
    let val = lockdown.get_value(Some(key), None).await?;
    Ok(val.as_string().map(ToOwned::to_owned))
}

/// The screen's portrait size in pixels. The CoreDevice video stream pads
/// it to whole coding blocks and says nothing of the padding, so this is
/// where the Viewer learns which part of a frame is the screen.
async fn read_lockdown_screen_size(
    lockdown: &mut LockdownClient,
) -> Result<Option<(u32, u32)>, IdeviceError> {
    const DOMAIN: &str = "com.apple.mobile.iTunes";
    let w = lockdown
        .get_value(Some("ScreenWidth"), Some(DOMAIN))
        .await?;
    let h = lockdown
        .get_value(Some("ScreenHeight"), Some(DOMAIN))
        .await?;
    let px = |v: &plist::Value| v.as_unsigned_integer().and_then(|n| u32::try_from(n).ok());
    Ok(px(&w).zip(px(&h)).filter(|&(w, h)| w > 0 && h > 0))
}

async fn read_lockdown_metadata(
    provider: &UsbmuxdProvider,
    udid: &str,
) -> Result<LockdownMeta, String> {
    let route = WdaRoute::Usbmux {
        device_port: DEFAULT_WDA_PORT,
    };
    let mut lockdown = LockdownClient::connect(provider)
        .await
        .map_err(|e| format!("lockdown connect failed: {e}"))?;
    let class = match read_lockdown_string(&mut lockdown, "DeviceClass").await {
        Ok(v) => v,
        Err(err) => {
            if should_warn_fallback(udid, route, FallbackWarnKind::LockdownError) {
                log::warn!("ios_usb {udid}: lockdown DeviceClass query failed: {err}");
            }
            None
        }
    };
    let mut name_err = None;
    let mut name = match read_lockdown_string(&mut lockdown, "DeviceName").await {
        Ok(v) => v,
        Err(err) => {
            name_err = Some(err);
            None
        }
    };
    let mut version_err = None;
    let mut version = match read_lockdown_string(&mut lockdown, "ProductVersion").await {
        Ok(v) => v,
        Err(err) => {
            version_err = Some(err);
            None
        }
    };
    let (has_pair_record, locked, pairing_note) = match provider.get_pairing_file().await {
        Ok(pair) => {
            clear_fallback_warn(udid, route, FallbackWarnKind::LockdownPairing);
            match lockdown.start_session(&pair).await {
                Ok(_) => {
                    if name.is_none() {
                        match read_lockdown_string(&mut lockdown, "DeviceName").await {
                            Ok(v) => {
                                name = v;
                                name_err = None;
                            }
                            Err(err) => name_err = Some(err),
                        }
                    }
                    if version.is_none() {
                        match read_lockdown_string(&mut lockdown, "ProductVersion").await {
                            Ok(v) => {
                                version = v;
                                version_err = None;
                            }
                            Err(err) => version_err = Some(err),
                        }
                    }
                    if super::ios_cd::pair::screen_size(udid).is_none() {
                        match read_lockdown_screen_size(&mut lockdown).await {
                            Ok(Some(size)) => super::ios_cd::pair::note_screen_size(udid, size),
                            Ok(None) => {}
                            Err(err) => {
                                log::warn!(
                                    "ios_usb {udid}: lockdown screen size read failed: {err}"
                                )
                            }
                        }
                    }
                    if (name_err.is_some() || version_err.is_some())
                        && should_warn_fallback(udid, route, FallbackWarnKind::LockdownError)
                    {
                        log::warn!(
                            "ios_usb {udid}: lockdown metadata read errors after session start (DeviceName: {:?}, ProductVersion: {:?})",
                            name_err.as_ref().map(ToString::to_string),
                            version_err.as_ref().map(ToString::to_string),
                        );
                    }
                    if let Err(err) = lockdown.stop_session().await {
                        log::warn!("ios_usb {udid}: lockdown stop_session failed: {err}");
                    }
                    (true, false, None)
                }
                Err(err) => {
                    let note = lockdown_pairing_note(&err);
                    let is_locked = matches!(
                        err,
                        IdeviceError::DeviceLocked | IdeviceError::PasswordProtected
                    ) || note
                        .as_deref()
                        .is_some_and(|n| n.contains("Unlock your iPhone to connect"));
                    let is_invalid_host = matches!(err, IdeviceError::InvalidHostID);
                    if note.is_none()
                        && should_warn_fallback(udid, route, FallbackWarnKind::LockdownError)
                    {
                        log::warn!("ios_usb {udid}: lockdown start_session failed: {err}");
                    }
                    (!is_invalid_host, is_locked, note)
                }
            }
        }
        Err(err) => {
            if should_warn_fallback(udid, route, FallbackWarnKind::LockdownPairing) {
                log::warn!(
                    "ios_usb {udid}: could not read pairing record ({err}); marking device as needing trust"
                );
            }
            (
                false,
                false,
                Some("Unlock your iPhone and tap Trust This Computer to connect.".to_string()),
            )
        }
    };
    Ok(LockdownMeta {
        class,
        name,
        version,
        has_pair_record,
        locked,
        pairing_note,
    })
}

fn parse_local_port(url: &str) -> Option<u16> {
    let stripped = url
        .trim()
        .strip_prefix("http://")
        .or_else(|| url.trim().strip_prefix("https://"))
        .unwrap_or(url.trim());
    let host_port = stripped.split('/').next()?;
    let (_, port_str) = host_port.rsplit_once(':')?;
    port_str.parse().ok()
}

fn resolve_wda_route(target: &WdaTarget) -> WdaRoute {
    let serial = target.serial();
    if let Some(RemoteIosTarget {
        http_port,
        mjpeg_port,
        ..
    }) = parse_remote_ios_serial(serial)
    {
        return WdaRoute::RemoteTcp {
            http_port,
            mjpeg_port,
        };
    }
    let usbmux_default = WdaRoute::Usbmux {
        device_port: DEFAULT_WDA_PORT,
    };
    if let Ok(url) = std::env::var("AGENTSCREEN_WDA_URL")
        && !url.trim().is_empty()
    {
        if let Some(port) = parse_local_port(&url) {
            let st = state().lock().unwrap_or_else(|e| e.into_inner());
            if st.allows_shared_port_for(serial) {
                return WdaRoute::SharedTcp {
                    port,
                    epoch: st.topology_epoch,
                };
            }
            drop(st);
            if should_warn_fallback(serial, usbmux_default, FallbackWarnKind::EnvOverride) {
                log::warn!(
                    "ios_usb {serial}: ignoring AGENTSCREEN_WDA_URL={url} because multiple USB iPhones are connected; using per-device usbmuxd"
                );
            }
        } else if should_warn_fallback(serial, usbmux_default, FallbackWarnKind::EnvOverride) {
            log::warn!(
                "ios_usb {serial}: ignoring malformed AGENTSCREEN_WDA_URL={url:?}; falling back to usbmuxd port {DEFAULT_WDA_PORT}"
            );
        }
    }
    usbmux_default
}

fn ensure_route_valid(serial: &str, route: WdaRoute) -> Result<(), String> {
    if state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .route_is_valid(serial, route)
    {
        Ok(())
    } else {
        Err("iPhone USB connection list changed; refusing shared WDA port".into())
    }
}

async fn query_usb_provider_at(
    addr: &UsbmuxdAddr,
    udid: &str,
    timeout: Duration,
) -> Result<Arc<UsbmuxdProvider>, String> {
    let mut mux = tokio::time::timeout(timeout, addr.connect(0))
        .await
        .map_err(|_| "usbmuxd connect timed out".to_string())?
        .map_err(|e| format!("usbmuxd connect failed: {e}"))?;
    let devices = tokio::time::timeout(timeout, mux.get_devices())
        .await
        .map_err(|_| "usbmuxd list devices timed out".to_string())?
        .map_err(|e| format!("usbmuxd list devices failed: {e}"))?;
    let dev = select_usb_device_for_udid(devices, udid)
        .ok_or_else(|| format!("iPhone {udid} is not connected over USB"))?;
    Ok(Arc::new(dev.to_provider(addr.clone(), "agent-screen")))
}

fn invalidate_usb_provider(udid: &str) {
    let key = normalize_udid(udid);
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .usb_providers
        .remove(&key);
}

fn cache_usb_provider(udid: &str, expected_epoch: u64, provider: Arc<UsbmuxdProvider>) {
    let key = normalize_udid(udid);
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    if st.topology_epoch == expected_epoch
        && (st.connected_udids.is_empty() || st.connected_udids.contains(&key))
    {
        st.usb_providers.insert(key, (expected_epoch, provider));
    }
}

async fn usb_provider_for_cached(
    udid: &str,
    timeout: Duration,
) -> Result<(Arc<UsbmuxdProvider>, UsbmuxdAddr, bool), String> {
    let addr = usbmuxd_addr();
    let key = normalize_udid(udid);
    let epoch_before = {
        let st = state().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((epoch, cached)) = st.usb_providers.get(&key)
            && *epoch == st.topology_epoch
        {
            return Ok((Arc::clone(cached), cached.addr.clone(), true));
        }
        st.topology_epoch
    };
    let fresh = query_usb_provider_at(&addr, udid, timeout).await?;
    cache_usb_provider(udid, epoch_before, Arc::clone(&fresh));
    Ok((fresh, addr, false))
}

#[derive(Debug)]
struct CachedUsbProvider {
    udid: String,
    addr: UsbmuxdAddr,
    timeout: Duration,
    current: Arc<Mutex<Arc<UsbmuxdProvider>>>,
    from_cache: bool,
    sync_global_cache: bool,
}

impl CachedUsbProvider {
    fn new(
        udid: String,
        addr: UsbmuxdAddr,
        timeout: Duration,
        provider: Arc<UsbmuxdProvider>,
        from_cache: bool,
        sync_global_cache: bool,
    ) -> Self {
        Self {
            udid,
            addr,
            timeout,
            current: Arc::new(Mutex::new(provider)),
            from_cache,
            sync_global_cache,
        }
    }
}

impl IdeviceProvider for CachedUsbProvider {
    fn connect(
        &self,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Idevice, IdeviceError>> + Send>> {
        let udid = self.udid.clone();
        let addr = self.addr.clone();
        let timeout = self.timeout;
        let current = Arc::clone(&self.current);
        let from_cache = self.from_cache;
        let sync_global_cache = self.sync_global_cache;
        Box::pin(async move {
            let initial = Arc::clone(&current.lock().unwrap_or_else(|e| e.into_inner()));
            match initial.connect(port).await {
                Ok(idev) => Ok(idev),
                Err(err) => {
                    let is_conn_refused = matches!(
                        err,
                        IdeviceError::Usbmuxd(
                            idevice::usbmuxd::errors::UsbmuxdError::ConnectionRefused
                        )
                    );
                    if !from_cache && is_conn_refused {
                        return Err(err);
                    }
                    let epoch_before = if sync_global_cache {
                        invalidate_usb_provider(&udid);
                        state()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .topology_epoch
                    } else {
                        0
                    };
                    let fresh = match query_usb_provider_at(&addr, &udid, timeout).await {
                        Ok(fresh) => fresh,
                        Err(refresh_err) => {
                            log::warn!(
                                "ios_usb {udid}: usbmuxd connect on port {port} failed ({err}); provider refresh also failed ({refresh_err})"
                            );
                            return Err(err);
                        }
                    };
                    if sync_global_cache {
                        cache_usb_provider(&udid, epoch_before, Arc::clone(&fresh));
                    }
                    let same_device = fresh.device_id == initial.device_id;
                    *current.lock().unwrap_or_else(|e| e.into_inner()) = Arc::clone(&fresh);
                    if is_conn_refused && same_device {
                        return Err(err);
                    }
                    if !same_device {
                        log::info!(
                            "ios_usb {udid}: usbmuxd device_id updated {} -> {} after connect error ({err}); retrying port {port}",
                            initial.device_id,
                            fresh.device_id
                        );
                    } else {
                        log::warn!(
                            "ios_usb {udid}: usbmuxd connect on port {port} failed ({err}); retrying on device_id {}",
                            fresh.device_id
                        );
                    }
                    fresh.connect(port).await
                }
            }
        })
    }

    fn label(&self) -> &str {
        "agent-screen"
    }

    fn get_pairing_file(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
        let provider = Arc::clone(&self.current.lock().unwrap_or_else(|e| e.into_inner()));
        provider.get_pairing_file()
    }
}

/// Resolve a cached (per `topology_epoch`) or fresh `UsbmuxdProvider` bound to
/// USB iPhone `udid`, picking the highest `device_id` when `usbmuxd`
/// momentarily reports a stale entry after rapid unplug/replug.
pub(crate) async fn usb_provider_for(
    udid: &str,
    timeout: Duration,
) -> Result<Arc<UsbmuxdProvider>, String> {
    let (provider, _, _) = usb_provider_for_cached(udid, timeout).await?;
    Ok(provider)
}

async fn resolve_provider(
    serial: &str,
    route: WdaRoute,
    timeout: Duration,
) -> Result<(Arc<dyn IdeviceProvider>, WdaPorts), String> {
    ensure_route_valid(serial, route)?;
    match route {
        WdaRoute::RemoteTcp {
            http_port,
            mjpeg_port,
        } => {
            let target = parse_remote_ios_serial(serial)
                .ok_or_else(|| format!("invalid remote iOS serial: {serial}"))?;
            let ports = WdaPorts {
                http: http_port,
                mjpeg: mjpeg_port,
            };
            let provider = Arc::new(TcpWdaProvider {
                host: target.host,
                connect_timeout: timeout,
                label: format!("remote-wda:{serial}"),
            });
            Ok((provider, ports))
        }
        WdaRoute::SharedTcp { port, .. } => {
            let ports = WdaPorts {
                http: port,
                mjpeg: DEFAULT_MJPEG_PORT,
            };
            let provider = Arc::new(TcpWdaProvider {
                host: "127.0.0.1".to_string(),
                connect_timeout: timeout,
                label: format!("shared-wda:{port}"),
            });
            Ok((provider, ports))
        }
        WdaRoute::Usbmux { device_port } => {
            let (provider, addr, from_cache) = usb_provider_for_cached(serial, timeout).await?;
            let cached = Arc::new(CachedUsbProvider::new(
                serial.to_string(),
                addr,
                timeout,
                provider,
                from_cache,
                true,
            ));
            Ok((
                cached,
                WdaPorts {
                    http: device_port,
                    mjpeg: DEFAULT_MJPEG_PORT,
                },
            ))
        }
    }
}

#[cfg(test)]
fn probe_for_discovery(serial: &str) -> Option<(u32, u32)> {
    let target = WdaTarget::from_wda_serial(serial);
    rt().block_on(probe_for_discovery_detailed_async(&target))
        .ok()
}

async fn probe_for_discovery_detailed_async(target: &WdaTarget) -> Result<(u32, u32), String> {
    let serial = target.serial();
    let epoch = {
        let st = state().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, answer)) = st.probes.get(serial)
            && at.elapsed() < PROBE_TTL
        {
            return match *answer {
                Some(dims) => Ok(dims),
                None => Err(st.probe_errors.get(serial).cloned().unwrap_or_default()),
            };
        }
        st.topology_epoch
    };

    let route = resolve_wda_route(target);
    let result = probe_wda_dimensions_detailed(serial, route, PROBE_TIMEOUT).await;
    let (answer, err) = match &result {
        Ok(dims) => (Some(*dims), None),
        Err(msg) => (None, Some(msg.clone())),
    };

    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_probe(serial, epoch, answer, err);
    result
}

fn wda_session_settings_payload(route: WdaRoute) -> Value {
    let quality = if matches!(route, WdaRoute::RemoteTcp { .. }) {
        30
    } else {
        35
    };
    json!({
        "settings": {
            "waitForIdleTimeout": 0,
            "animationCoolOffTimeout": 0,
            "maxTypingFrequency": 1000,
            "snapshotMaxDepth": SNAPSHOT_INTERACTIVE_DEPTH,
            "snapshotMaxChildren": SNAPSHOT_INTERACTIVE_CHILDREN,
            "shouldUseCompactResponses": true,
            "mjpegServerFramerate": 60,
            "mjpegScalingFactor": 100,
            "mjpegServerScreenshotQuality": quality,
            "mjpegFixOrientation": false,
        }
    })
}

fn wda_snapshot_limits_payload(mode: SnapshotMode) -> Value {
    let (depth, children) = match mode {
        SnapshotMode::Interactive => (SNAPSHOT_INTERACTIVE_DEPTH, SNAPSHOT_INTERACTIVE_CHILDREN),
        SnapshotMode::FullTree => (SNAPSHOT_FULL_TREE_DEPTH, SNAPSHOT_FULL_TREE_CHILDREN),
    };
    json!({
        "settings": {
            "snapshotMaxDepth": depth,
            "snapshotMaxChildren": children,
        }
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "one call site passes each value it already holds"
)]
async fn set_wda_snapshot_mode(
    serial: &str,
    route: WdaRoute,
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    mode: SnapshotMode,
    timeout: Duration,
) -> Result<bool, WdaHttpError> {
    if sid.is_empty() {
        return Ok(false);
    }
    let payload = wda_snapshot_limits_payload(mode);
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/appium/settings"),
        Some(&payload),
        timeout,
    )
    .await?;
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_snapshot_mode(serial, route, mode);
    Ok(true)
}

async fn apply_session_settings_if_needed(
    serial: &str,
    route: WdaRoute,
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    if sid.is_empty() {
        return Ok(());
    }
    let already_configured = state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_session_configured(serial, route, sid);
    if already_configured {
        return Ok(());
    }
    let payload = wda_session_settings_payload(route);
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/appium/settings"),
        Some(&payload),
        timeout,
    )
    .await?;
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .mark_session_configured(serial, route, sid);
    Ok(())
}

/// Ensure an active WDA session exists for `serial` and has our low-latency /
/// 60 FPS MJPEG settings applied before port 9100 streaming begins.
/// Reuses any existing `sessionId` reported by `GET /status` without killing it;
/// only calls `POST /session` if `/status` reports no `sessionId`.
pub(crate) async fn ensure_mjpeg_tuned_async(serial: &str) {
    let target = WdaTarget::from_wda_serial(serial);
    let route = resolve_wda_route(&target);
    let (provider, ports) = match resolve_provider(serial, route, PROBE_TIMEOUT).await {
        Ok(resolved) => resolved,
        Err(err) => {
            log::warn!(
                "ios_usb {serial}: skipping WDA MJPEG tuning because resolve_provider failed: {err}"
            );
            return;
        }
    };
    let pool = http_conn_slot(serial, route, ports.http);
    let cached_sid = state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .sessions
        .get(&WdaState::session_key(serial, route))
        .cloned();
    let sid = if let Some(sid) = cached_sid {
        sid
    } else {
        let status_sid = match raw_wda_json_pooled(
            &*provider,
            pool.as_ref(),
            ports.http,
            "GET",
            "/status",
            None,
            PROBE_TIMEOUT,
        )
        .await
        {
            Ok(status) => status
                .get("sessionId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            Err(err) => {
                log::warn!(
                    "ios_usb {serial}: GET /status failed before MJPEG tuning ({err}); creating fresh WDA session"
                );
                None
            }
        };
        if let Some(sid) = status_sid {
            state()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .record_session(serial, route, sid.clone());
            sid
        } else {
            match force_new_session_id_with_pool(
                serial,
                route,
                &*provider,
                pool.as_ref(),
                ports.http,
            )
            .await
            {
                Ok(sid) => sid,
                Err(err) => {
                    log::warn!(
                        "ios_usb {serial}: failed to create WDA session for MJPEG tuning: {err}"
                    );
                    return;
                }
            }
        }
    };
    if let Err(err) = apply_session_settings_if_needed(
        serial,
        route,
        &*provider,
        pool.as_ref(),
        ports.http,
        &sid,
        PROBE_TIMEOUT,
    )
    .await
    {
        log::warn!(
            "ios_usb {serial}: failed to apply WDA session settings for {sid} before MJPEG stream: {err}"
        );
    }
}

async fn probe_wda_dimensions_detailed(
    serial: &str,
    route: WdaRoute,
    timeout: Duration,
) -> Result<(u32, u32), String> {
    let (provider, ports) = resolve_provider(serial, route, timeout).await?;
    let pool = http_conn_slot(serial, route, ports.http);
    let status = raw_wda_json_pooled(
        &*provider,
        pool.as_ref(),
        ports.http,
        "GET",
        "/status",
        None,
        timeout,
    )
    .await
    .map_err(|e| e.message)?;
    // Cache and tune existing sessionId if WDA already has one, but NEVER mutate
    // WDA with `POST /session` during passive discovery.
    if let Some(sid) = status
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        match apply_session_settings_if_needed(
            serial,
            route,
            &*provider,
            pool.as_ref(),
            ports.http,
            sid,
            timeout,
        )
        .await
        {
            Ok(()) => {
                state()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .record_session(serial, route, sid.to_string());
            }
            Err(err) => {
                log::warn!(
                    "ios_usb {serial}: failed to apply WDA session settings during discovery probe for {sid}: {err}"
                );
            }
        }
    }
    // Once standalone `GET /status` succeeded, reuse cached display metrics so
    // steady-state discovery polls make zero main-thread WDA calls.
    {
        let st = state().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&(pw, ph, scale)) = st.metrics.get(&WdaState::session_key(serial, route))
            && pw > 0.0
            && ph > 0.0
        {
            return Ok(((pw * scale).round() as u32, (ph * scale).round() as u32));
        }
    }
    // Single canonical metrics path: `.withoutSession.standalone` `GET /wda/screens`
    // (off WDA main thread, 0 AX snapshots, ~2-5 ms).
    match query_wda_screens(&*provider, pool.as_ref(), ports.http, timeout).await {
        Ok((pw, ph, scale)) => {
            state()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .record_metric(serial, route, (pw, ph, scale));
            Ok(((pw * scale).round() as u32, (ph * scale).round() as u32))
        }
        Err(err) => {
            log::warn!("ios_usb {serial}: GET /wda/screens failed during discovery: {err}");
            Err(format!("WDA /wda/screens failed: {err}"))
        }
    }
}

async fn ensure_session_id(
    serial: &str,
    route: WdaRoute,
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
) -> Result<String, String> {
    ensure_route_valid(serial, route)?;
    let cached_sid = state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .sessions
        .get(&WdaState::session_key(serial, route))
        .cloned();
    if let Some(sid) = cached_sid {
        if let Err(err) = apply_session_settings_if_needed(
            serial,
            route,
            provider,
            pool,
            port,
            &sid,
            HTTP_TIMEOUT,
        )
        .await
        {
            log::warn!(
                "ios_usb {serial}: failed to apply WDA session settings for cached session {sid}: {err}"
            );
        }
        return Ok(sid);
    }
    match raw_wda_json_pooled(provider, pool, port, "GET", "/status", None, HTTP_TIMEOUT).await {
        Ok(status) => {
            if let Some(sid) = status
                .get("sessionId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let sid = sid.to_string();
                state()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .record_session(serial, route, sid.clone());
                if let Err(err) = apply_session_settings_if_needed(
                    serial,
                    route,
                    provider,
                    pool,
                    port,
                    &sid,
                    HTTP_TIMEOUT,
                )
                .await
                {
                    log::warn!(
                        "ios_usb {serial}: failed to apply WDA session settings for status session {sid}: {err}"
                    );
                }
                return Ok(sid);
            }
        }
        Err(err) => {
            log::warn!(
                "ios_usb {serial}: GET /status failed while resolving session ({err}); creating fresh WDA session"
            );
        }
    }
    force_new_session_id_with_pool(serial, route, provider, pool, port).await
}

async fn force_new_session_id_with_pool(
    serial: &str,
    route: WdaRoute,
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
) -> Result<String, String> {
    ensure_route_valid(serial, route)?;
    let sid = wda_start_session(provider, pool, port, HTTP_TIMEOUT)
        .await
        .map_err(|e| format!("WDA start_session failed: {e}"))?;
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_session(serial, route, sid.clone());
    if let Err(err) =
        apply_session_settings_if_needed(serial, route, provider, pool, port, &sid, HTTP_TIMEOUT)
            .await
    {
        log::warn!(
            "ios_usb {serial}: failed to apply WDA session settings for new session {sid}: {err}"
        );
    }
    Ok(sid)
}

fn clear_session(serial: &str, route: WdaRoute) {
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    st.clear_session(serial, route);
}

async fn wda_scale(
    serial: &str,
    route: WdaRoute,
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
) -> Result<(f64, f64), WdaHttpError> {
    {
        let st = state().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&(pw, ph, scale)) = st.metrics.get(&WdaState::session_key(serial, route))
            && pw > 0.0
            && ph > 0.0
        {
            return Ok((scale, scale));
        }
    }
    match query_wda_screens(provider, pool, port, PROBE_TIMEOUT).await {
        Ok((pw, ph, scale)) => {
            state()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .record_metric(serial, route, (pw, ph, scale));
            Ok((scale, scale))
        }
        Err(err) => {
            log::warn!(
                "ios_usb {serial}: GET /wda/screens failed while resolving point scale: {err}"
            );
            Err(err)
        }
    }
}

fn parse_wda_screens_value(val: &Value) -> Result<(f64, f64, f64), String> {
    let screens = val
        .get("value")
        .and_then(Value::as_array)
        .ok_or_else(|| "/wda/screens missing value array".to_string())?;
    let main = screens
        .iter()
        .find(|entry| entry.get("isMain").and_then(Value::as_bool) == Some(true))
        .ok_or_else(|| "/wda/screens missing main screen (isMain=true)".to_string())?;
    let scale = main
        .get("scale")
        .and_then(Value::as_f64)
        .ok_or_else(|| "/wda/screens main screen missing numeric scale".to_string())?;
    let bounds = main
        .get("bounds")
        .ok_or_else(|| "/wda/screens main screen missing bounds".to_string())?;
    let px_w = bounds
        .get("width")
        .and_then(Value::as_f64)
        .ok_or_else(|| "/wda/screens main screen missing bounds.width".to_string())?;
    let px_h = bounds
        .get("height")
        .and_then(Value::as_f64)
        .ok_or_else(|| "/wda/screens main screen missing bounds.height".to_string())?;
    if px_w > 0.0 && px_h > 0.0 && (1.0..=4.0).contains(&scale) {
        Ok((px_w / scale, px_h / scale, scale))
    } else {
        Err(format!(
            "/wda/screens out-of-range metrics (width={px_w}, height={px_h}, scale={scale})"
        ))
    }
}

async fn query_wda_screens(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    timeout: Duration,
) -> Result<(f64, f64, f64), WdaHttpError> {
    let val =
        raw_wda_json_pooled(provider, pool, port, "GET", "/wda/screens", None, timeout).await?;
    parse_wda_screens_value(&val).map_err(WdaHttpError::other)
}

#[derive(Debug)]
struct WdaHttpError {
    status: Option<u16>,
    message: String,
    timed_out: bool,
}

impl std::fmt::Display for WdaHttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl WdaHttpError {
    fn other(message: impl Into<String>) -> Self {
        Self {
            status: None,
            message: message.into(),
            timed_out: false,
        }
    }

    fn is_code_41(&self) -> bool {
        is_wda_locked_error(&self.message)
    }

    fn is_stale_session(&self) -> bool {
        !self.timed_out && !self.is_code_41() && is_stale_session_msg(&self.message)
    }
}

fn is_wda_locked_error(msg: &str) -> bool {
    msg.contains("Not authorized for performing UI testing actions") || msg.contains("Code=41")
}

fn is_stale_session_msg(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("invalid session")
        || lower.contains("session does not exist")
        || lower.contains("no such session")
        || lower.contains("local.pid.0")
}

fn extract_wda_error_message(val: &Value) -> Option<String> {
    let inner = val.get("value")?;
    match inner {
        Value::Object(obj) => {
            let err = obj.get("error").and_then(Value::as_str);
            let msg = obj.get("message").and_then(Value::as_str);
            match (err, msg) {
                (Some(e), Some(m)) if !e.is_empty() && !m.is_empty() => Some(format!("{e}: {m}")),
                (_, Some(m)) if !m.is_empty() => Some(m.to_string()),
                (Some(e), _) if !e.is_empty() => Some(e.to_string()),
                _ => Some(inner.to_string()),
            }
        }
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

fn try_decode_chunked_with_len(
    data: &[u8],
    max_bytes: usize,
) -> Result<Option<(Vec<u8>, usize)>, String> {
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        let Some(line_rel) = data[i..].windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let line = std::str::from_utf8(&data[i..i + line_rel])
            .map_err(|_| "invalid UTF-8 in chunk size line".to_string())?;
        let size_hex = line.split(';').next().unwrap_or("").trim();
        if size_hex.is_empty() {
            return Err("empty chunk size".to_string());
        }
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("invalid chunk size '{size_hex}'"))?;
        i += line_rel + 2;
        if size == 0 {
            if data[i..].starts_with(b"\r\n") {
                return Ok(Some((out, i + 2)));
            }
            if data[i..].len() < 2 {
                return Ok(None);
            }
            if let Some(pos) = data[i..].windows(4).position(|w| w == b"\r\n\r\n") {
                return Ok(Some((out, i + pos + 4)));
            }
            return Ok(None);
        }
        if out.len().saturating_add(size) > max_bytes {
            return Err(format!("chunked response exceeds {max_bytes} bytes"));
        }
        let Some(chunk_end) = i.checked_add(size).and_then(|e| e.checked_add(2)) else {
            return Err("chunk size overflow".to_string());
        };
        if data.len() < chunk_end {
            return Ok(None);
        }
        if &data[i + size..chunk_end] != b"\r\n" {
            return Err("missing CRLF after chunk data".to_string());
        }
        out.extend_from_slice(&data[i..i + size]);
        i = chunk_end;
    }
}

#[derive(Debug)]
enum WdaRoundtripError {
    Io(WdaHttpError),
    Http(WdaHttpError),
    HttpWithReusable(WdaHttpError, bool),
}

async fn send_and_recv_wda_json(
    idev: &mut Idevice,
    wire: &[u8],
    path: &str,
) -> Result<(Value, bool), WdaRoundtripError> {
    idev.send_raw(wire).await.map_err(|e| {
        WdaRoundtripError::Io(WdaHttpError::other(format!(
            "WDA write failed on {path}: {e}"
        )))
    })?;

    let mut resp = Vec::new();
    let mut header_end: Option<usize> = None;
    let mut content_len: Option<usize> = None;
    let mut is_chunked = false;
    let mut is_http_10 = false;
    let mut peer_wants_close = false;
    let mut peer_wants_keep_alive = false;
    let mut decoded_chunked: Option<(Vec<u8>, usize)> = None;
    let mut saw_eof = false;

    loop {
        let chunk = idev.read_any(8192).await.map_err(|e| {
            WdaRoundtripError::Io(WdaHttpError::other(format!(
                "WDA read failed on {path}: {e}"
            )))
        })?;
        if chunk.is_empty() {
            saw_eof = true;
            break;
        }
        resp.extend_from_slice(&chunk);
        if header_end.is_none() {
            if let Some(pos) = resp.windows(4).position(|w| w == b"\r\n\r\n") {
                let he = pos + 4;
                header_end = Some(he);
                let head = String::from_utf8_lossy(&resp[..pos]);
                let status_line = head.lines().next().unwrap_or("");
                is_http_10 = status_line.trim_start().starts_with("HTTP/1.0");
                for line in head.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        let key = k.trim();
                        if key.eq_ignore_ascii_case("transfer-encoding") {
                            if v.split(',')
                                .any(|tok| tok.trim().eq_ignore_ascii_case("chunked"))
                            {
                                is_chunked = true;
                            }
                        } else if key.eq_ignore_ascii_case("content-length") {
                            if content_len.is_none() {
                                let raw_len = v.trim();
                                let parsed = raw_len.parse::<usize>().map_err(|e| {
                                    WdaRoundtripError::Http(WdaHttpError::other(format!(
                                        "malformed WDA Content-Length '{raw_len}' on {path}: {e}"
                                    )))
                                })?;
                                content_len = Some(parsed);
                            }
                        } else if key.eq_ignore_ascii_case("connection") {
                            for tok in v.split(',') {
                                let t = tok.trim();
                                if t.eq_ignore_ascii_case("close") {
                                    peer_wants_close = true;
                                } else if t.eq_ignore_ascii_case("keep-alive") {
                                    peer_wants_keep_alive = true;
                                }
                            }
                        }
                    }
                }
                if !is_chunked
                    && let Some(cl) = content_len
                    && cl > MAX_WDA_RESPONSE_BYTES
                {
                    return Err(WdaRoundtripError::Http(WdaHttpError::other(format!(
                        "WDA response on {path} exceeds {MAX_WDA_RESPONSE_BYTES} bytes ({cl})"
                    ))));
                }
            } else if resp.len() > MAX_WDA_HEADER_BYTES {
                return Err(WdaRoundtripError::Http(WdaHttpError::other(format!(
                    "WDA response headers too large on {path}"
                ))));
            }
        }
        if let Some(he) = header_end {
            if is_chunked {
                if resp.len() - he > MAX_WDA_RESPONSE_BYTES + 1024 * 1024 {
                    return Err(WdaRoundtripError::Http(WdaHttpError::other(format!(
                        "WDA chunked response on {path} exceeds {MAX_WDA_RESPONSE_BYTES} bytes"
                    ))));
                }
                match try_decode_chunked_with_len(&resp[he..], MAX_WDA_RESPONSE_BYTES) {
                    Ok(Some(decoded)) => {
                        decoded_chunked = Some(decoded);
                        break;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        return Err(WdaRoundtripError::Http(WdaHttpError::other(format!(
                            "WDA chunked decode error on {path}: {e}"
                        ))));
                    }
                }
            } else if let Some(cl) = content_len {
                if resp.len() >= he.saturating_add(cl) {
                    break;
                }
            } else if resp.len() - he > MAX_WDA_RESPONSE_BYTES {
                return Err(WdaRoundtripError::Http(WdaHttpError::other(format!(
                    "WDA response on {path} exceeds {MAX_WDA_RESPONSE_BYTES} bytes"
                ))));
            }
        }
    }

    let Some(he) = header_end else {
        let msg = if resp.is_empty() && saw_eof {
            format!("unexpected EOF before WDA response headers on {path}")
        } else {
            format!("malformed WDA response on {path}")
        };
        return Err(if saw_eof && resp.is_empty() {
            WdaRoundtripError::Io(WdaHttpError::other(msg))
        } else {
            WdaRoundtripError::Http(WdaHttpError::other(msg))
        });
    };
    let status = String::from_utf8_lossy(&resp[..he])
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| {
            WdaRoundtripError::Http(WdaHttpError::other(format!(
                "malformed WDA status on {path}"
            )))
        })?;

    let mut consumed_end = resp.len();
    let mut explicit_framing_exact = false;
    let body_slice: std::borrow::Cow<'_, [u8]> = if is_chunked {
        let (decoded, chunk_consumed) = match decoded_chunked {
            Some(pair) => pair,
            None => try_decode_chunked_with_len(&resp[he..], MAX_WDA_RESPONSE_BYTES)
                .map_err(|e| {
                    WdaRoundtripError::Http(WdaHttpError::other(format!(
                        "WDA chunked decode error on {path}: {e}"
                    )))
                })?
                .ok_or_else(|| {
                    let err =
                        WdaHttpError::other(format!("truncated WDA chunked response on {path}"));
                    if saw_eof {
                        WdaRoundtripError::Io(err)
                    } else {
                        WdaRoundtripError::Http(err)
                    }
                })?,
        };
        consumed_end = he + chunk_consumed;
        explicit_framing_exact = resp.len() == consumed_end;
        std::borrow::Cow::Owned(decoded)
    } else if let Some(cl) = content_len {
        let end = he.checked_add(cl).ok_or_else(|| {
            WdaRoundtripError::Http(WdaHttpError::other(format!(
                "WDA Content-Length overflow on {path}"
            )))
        })?;
        if resp.len() < end {
            return Err(if saw_eof {
                WdaRoundtripError::Io(WdaHttpError::other(format!(
                    "truncated WDA response on {path} (expected {cl} bytes, got {})",
                    resp.len() - he
                )))
            } else {
                WdaRoundtripError::Http(WdaHttpError::other(format!(
                    "truncated WDA response on {path} (expected {cl} bytes, got {})",
                    resp.len() - he
                )))
            });
        }
        consumed_end = end;
        explicit_framing_exact = resp.len() == end;
        std::borrow::Cow::Borrowed(&resp[he..end])
    } else {
        std::borrow::Cow::Borrowed(&resp[he..])
    };

    let reusable = !saw_eof
        && explicit_framing_exact
        && resp.len() == consumed_end
        && !peer_wants_close
        && (!is_http_10 || peer_wants_keep_alive);

    if !(200..300).contains(&status) {
        let detail = serde_json::from_slice::<Value>(&body_slice)
            .ok()
            .and_then(|v| extract_wda_error_message(&v))
            .or_else(|| {
                let raw = String::from_utf8_lossy(&body_slice).trim().to_string();
                (!raw.is_empty()).then(|| raw.chars().take(240).collect())
            });
        let message = match detail {
            Some(d) => format!("WDA HTTP {status} on {path}: {d}"),
            None => format!("WDA HTTP {status} on {path}"),
        };
        let err = WdaHttpError {
            status: Some(status),
            message,
            timed_out: false,
        };
        return if reusable {
            // Preserve the clean connection when HTTP framing was complete.
            // Callers only see the error, so return `(val, reusable)` for success
            // and let the error path know if it can reuse? Handle via wrapper below!
            Err(WdaRoundtripError::HttpWithReusable(err, true))
        } else {
            Err(WdaRoundtripError::HttpWithReusable(err, false))
        };
    }

    let val: Value = serde_json::from_slice(&body_slice).map_err(|e| {
        WdaRoundtripError::HttpWithReusable(
            WdaHttpError::other(format!("WDA JSON error on {path}: {e}")),
            false,
        )
    })?;

    let non_zero_status = match val.get("status") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) if n.as_i64() == Some(0) => None,
        Some(Value::String(s)) if s == "0" => None,
        Some(other) => Some(other.to_string()),
    };
    if let Some(json_status) = non_zero_status {
        let detail =
            extract_wda_error_message(&val).unwrap_or_else(|| format!("status={json_status}"));
        return Err(WdaRoundtripError::HttpWithReusable(
            WdaHttpError {
                status: Some(status),
                message: format!("WDA error (status={json_status}) on {path}: {detail}"),
                timed_out: false,
            },
            reusable,
        ));
    }

    Ok((val, reusable))
}

/// Bounded HTTP/1.1 JSON client for WebDriverAgent endpoints: wraps connect +
/// IO inside `timeout`, reuses pooled keep-alive `Idevice` connections when
/// `pool` is provided (transparently reconnecting once on stale socket EOF/error),
/// caps response size at 16 MiB, slices exact `Content-Length`, decodes
/// `Transfer-Encoding: chunked`, and extracts W3C/JSONWP errors.
async fn raw_wda_json_pooled(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    method: &str,
    path: &str,
    payload: Option<&Value>,
    timeout: Duration,
) -> Result<Value, WdaHttpError> {
    let body = match payload {
        Some(v) => serde_json::to_vec(v).map_err(|e| {
            WdaHttpError::other(format!("failed to serialize WDA JSON body for {path}: {e}"))
        })?,
        None if method == "POST" => b"{}".to_vec(),
        None => Vec::new(),
    };
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let mut wire = Vec::with_capacity(head.len() + body.len());
    wire.extend_from_slice(head.as_bytes());
    wire.extend_from_slice(&body);

    tokio::time::timeout(timeout, async {
        let pooled = match pool {
            Some(slot) => slot.lock().await.take(),
            None => None,
        };
        let (mut idev, from_pool) = match pooled {
            Some(existing) => (existing, true),
            None => {
                let fresh = provider.connect(port).await.map_err(|e| match e {
                    IdeviceError::Socket(io_err) => WdaHttpError::other(io_err.to_string()),
                    other => WdaHttpError::other(format!("WDA connect failed: {other}")),
                })?;
                (fresh, false)
            }
        };

        let first_attempt = send_and_recv_wda_json(&mut idev, &wire, path).await;
        let outcome = match first_attempt {
            Err(WdaRoundtripError::Io(io_err)) if from_pool => {
                log::debug!(
                    "ios_usb: pooled WDA keep-alive socket closed on {path} ({io_err}); reconnecting once"
                );
                drop(idev);
                let mut fresh = provider.connect(port).await.map_err(|e| match e {
                    IdeviceError::Socket(io_err) => WdaHttpError::other(io_err.to_string()),
                    other => WdaHttpError::other(format!("WDA connect failed: {other}")),
                })?;
                let res = send_and_recv_wda_json(&mut fresh, &wire, path).await;
                (fresh, res)
            }
            other => (idev, other),
        };

        let (idev, res) = outcome;
        match res {
            Ok((val, reusable)) => {
                if reusable && let Some(slot) = pool {
                    let mut guard = slot.lock().await;
                    if guard.is_none() {
                        *guard = Some(idev);
                    }
                }
                Ok(val)
            }
            Err(WdaRoundtripError::HttpWithReusable(err, reusable)) => {
                if reusable && let Some(slot) = pool {
                    let mut guard = slot.lock().await;
                    if guard.is_none() {
                        *guard = Some(idev);
                    }
                }
                Err(err)
            }
            Err(WdaRoundtripError::Io(err) | WdaRoundtripError::Http(err)) => Err(err),
        }
    })
    .await
    .map_err(|_| WdaHttpError {
        status: None,
        message: format!("WDA request {path} timed out"),
        timed_out: true,
    })?
}

async fn raw_wda_json(
    provider: &dyn IdeviceProvider,
    port: u16,
    method: &str,
    path: &str,
    payload: Option<&Value>,
    timeout: Duration,
) -> Result<Value, WdaHttpError> {
    raw_wda_json_pooled(provider, None, port, method, path, payload, timeout).await
}

async fn raw_wda_post_pooled(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    path: &str,
    payload: Option<&Value>,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    raw_wda_json_pooled(provider, pool, port, "POST", path, payload, timeout)
        .await
        .map(|_| ())
}

async fn wda_start_session(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    timeout: Duration,
) -> Result<String, WdaHttpError> {
    let val = raw_wda_json_pooled(
        provider,
        pool,
        port,
        "POST",
        "/session",
        Some(&json!({ "capabilities": {} })),
        timeout,
    )
    .await?;
    val.get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            val.get("value")
                .and_then(Value::as_object)
                .and_then(|obj| obj.get("sessionId"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .map(ToOwned::to_owned)
        .ok_or_else(|| WdaHttpError::other("WDA start_session returned no sessionId"))
}

async fn wda_screenshot(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: Option<&str>,
    timeout: Duration,
) -> Result<Vec<u8>, WdaHttpError> {
    let path = match sid {
        Some(s) => format!("/session/{s}/screenshot"),
        None => "/screenshot".to_string(),
    };
    let val = raw_wda_json_pooled(provider, pool, port, "GET", &path, None, timeout).await?;
    let b64 = val
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| WdaHttpError::other("WDA screenshot returned non-string value"))?;
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| WdaHttpError::other(format!("WDA screenshot base64 error: {e}")))
}

async fn wda_source(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    timeout: Duration,
) -> Result<String, WdaHttpError> {
    let val = raw_wda_json_pooled(
        provider,
        pool,
        port,
        "GET",
        &format!("/session/{sid}/source"),
        None,
        timeout,
    )
    .await?;
    val.get("value")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| WdaHttpError::other("WDA source returned non-string value"))
}

async fn wda_tap(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    x: f64,
    y: f64,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    let actions_payload = json!({
        "actions": [{
            "type": "pointer",
            "id": "finger1",
            "parameters": { "pointerType": "touch" },
            "actions": [
                {
                    "type": "pointerMove",
                    "duration": 0,
                    "x": x.round() as i64,
                    "y": y.round() as i64,
                    "origin": "viewport",
                },
                { "type": "pointerDown", "button": 0 },
                { "type": "pointerUp", "button": 0 },
            ],
        }]
    });
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/actions"),
        Some(&actions_payload),
        timeout,
    )
    .await
}

async fn wda_double_tap(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    x: f64,
    y: f64,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    let actions_payload = json!({
        "actions": [{
            "type": "pointer",
            "id": "finger1",
            "parameters": { "pointerType": "touch" },
            "actions": [
                {
                    "type": "pointerMove",
                    "duration": 0,
                    "x": x.round() as i64,
                    "y": y.round() as i64,
                    "origin": "viewport",
                },
                { "type": "pointerDown", "button": 0 },
                { "type": "pointerUp", "button": 0 },
                { "type": "pause", "duration": 100 },
                { "type": "pointerDown", "button": 0 },
                { "type": "pointerUp", "button": 0 },
            ],
        }]
    });
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/actions"),
        Some(&actions_payload),
        timeout,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "one call site passes each value it already holds"
)]
async fn wda_touch_and_hold(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    x: f64,
    y: f64,
    duration_ms: u64,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    let actions_payload = json!({
        "actions": [{
            "type": "pointer",
            "id": "finger1",
            "parameters": { "pointerType": "touch" },
            "actions": [
                {
                    "type": "pointerMove",
                    "duration": 0,
                    "x": x.round() as i64,
                    "y": y.round() as i64,
                    "origin": "viewport",
                },
                { "type": "pointerDown", "button": 0 },
                { "type": "pause", "duration": duration_ms },
                { "type": "pointerUp", "button": 0 },
            ],
        }]
    });
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/actions"),
        Some(&actions_payload),
        timeout,
    )
    .await
}

fn wda_swipe_actions_payload(start: (f64, f64), end: (f64, f64), duration_ms: u64) -> Value {
    json!({
        "actions": [{
            "type": "pointer",
            "id": "finger1",
            "parameters": { "pointerType": "touch" },
            "actions": [
                {
                    "type": "pointerMove",
                    "duration": 0,
                    "x": start.0.round() as i64,
                    "y": start.1.round() as i64,
                    "origin": "viewport",
                },
                { "type": "pointerDown", "button": 0 },
                {
                    "type": "pointerMove",
                    "duration": duration_ms,
                    "x": end.0.round() as i64,
                    "y": end.1.round() as i64,
                    "origin": "viewport",
                },
                { "type": "pointerUp", "button": 0 },
            ],
        }]
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "one call site passes each value it already holds"
)]
async fn wda_swipe(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    start: (f64, f64),
    end: (f64, f64),
    duration_ms: u64,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    let payload = wda_swipe_actions_payload(start, end, duration_ms);
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/actions"),
        Some(&payload),
        timeout,
    )
    .await
}

async fn wda_send_keys(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    text: &str,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    let payload = json!({
        "value": text.chars().map(|ch| ch.to_string()).collect::<Vec<_>>(),
        "frequency": 1000,
    });
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/wda/keys"),
        Some(&payload),
        timeout,
    )
    .await
}

async fn wda_press_button(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    name: &str,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/wda/pressButton"),
        Some(&json!({ "name": name })),
        timeout,
    )
    .await
}

async fn query_wda_locked(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    timeout: Duration,
) -> Result<bool, String> {
    let val = raw_wda_json_pooled(provider, pool, port, "GET", "/wda/locked", None, timeout)
        .await
        .map_err(|e| e.to_string())?;
    val.get("value")
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("GET /wda/locked returned non-boolean value: {val}"))
}

async fn unlock_wda(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    // Session-independent `/wda/unlock` works directly while locked; on HTTP
    // 500 (passcode-locked spinner timeout), return an actionable hint.
    match raw_wda_post_pooled(provider, pool, port, "/wda/unlock", None, timeout).await {
        Ok(()) => Ok(()),
        Err(err) if err.status == Some(500) => Err(WdaHttpError {
            status: Some(500),
            message: format!(
                "iPhone screen woke up, but WDA cannot bypass a passcode lock; unlock the iPhone with Face ID, Touch ID, or passcode ({err})"
            ),
            timed_out: false,
        }),
        Err(err) => Err(err),
    }
}

async fn toggle_lock_or_wake(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    match query_wda_locked(provider, pool, port, PROBE_TIMEOUT).await {
        Ok(true) => unlock_wda(provider, pool, port, timeout).await,
        Ok(false) => raw_wda_post_pooled(provider, pool, port, "/wda/lock", None, timeout).await,
        Err(err) => {
            log::warn!(
                "ios_usb: GET /wda/locked failed ({err}); defaulting lock toggle to POST /wda/lock"
            );
            raw_wda_post_pooled(provider, pool, port, "/wda/lock", None, timeout).await
        }
    }
}

fn format_wda_capture_err(err: impl std::fmt::Display) -> String {
    let msg = err.to_string();
    if is_wda_locked_error(&msg) {
        "iPhone is locked. Unlock your iPhone (or enable Settings -> Developer -> Enable UI Automation) to capture screenshots and send input."
            .to_string()
    } else {
        format!("WDA screenshot failed: {msg}")
    }
}

/// Capture a PNG screenshot from a WDA-routed USB or remote TCP iPhone.
pub(crate) fn capture_target(target: &WdaTarget) -> Result<PhoneShot, String> {
    let serial = target.serial();
    let route = resolve_wda_route(target);
    rt().block_on(async {
        let (provider, ports) = resolve_provider(serial, route, HTTP_TIMEOUT).await?;
        let pool = http_conn_slot(serial, route, ports.http);
        let sid = ensure_session_id(serial, route, &*provider, pool.as_ref(), ports.http).await?;
        let png = match wda_screenshot(
            &*provider,
            pool.as_ref(),
            ports.http,
            Some(&sid),
            HTTP_TIMEOUT,
        )
        .await
        {
            Ok(bytes) => bytes,
            Err(first_err) => {
                if first_err.is_code_41() || first_err.timed_out {
                    return Err(format_wda_capture_err(first_err));
                }
                log::warn!(
                    "ios_usb {serial}: WDA screenshot failed on session {sid} ({first_err}); clearing session and retrying once"
                );
                clear_session(serial, route);
                let fresh = force_new_session_id_with_pool(
                    serial,
                    route,
                    &*provider,
                    pool.as_ref(),
                    ports.http,
                )
                .await?;
                wda_screenshot(
                    &*provider,
                    pool.as_ref(),
                    ports.http,
                    Some(&fresh),
                    HTTP_TIMEOUT,
                )
                .await
                .map_err(format_wda_capture_err)?
            }
        };
        let (width, height) =
            frame::png_dimensions(&png).ok_or_else(|| "invalid PNG from WDA".to_string())?;
        Ok(PhoneShot { png, width, height })
    })
}

/// Test helper to capture a PNG screenshot via WDA from a raw WDA serial.
#[cfg(test)]
fn capture(serial: &str) -> Result<PhoneShot, String> {
    capture_target(&WdaTarget::from_wda_serial(serial))
}

/// Dump the live XCUI accessibility hierarchy via WDA `/source`.
///
/// Temporarily raises `snapshotMaxDepth` / `snapshotMaxChildren` to full-tree
/// limits around `GET /session/{sid}/source` and unconditionally restores the
/// fast interactive `1 / 1` limits immediately afterward.
pub(crate) fn ui_tree_target(target: &WdaTarget) -> Result<PhoneTree, String> {
    let serial = target.serial();
    let route = resolve_wda_route(target);
    rt().block_on(async {
        let (provider, ports) = resolve_provider(serial, route, HTTP_TIMEOUT).await?;
        let pool = http_conn_slot(serial, route, ports.http);
        let mut active_sid =
            ensure_session_id(serial, route, &*provider, pool.as_ref(), ports.http).await?;
        let (sx, _sy) = wda_scale(serial, route, &*provider, pool.as_ref(), ports.http)
            .await
            .map_err(|e| format!("WDA scale failed: {e}"))?;

        let mut retried_stale = false;
        let mut full_tree_enabled = false;
        match set_wda_snapshot_mode(
            serial,
            route,
            &*provider,
            pool.as_ref(),
            ports.http,
            &active_sid,
            SnapshotMode::FullTree,
            HTTP_TIMEOUT,
        )
        .await
        {
            Ok(applied) => full_tree_enabled = applied,
            Err(err) if err.is_code_41() => return Err(format_wda_capture_err(err)),
            Err(err) if err.is_stale_session() => {
                log::warn!(
                    "ios_usb {serial}: WDA snapshot limit update failed with stale session {active_sid} ({err}); recreating session"
                );
                retried_stale = true;
                clear_session(serial, route);
                active_sid = force_new_session_id_with_pool(
                    serial,
                    route,
                    &*provider,
                    pool.as_ref(),
                    ports.http,
                )
                .await?;
                match set_wda_snapshot_mode(
                    serial,
                    route,
                    &*provider,
                    pool.as_ref(),
                    ports.http,
                    &active_sid,
                    SnapshotMode::FullTree,
                    HTTP_TIMEOUT,
                )
                .await
                {
                    Ok(applied) => full_tree_enabled = applied,
                    Err(err2) => {
                        log::warn!(
                            "ios_usb {serial}: failed to raise WDA snapshot limits for fresh session {active_sid} ({err2}); proceeding with current settings"
                        );
                    }
                }
            }
            Err(err) => {
                log::warn!(
                    "ios_usb {serial}: failed to raise WDA snapshot limits before /source ({err}); proceeding with current settings"
                );
            }
        }

        let xml_res = match wda_source(
            &*provider,
            pool.as_ref(),
            ports.http,
            &active_sid,
            UI_TREE_TIMEOUT,
        )
        .await
        {
            Ok(s) => Ok(s),
            Err(first_err) => {
                if first_err.is_code_41() {
                    Err(format_wda_capture_err(first_err))
                } else if first_err.timed_out || !first_err.is_stale_session() || retried_stale {
                    Err(format!("WDA source failed: {first_err}"))
                } else {
                    log::warn!(
                        "ios_usb {serial}: WDA /source failed with stale session {active_sid} ({first_err}); recreating session and retrying once"
                    );
                    clear_session(serial, route);
                    match force_new_session_id_with_pool(
                        serial,
                        route,
                        &*provider,
                        pool.as_ref(),
                        ports.http,
                    )
                    .await
                    {
                        Ok(fresh) => {
                            active_sid = fresh;
                            full_tree_enabled = match set_wda_snapshot_mode(
                                serial,
                                route,
                                &*provider,
                                pool.as_ref(),
                                ports.http,
                                &active_sid,
                                SnapshotMode::FullTree,
                                HTTP_TIMEOUT,
                            )
                            .await
                            {
                                Ok(applied) => applied,
                                Err(err) => {
                                    log::warn!(
                                        "ios_usb {serial}: failed to raise WDA snapshot limits for retried session {active_sid} ({err}); proceeding with current settings"
                                    );
                                    false
                                }
                            };
                            wda_source(
                                &*provider,
                                pool.as_ref(),
                                ports.http,
                                &active_sid,
                                UI_TREE_TIMEOUT,
                            )
                            .await
                            .map_err(|e| {
                                if e.is_code_41() {
                                    format_wda_capture_err(e)
                                } else {
                                    format!("WDA source failed: {e}")
                                }
                            })
                        }
                        Err(err) => Err(err),
                    }
                }
            }
        };

        if full_tree_enabled
            && let Err(err) = set_wda_snapshot_mode(
                serial,
                route,
                &*provider,
                pool.as_ref(),
                ports.http,
                &active_sid,
                SnapshotMode::Interactive,
                PROBE_TIMEOUT,
            )
            .await
        {
            log::warn!(
                "ios_usb {serial}: failed to restore interactive WDA snapshot limits (1/1) after /source ({err}); will re-apply on next action"
            );
            state()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .unmark_session_configured(serial, route, &active_sid);
        }

        let xml = xml_res?;
        parse_ios_xml(&xml, sx)
    })
}

#[cfg(test)]
fn ui_tree(serial: &str) -> Result<PhoneTree, String> {
    ui_tree_target(&WdaTarget::from_wda_serial(serial))
}

async fn perform_action_once(
    route: WdaRoute,
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    info: &PhoneInfo,
    req: &ActionRequest,
) -> Result<(Option<String>, Option<Vec<String>>), WdaHttpError> {
    let serial = &info.serial;
    match req.kind {
        ActionKind::Tap => {
            let (sx, sy) = wda_scale(serial, route, provider, pool, port).await?;
            let (px, py) = req
                .coordinate
                .ok_or_else(|| WdaHttpError::other("tap requires coordinate"))?;
            wda_tap(provider, pool, port, sid, px / sx, py / sy, HTTP_TIMEOUT)
                .await
                .map(|()| (None, None))
        }
        ActionKind::DoubleTap => {
            let (sx, sy) = wda_scale(serial, route, provider, pool, port).await?;
            let (px, py) = req
                .coordinate
                .ok_or_else(|| WdaHttpError::other("double_tap requires coordinate"))?;
            wda_double_tap(provider, pool, port, sid, px / sx, py / sy, HTTP_TIMEOUT)
                .await
                .map(|()| (None, None))
        }
        ActionKind::LongPress => {
            let (sx, sy) = wda_scale(serial, route, provider, pool, port).await?;
            let (px, py) = req
                .coordinate
                .ok_or_else(|| WdaHttpError::other("long_press requires coordinate"))?;
            let duration_ms = req.duration_ms.unwrap_or(600).clamp(150, 5000);
            let timeout = HTTP_TIMEOUT.max(Duration::from_millis(duration_ms.saturating_add(5000)));
            wda_touch_and_hold(
                provider,
                pool,
                port,
                sid,
                px / sx,
                py / sy,
                duration_ms,
                timeout,
            )
            .await
            .map(|()| (None, None))
        }
        ActionKind::Swipe => {
            let (sx, sy) = wda_scale(serial, route, provider, pool, port).await?;
            let (sx1, sy1) = req
                .start_coordinate
                .ok_or_else(|| WdaHttpError::other("swipe requires start_coordinate"))?;
            let (sx2, sy2) = req
                .coordinate
                .ok_or_else(|| WdaHttpError::other("swipe requires coordinate"))?;
            let duration_ms = req.duration_ms.unwrap_or(300).clamp(50, 5000);
            let timeout = HTTP_TIMEOUT.max(Duration::from_millis(duration_ms.saturating_add(5000)));
            wda_swipe(
                provider,
                pool,
                port,
                sid,
                (sx1 / sx, sy1 / sy),
                (sx2 / sx, sy2 / sy),
                duration_ms,
                timeout,
            )
            .await
            .map(|()| (None, None))
        }
        ActionKind::Scroll => {
            let (sx, sy) = wda_scale(serial, route, provider, pool, port).await?;
            let dir = req
                .scroll_direction
                .ok_or_else(|| WdaHttpError::other("scroll requires scroll_direction"))?;
            let amount = req.scroll_amount.unwrap_or(3);
            let (start, end, ms) = scroll_to_swipe(req.coordinate, dir, amount, info.screen_size);
            let timeout = HTTP_TIMEOUT.max(Duration::from_millis(ms.saturating_add(5000)));
            wda_swipe(
                provider,
                pool,
                port,
                sid,
                (start.0 / sx, start.1 / sy),
                (end.0 / sx, end.1 / sy),
                ms,
                timeout,
            )
            .await
            .map(|()| (None, None))
        }
        ActionKind::Type => {
            let text = req
                .text
                .as_deref()
                .ok_or_else(|| WdaHttpError::other("type requires text"))?;
            if text.is_empty() {
                return Ok((None, None));
            }
            let timeout = wda_type_timeout(text.chars().count());
            wda_send_keys(provider, pool, port, sid, text, timeout)
                .await
                .map(|()| (None, None))
        }
        ActionKind::Key => {
            let raw = req
                .key
                .as_deref()
                .ok_or_else(|| WdaHttpError::other("key requires text"))?;
            let key = PhoneKey::parse(raw)
                .ok_or_else(|| WdaHttpError::other(format!("unsupported phone key: {raw}")))?;
            match wda_key(key) {
                Some(WdaKey::Button(btn)) => {
                    wda_press_button(provider, pool, port, sid, btn, HTTP_TIMEOUT)
                        .await
                        .map(|()| (None, None))
                }
                Some(WdaKey::ToggleLock) => toggle_lock_or_wake(provider, pool, port, HTTP_TIMEOUT)
                    .await
                    .map(|()| (None, None)),
                Some(WdaKey::Lock) => {
                    raw_wda_post_pooled(provider, pool, port, "/wda/lock", None, HTTP_TIMEOUT)
                        .await
                        .map(|()| (None, None))
                }
                Some(WdaKey::Unlock) => unlock_wda(provider, pool, port, HTTP_TIMEOUT)
                    .await
                    .map(|()| (None, None)),
                Some(WdaKey::Keys(seq)) => {
                    wda_send_keys(provider, pool, port, sid, seq, HTTP_TIMEOUT)
                        .await
                        .map(|()| (None, None))
                }
                Some(WdaKey::EdgeBack) => {
                    let (sx, sy) = wda_scale(serial, route, provider, pool, port).await?;
                    let (start, end) = ios_edge_back_path(info.screen_size);
                    wda_swipe(
                        provider,
                        pool,
                        port,
                        sid,
                        (start.0 / sx, start.1 / sy),
                        (end.0 / sx, end.1 / sy),
                        240,
                        HTTP_TIMEOUT,
                    )
                    .await
                    .map(|()| (Some("Performed iOS edge-back swipe.".into()), None))
                }
                None => Err(WdaHttpError::other(format!(
                    "key '{}' is not supported on physical iOS over WDA",
                    key.as_str()
                ))),
            }
        }
        ActionKind::LaunchApp => {
            let bundle = req
                .app
                .as_deref()
                .ok_or_else(|| WdaHttpError::other("launch_app requires app bundle ID"))?;
            raw_wda_json_pooled(
                provider,
                pool,
                port,
                "POST",
                &format!("/session/{sid}/wda/apps/launch"),
                Some(&json!({ "bundleId": bundle })),
                HTTP_TIMEOUT,
            )
            .await
            .map(|_| (Some(format!("launched {bundle}")), None))
        }
        ActionKind::OpenUrl => {
            let url = req
                .url
                .as_deref()
                .ok_or_else(|| WdaHttpError::other("open_url requires url"))?;
            raw_wda_post_pooled(
                provider,
                pool,
                port,
                &format!("/session/{sid}/url"),
                Some(&json!({ "url": url })),
                HTTP_TIMEOUT,
            )
            .await
            .map(|()| (Some(format!("opened {url}")), None))
        }
        ActionKind::ListApps => Ok((None, None)),
    }
}

/// Execute an action on a WDA-routed iPhone without taking the post-action
/// screenshot (owned by `hub::perform`).
fn perform_action(
    target: &WdaTarget,
    info: &PhoneInfo,
    req: &ActionRequest,
) -> Result<ActionOutput, String> {
    let serial = target.serial();
    let route = resolve_wda_route(target);

    let (note, apps) = if req.kind == ActionKind::Type {
        let text = req.text.as_deref().ok_or("type requires text")?;
        if text.is_empty() {
            (None, None)
        } else {
            perform_via_wda(serial, route, info, req)?
        }
    } else if req.kind == ActionKind::ListApps {
        rt().block_on(async {
            if matches!(route, WdaRoute::Usbmux { .. }) {
                let (provider, _) = resolve_provider(serial, route, HTTP_TIMEOUT).await?;
                match InstallationProxyClient::connect(&*provider).await {
                    Ok(mut proxy) => match proxy.get_apps(Some("User"), None).await {
                        Ok(map) => {
                            let mut ids: Vec<String> = map.into_keys().collect();
                            ids.sort();
                            Ok((None, Some(ids)))
                        }
                        Err(e) => Err(format!("installation_proxy list failed: {e}")),
                    },
                    Err(err) => {
                        log::warn!(
                            "ios_usb {serial}: installation_proxy connect failed while listing apps: {err}"
                        );
                        Ok((
                            Some("Unlock and trust this iPhone to list installed apps.".into()),
                            Some(Vec::new()),
                        ))
                    }
                }
            } else {
                Ok((
                    Some("App listing requires USB pairing; pass a bundle ID to launch.".into()),
                    Some(Vec::new()),
                ))
            }
        })?
    } else {
        perform_via_wda(serial, route, info, req)?
    };

    Ok(ActionOutput {
        note,
        apps,
        shot: None,
    })
}

/// Execute an action on a USB or remote TCP iPhone via WebDriverAgent (with
/// post-action screenshot delegated to `hub::perform`).
#[cfg(test)]
pub fn perform(info: &PhoneInfo, req: &ActionRequest) -> Result<ActionOutput, String> {
    super::hub::perform(info, req).map_err(Into::into)
}

pub(crate) struct IosWdaDriver;

impl PhoneDriver for IosWdaDriver {
    fn discover(&self) -> Vec<PhoneInfo> {
        discover()
    }

    fn caps(&self, info: &PhoneInfo) -> PhoneCaps {
        base_caps(info.route)
    }

    fn setup(&self, info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
        plan_for_ios_wda(info, retrying)
    }

    fn run_setup(
        &self,
        info: &PhoneInfo,
        action: SetupAction,
        changed: Changed,
    ) -> Result<(), PhoneError> {
        match action {
            SetupAction::StartWda => {
                let target = WdaTarget::from_info(info).ok_or_else(|| {
                    PhoneError::unsupported("WDA setup is only available on WDA-routed iPhones")
                })?;
                super::wda::start_async(target, move || changed());
                Ok(())
            }
            SetupAction::Retry => {
                invalidate_probe(&info.serial);
                if info.route.is_remote() {
                    super::remote::retry_endpoint(&info.id);
                }
                changed();
                Ok(())
            }
            SetupAction::RetryEndpoint => {
                super::remote::retry_endpoint(&info.id);
                changed();
                Ok(())
            }
            SetupAction::OpenMirroring => super::ios_mirroring::run_open_app_setup(changed),
            _ => Err(PhoneError::unsupported(
                "setup action does not apply to USB iPhone WDA",
            )),
        }
    }

    fn capture(&self, info: &PhoneInfo) -> Result<PhoneShot, PhoneError> {
        let target = WdaTarget::from_info(info).ok_or_else(|| {
            PhoneError::unsupported("WDA capture is only available on WDA-routed iPhones")
        })?;
        capture_target(&target).map_err(PhoneError::failed)
    }

    fn ui_tree(&self, info: &PhoneInfo) -> Result<PhoneTree, PhoneError> {
        let target = WdaTarget::from_info(info).ok_or_else(|| {
            PhoneError::unsupported("WDA element tree is only available on WDA-routed iPhones")
        })?;
        ui_tree_target(&target).map_err(PhoneError::failed)
    }

    fn perform(&self, info: &PhoneInfo, req: &ActionRequest) -> Result<ActionOutput, PhoneError> {
        let target = WdaTarget::from_info(info).ok_or_else(|| {
            PhoneError::unsupported("WDA actions are only available on WDA-routed iPhones")
        })?;
        perform_action(&target, info, req).map_err(PhoneError::failed)
    }

    fn live_input(&self, _info: &PhoneInfo, _input: DirectInput) -> Result<(), PhoneError> {
        Err(PhoneError::unsupported(
            "WebDriverAgent does not support live pointer streaming",
        ))
    }

    fn release(&self, id: &PhoneId) {
        if let Some(serial) = id.strip_prefix("ios-usb:") {
            stop_tunnels(serial);
        }
    }

    fn disconnect(&self, id: &PhoneId) {
        if let Some(serial) = id.strip_prefix("ios-usb:") {
            super::wda::stop_for_device(serial);
            stop_tunnels(serial);
        }
    }

    fn debug(&self) -> Value {
        super::wda::debug_state()
    }
}

fn perform_via_wda(
    serial: &str,
    route: WdaRoute,
    info: &PhoneInfo,
    req: &ActionRequest,
) -> Result<(Option<String>, Option<Vec<String>>), String> {
    rt().block_on(async {
        let (provider, ports) = resolve_provider(serial, route, HTTP_TIMEOUT).await?;
        let pool = http_conn_slot(serial, route, ports.http);
        let mut attempt = 0u8;
        loop {
            let sid = if attempt == 0 {
                ensure_session_id(serial, route, &*provider, pool.as_ref(), ports.http).await?
            } else {
                force_new_session_id_with_pool(serial, route, &*provider, pool.as_ref(), ports.http)
                    .await?
            };
            match perform_action_once(
                route,
                &*provider,
                pool.as_ref(),
                ports.http,
                &sid,
                info,
                req,
            )
            .await
            {
                Ok(out) => return Ok(out),
                Err(err) => {
                    if err.is_code_41() {
                        return Err(format_wda_capture_err(err));
                    }
                    if err.is_stale_session() && attempt == 0 {
                        log::warn!(
                            "ios_usb {serial}: WDA action {:?} failed with stale session {sid} ({err}); recreating session and retrying once",
                            req.kind
                        );
                        attempt += 1;
                        clear_session(serial, route);
                        continue;
                    }
                    if err.is_stale_session() {
                        clear_session(serial, route);
                    }
                    return Err(err.message);
                }
            }
        }
    })
}

/// Clear cached WDA state for `serial` when no agent uses and no UI shows it.
pub fn stop_tunnels(serial: &str) {
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    st.sessions.retain(|(u, _, _), _| u != serial);
    st.configured_sessions.retain(|(u, _, _, _)| u != serial);
    st.snapshot_modes.retain(|(u, _, _), _| u != serial);
    st.metrics.retain(|(u, _, _), _| u != serial);
    st.fallback_warned.retain(|(u, _, _, _), _| u != serial);
    st.usb_providers.remove(serial);
    st.http_conns.retain(|(u, _, _), _| u != serial);
    st.probes.remove(serial);
    st.probe_errors.remove(serial);
}

/// Clear cached WDA state on shutdown.
pub fn shutdown_tunnels() {
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    st.sessions.clear();
    st.configured_sessions.clear();
    st.snapshot_modes.clear();
    st.metrics.clear();
    st.fallback_warned.clear();
    st.usb_providers.clear();
    st.http_conns.clear();
    st.probes.clear();
    st.probe_errors.clear();
}

/// One-time migration cleanup for orphaned `iproxy` processes from older releases.
pub fn reap_leftover_tunnels() {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let name = match agent_screen_mcp::endpoint::instance() {
        Some(instance) => format!("iproxy-{instance}.pids"),
        None => "iproxy.pids".to_string(),
    };
    let path = PathBuf::from(home)
        .join("Library/Application Support/Agent Screen")
        .join(name);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return,
        Err(err) => {
            log::warn!(
                "ios_usb: failed to read legacy tunnel ledger {}: {err}",
                path.display()
            );
            return;
        }
    };
    for record in parse_tunnel_ledger(&text) {
        let out = match Command::new("/bin/ps")
            .args(["-o", "ppid=,args=", "-p", &record.pid.to_string()])
            .stderr(Stdio::null())
            .output()
        {
            Ok(out) => out,
            Err(err) => {
                log::warn!(
                    "ios_usb: failed to invoke /bin/ps while checking legacy pid {}: {err}",
                    record.pid
                );
                continue;
            }
        };
        if !out.status.success()
            || !is_leftover_tunnel(&record, &String::from_utf8_lossy(&out.stdout))
        {
            continue;
        }
        // SAFETY: kill(2) on a pid > 1 verified to be a leftover iproxy from this instance.
        unsafe { libc::kill(record.pid, libc::SIGKILL) };
    }
    if let Err(err) = std::fs::remove_file(&path)
        && err.kind() != io::ErrorKind::NotFound
    {
        log::warn!(
            "ios_usb: failed to remove legacy tunnel ledger {}: {err}",
            path.display()
        );
    }
}

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Resolve the MJPEG route, target port, and HTTP `Host` header for `serial`.
fn resolve_mjpeg_route(serial: &str) -> (WdaRoute, u16, String) {
    if let Some(target) = parse_remote_ios_serial(serial) {
        return (
            WdaRoute::RemoteTcp {
                http_port: target.http_port,
                mjpeg_port: target.mjpeg_port,
            },
            target.mjpeg_port,
            format_host_port(&target.host, target.mjpeg_port),
        );
    }
    let usbmux_default = WdaRoute::Usbmux {
        device_port: DEFAULT_MJPEG_PORT,
    };
    if let Ok(url) = std::env::var("AGENTSCREEN_WDA_MJPEG_URL")
        && !url.trim().is_empty()
    {
        if let Some(port) = parse_local_port(&url) {
            let st = state().lock().unwrap_or_else(|e| e.into_inner());
            if st.allows_shared_port_for(serial) {
                return (
                    WdaRoute::SharedTcp {
                        port,
                        epoch: st.topology_epoch,
                    },
                    port,
                    format!("127.0.0.1:{port}"),
                );
            }
            drop(st);
            if should_warn_fallback(serial, usbmux_default, FallbackWarnKind::EnvOverride) {
                log::warn!(
                    "ios_usb {serial}: ignoring AGENTSCREEN_WDA_MJPEG_URL={url} because multiple USB iPhones are connected; using per-device usbmuxd"
                );
            }
        } else if should_warn_fallback(serial, usbmux_default, FallbackWarnKind::EnvOverride) {
            log::warn!(
                "ios_usb {serial}: ignoring malformed AGENTSCREEN_WDA_MJPEG_URL={url:?}; falling back to usbmuxd port {DEFAULT_MJPEG_PORT}"
            );
        }
    }
    (
        usbmux_default,
        DEFAULT_MJPEG_PORT,
        format!("127.0.0.1:{DEFAULT_MJPEG_PORT}"),
    )
}

/// Open an async raw MJPEG socket to WDA's MJPEG server (device port 9100 over
/// usbmuxd, remote Tailscale/EraMesh TCP, or `AGENTSCREEN_WDA_MJPEG_URL`) so
/// `stream.rs` can read directly on `ios_usb::rt()` without per-chunk `block_on`.
pub(crate) async fn open_mjpeg_socket(
    serial: &str,
    timeout: Duration,
) -> Result<(Box<dyn ReadWrite>, WdaRoute, String), String> {
    let (route, target_port, host) = resolve_mjpeg_route(serial);
    ensure_route_valid(serial, route)?;
    let (provider, _) = resolve_provider(serial, route, timeout).await?;
    let idev = tokio::time::timeout(timeout, provider.connect(target_port))
        .await
        .map_err(|_| "WDA MJPEG connect timed out".to_string())?
        .map_err(|e| format!("WDA MJPEG connect failed: {e}"))?;
    let socket = idev
        .get_socket()
        .ok_or_else(|| "WDA MJPEG socket unavailable".to_string())?;
    ensure_route_valid(serial, route)?;
    Ok((socket, route, host))
}

/// Number of local USB-connected iPhones currently tracked by discovery.
pub(crate) fn connected_usb_count() -> u32 {
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .connected_udids
        .len() as u32
}

/// Whether `route` is still a valid MJPEG endpoint for `serial`.
pub fn mjpeg_route_is_valid(serial: &str, route: WdaRoute) -> bool {
    if matches!(route, WdaRoute::Usbmux { .. } | WdaRoute::RemoteTcp { .. }) {
        return true;
    }
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .route_is_valid(serial, route)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::phone::ScrollDirection;
    use idevice::services::wda::WdaClient;
    use std::io::{Read, Write};
    use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream as StdTcpStream};

    fn udids(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    fn remote_test_phone(port: u16) -> (PhoneInfo, WdaRoute) {
        let serial = format!("remote://127.0.0.1:{port}");
        let route = WdaRoute::RemoteTcp {
            http_port: port,
            mjpeg_port: DEFAULT_MJPEG_PORT,
        };
        let info = PhoneInfo {
            id: ios_usb_id(&serial),
            platform: PhonePlatform::IosUsb,
            route: PhoneRoute::IosWdaEndpoint,
            name: "Test iPhone".into(),
            serial,
            os_version: Some("iOS 18.4".into()),
            screen_size: (1179, 2556),
            available: true,
            status_note: None,
            is_physical: true,
        };
        (info, route)
    }

    #[test]
    fn wda_target_only_constructs_for_wda_routes() {
        for route in PhoneRoute::ALL {
            let info = PhoneInfo {
                id: "ios-usb:test".into(),
                platform: route.platform().unwrap_or(PhonePlatform::IosUsb),
                route,
                name: "Test".into(),
                serial: "test".into(),
                os_version: Some("iOS 27.2".into()),
                screen_size: (1179, 2556),
                available: true,
                status_note: None,
                is_physical: true,
            };
            let target = WdaTarget::from_info(&info);
            let allowed = matches!(route, PhoneRoute::IosWda | PhoneRoute::IosWdaEndpoint);
            assert_eq!(
                target.is_some(),
                allowed,
                "WdaTarget construction mismatch for route={route:?}"
            );
        }
    }

    fn empty_req(kind: ActionKind) -> ActionRequest {
        ActionRequest {
            kind,
            coordinate: None,
            start_coordinate: None,
            duration_ms: None,
            scroll_direction: None,
            scroll_amount: None,
            text: None,
            key: None,
            app: None,
            url: None,
            screenshot: false,
        }
    }

    fn read_http_request_with_headers(conn: &mut StdTcpStream) -> (String, String, Vec<u8>) {
        let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
        let mut raw = Vec::new();
        let mut chunk = [0u8; 2048];
        let mut header_end = None;
        let mut content_len = 0usize;
        loop {
            let n = conn.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
            if header_end.is_none()
                && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
            {
                header_end = Some(pos + 4);
                let head = String::from_utf8_lossy(&raw[..pos]);
                content_len = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
            }
            if let Some(he) = header_end
                && raw.len() >= he + content_len
            {
                break;
            }
        }
        let he = header_end.unwrap_or(raw.len());
        let headers = String::from_utf8_lossy(&raw[..he]).to_string();
        let first_line = headers.lines().next().unwrap_or("").to_string();
        let body = if he + content_len <= raw.len() {
            raw[he..he + content_len].to_vec()
        } else {
            raw[he..].to_vec()
        };
        (first_line, headers, body)
    }

    fn read_http_request(conn: &mut StdTcpStream) -> (String, Vec<u8>) {
        let (first_line, _, body) = read_http_request_with_headers(conn);
        (first_line, body)
    }

    fn write_json_reply(conn: &mut StdTcpStream, status: &str, body: &str) {
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let _ = conn.write_all(resp.as_bytes());
        let _ = conn.flush();
    }

    #[test]
    fn keep_alive_wda_response_completes_immediately_without_waiting_for_eof() {
        // Reproduces real Appium WDA 16.x behavior: responds with HTTP/1.1 +
        // Content-Length and holds the socket open despite `Connection: close`.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut req = [0u8; 512];
            let _ = conn.read(&mut req);
            let body = br#"{"value":{"ready":true},"sessionId":"abc"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            conn.write_all(resp.as_bytes()).unwrap();
            conn.write_all(body).unwrap();
            conn.flush().unwrap();
            let _ = hold_rx.recv_timeout(Duration::from_secs(5));
        });

        let ports = WdaPorts {
            http: port,
            mjpeg: DEFAULT_MJPEG_PORT,
        };
        let provider = TcpWdaProvider {
            host: "127.0.0.1".into(),
            connect_timeout: Duration::from_secs(2),
            label: "test-wda".into(),
        };
        let started = Instant::now();
        let val = rt()
            .block_on(
                WdaClient::new(&provider)
                    .with_ports(ports)
                    .with_timeout(Duration::from_secs(2))
                    .status(),
            )
            .expect("idevice WdaClient must not time out on keep-alive WDA response");
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "should complete immediately on Content-Length, took {:?}",
            started.elapsed()
        );
        assert_eq!(val["sessionId"], "abc");
        let _ = hold_tx.send(());
        server.join().unwrap();
    }

    #[test]
    fn second_usb_device_invalidates_shared_tcp_override_but_keeps_usbmux_and_remote_routes() {
        let mut st = WdaState::default();
        st.publish_connected_udids(1, udids(&["A"]));
        let shared = WdaRoute::SharedTcp {
            port: 8100,
            epoch: st.topology_epoch,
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
        assert_eq!(
            st.sessions
                .get(&WdaState::session_key("A", shared))
                .map(String::as_str),
            Some("shared-sess")
        );
        assert_eq!(
            st.sessions
                .get(&WdaState::session_key("A", usbmux))
                .map(String::as_str),
            Some("usb-sess")
        );

        st.publish_connected_udids(2, udids(&["A", "B"]));
        assert!(!st.route_is_valid("A", shared));
        assert!(st.route_is_valid("A", usbmux));
        assert!(st.route_is_valid("B", usbmux));
        assert!(st.route_is_valid("remote://10.223.179.181:8100", remote));
        assert!(
            !st.sessions
                .contains_key(&WdaState::session_key("A", shared))
        );
        assert_eq!(
            st.sessions
                .get(&WdaState::session_key("A", usbmux))
                .map(String::as_str),
            Some("usb-sess")
        );
    }

    #[test]
    fn power_lock_key_toggles_unlock_when_locked_and_lock_when_unlocked() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_srv = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            // Serve 4 requests: locked? -> true, unlock; then locked? -> false, lock.
            for reply in [
                r#"{"value":true,"sessionId":"s1"}"#,
                r#"{"value":null,"sessionId":"s1"}"#,
                r#"{"value":false,"sessionId":"s1"}"#,
                r#"{"value":null,"sessionId":"s1"}"#,
            ] {
                let (mut conn, _) = listener.accept().unwrap();
                let (first_line, _) = read_http_request(&mut conn);
                seen_srv.lock().unwrap().push(first_line);
                write_json_reply(&mut conn, "200 OK", reply);
            }
        });

        let provider = TcpWdaProvider {
            host: "127.0.0.1".into(),
            connect_timeout: Duration::from_secs(2),
            label: "test-toggle".into(),
        };
        rt().block_on(async {
            toggle_lock_or_wake(&provider, None, port, Duration::from_secs(2))
                .await
                .unwrap();
            toggle_lock_or_wake(&provider, None, port, Duration::from_secs(2))
                .await
                .unwrap();
        });
        server.join().unwrap();

        let paths = seen.lock().unwrap();
        assert_eq!(paths.len(), 4);
        assert!(paths[0].starts_with("GET /wda/locked "), "{paths:?}");
        assert!(paths[1].starts_with("POST /wda/unlock "), "{paths:?}");
        assert!(paths[2].starts_with("GET /wda/locked "), "{paths:?}");
        assert!(paths[3].starts_with("POST /wda/lock "), "{paths:?}");
    }

    #[test]
    fn launch_app_posts_wda_apps_launch_and_preserves_session_cache() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<(String, Vec<u8>)>::new()));
        let seen_srv = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let req = read_http_request(&mut conn);
            seen_srv.lock().unwrap().push(req);
            write_json_reply(
                &mut conn,
                "200 OK",
                r#"{"value":null,"sessionId":"s-launch"}"#,
            );
        });

        let (info, route) = remote_test_phone(port);
        {
            let mut st = state().lock().unwrap();
            st.record_session(&info.serial, route, "s-launch".into());
            st.mark_session_configured(&info.serial, route, "s-launch");
        }

        let mut req = empty_req(ActionKind::LaunchApp);
        req.app = Some("com.apple.Preferences".into());
        let out = perform(&info, &req).expect("launch_app should succeed");
        server.join().unwrap();

        assert_eq!(out.note.as_deref(), Some("launched com.apple.Preferences"));
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert!(
            requests[0]
                .0
                .starts_with("POST /session/s-launch/wda/apps/launch "),
            "{:?}",
            requests[0].0
        );
        let parsed: Value = serde_json::from_slice(&requests[0].1).unwrap();
        assert_eq!(parsed, json!({ "bundleId": "com.apple.Preferences" }));
        assert_eq!(
            state()
                .lock()
                .unwrap()
                .sessions
                .get(&WdaState::session_key(&info.serial, route))
                .map(String::as_str),
            Some("s-launch")
        );
        stop_tunnels(&info.serial);
    }

    #[test]
    fn probe_now_async_works_inside_rt_block_on_without_panic() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut conn);
            write_json_reply(
                &mut conn,
                "200 OK",
                r#"{"value":{"ready":true},"sessionId":"s-probe"}"#,
            );
        });

        let serial = format!("remote://127.0.0.1:{port}");
        let target = WdaTarget::remote_wda(serial.clone());
        let ok = rt().block_on(async { probe_now_async(&target).await });
        server.join().unwrap();
        assert!(ok);
        stop_tunnels(&serial);
    }

    #[test]
    fn swipe_and_scroll_use_w3c_actions_with_zero_pre_drag_hold() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<(String, Vec<u8>)>::new()));
        let seen_srv = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut conn, _) = listener.accept().unwrap();
                let req = read_http_request(&mut conn);
                seen_srv.lock().unwrap().push(req);
                write_json_reply(
                    &mut conn,
                    "200 OK",
                    r#"{"value":null,"sessionId":"s-swipe"}"#,
                );
            }
        });

        let (info, route) = remote_test_phone(port);
        {
            let mut st = state().lock().unwrap();
            st.record_session(&info.serial, route, "s-swipe".into());
            st.mark_session_configured(&info.serial, route, "s-swipe");
            st.record_metric(&info.serial, route, (393.0, 852.0, 3.0));
        }

        let mut swipe_req = empty_req(ActionKind::Swipe);
        swipe_req.start_coordinate = Some((300.0, 1800.0));
        swipe_req.coordinate = Some((300.0, 600.0));
        swipe_req.duration_ms = Some(420);
        perform(&info, &swipe_req).expect("swipe should succeed");

        let mut scroll_req = empty_req(ActionKind::Scroll);
        scroll_req.scroll_direction = Some(ScrollDirection::Down);
        scroll_req.scroll_amount = Some(3);
        perform(&info, &scroll_req).expect("scroll should succeed");
        server.join().unwrap();

        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 2);
        for (idx, (line, body)) in requests.iter().enumerate() {
            assert!(
                line.starts_with("POST /session/s-swipe/actions "),
                "req {idx} must hit W3C /actions, got {line}"
            );
            let payload: Value = serde_json::from_slice(body).unwrap();
            let steps = payload["actions"][0]["actions"].as_array().unwrap();
            assert_eq!(steps.len(), 4, "no pre-drag pause allowed: {steps:?}");
            assert_eq!(steps[0]["type"], "pointerMove");
            assert_eq!(steps[0]["duration"], 0);
            assert_eq!(steps[1]["type"], "pointerDown");
            assert_eq!(steps[2]["type"], "pointerMove");
            assert_eq!(steps[3]["type"], "pointerUp");
            if idx == 0 {
                assert_eq!(steps[0]["x"], 100);
                assert_eq!(steps[0]["y"], 600);
                assert_eq!(steps[2]["x"], 100);
                assert_eq!(steps[2]["y"], 200);
                assert_eq!(steps[2]["duration"], 420);
            } else {
                assert!(steps[2]["duration"].as_u64().unwrap_or(0) > 0);
            }
        }
        stop_tunnels(&info.serial);
    }

    #[test]
    fn tap_is_single_shot_and_retries_stale_session_but_not_code_41() {
        // 1) Direct 1-shot tap + 2) stale local.pid.0 retry + 3) Code=41 no retry.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_srv = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            let replies = [
                ("200 OK", r#"{"value":null,"sessionId":"s1"}"#),
                (
                    "500 Internal Server Error",
                    r#"{"value":{"error":"unknown error","message":"The application local.pid.0 is not running"}}"#,
                ),
                ("200 OK", r#"{"sessionId":"s2","value":{"sessionId":"s2"}}"#),
                ("200 OK", r#"{"value":{}}"#),
                ("200 OK", r#"{"value":null,"sessionId":"s2"}"#),
                (
                    "500 Internal Server Error",
                    r#"{"value":{"error":"unknown error","message":"XCTDaemonErrorDomain Code=41 Not authorized for performing UI testing actions"}}"#,
                ),
            ];
            for (status, body) in replies {
                let (mut conn, _) = listener.accept().unwrap();
                let (line, _) = read_http_request(&mut conn);
                seen_srv.lock().unwrap().push(line);
                write_json_reply(&mut conn, status, body);
            }
        });

        let (info, route) = remote_test_phone(port);
        {
            let mut st = state().lock().unwrap();
            st.record_session(&info.serial, route, "s1".into());
            st.mark_session_configured(&info.serial, route, "s1");
            st.record_metric(&info.serial, route, (393.0, 852.0, 3.0));
        }

        let mut tap = empty_req(ActionKind::Tap);
        tap.coordinate = Some((300.0, 600.0));

        // 1-shot tap
        perform(&info, &tap).expect("direct tap should succeed in 1 request");
        // Stale session local.pid.0 -> POST /session -> POST /appium/settings -> retry on s2
        perform(&info, &tap).expect("stale session tap should retry once on fresh session");
        // Code=41 -> fails immediately with locked hint, preserves s2
        let locked_err = perform(&info, &tap).expect_err("Code=41 must fail");
        server.join().unwrap();

        assert!(locked_err.contains("locked"), "{locked_err}");
        let paths = seen.lock().unwrap();
        assert_eq!(paths.len(), 6, "{paths:?}");
        assert!(paths[0].starts_with("POST /session/s1/actions "));
        assert!(paths[1].starts_with("POST /session/s1/actions "));
        assert!(paths[2].starts_with("POST /session "));
        assert!(paths[3].starts_with("POST /session/s2/appium/settings "));
        assert!(paths[4].starts_with("POST /session/s2/actions "));
        assert!(paths[5].starts_with("POST /session/s2/actions "));
        assert_eq!(
            state()
                .lock()
                .unwrap()
                .sessions
                .get(&WdaState::session_key(&info.serial, route))
                .map(String::as_str),
            Some("s2")
        );
        stop_tunnels(&info.serial);
    }

    #[test]
    fn ui_tree_does_not_reset_session_or_retry_on_code_41() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let seen_srv = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            // 1) Raise snapshot limits to FullTree before /source.
            let (l1, b1) = read_http_request(&mut conn);
            seen_srv
                .lock()
                .unwrap()
                .push((l1, serde_json::from_slice(&b1).unwrap_or(Value::Null)));
            write_json_reply(&mut conn, "200 OK", r#"{"value":{}}"#);

            // 2) GET /source returns Code=41 (locked).
            let (l2, b2) = read_http_request(&mut conn);
            seen_srv
                .lock()
                .unwrap()
                .push((l2, serde_json::from_slice(&b2).unwrap_or(Value::Null)));
            write_json_reply(
                &mut conn,
                "500 Internal Server Error",
                r#"{"value":{"error":"unknown error","message":"XCTDaemonErrorDomain Code=41 Not authorized for performing UI testing actions"}}"#,
            );

            // 3) Interactive snapshot limits (1/1) MUST still be restored even after /source fails.
            let (l3, b3) = read_http_request(&mut conn);
            seen_srv
                .lock()
                .unwrap()
                .push((l3, serde_json::from_slice(&b3).unwrap_or(Value::Null)));
            write_json_reply(&mut conn, "200 OK", r#"{"value":{}}"#);
        });

        let (info, route) = remote_test_phone(port);
        {
            let mut st = state().lock().unwrap();
            st.record_session(&info.serial, route, "s-tree".into());
            st.mark_session_configured(&info.serial, route, "s-tree");
            st.record_metric(&info.serial, route, (393.0, 852.0, 3.0));
        }

        let err = ui_tree(&info.serial).expect_err("locked ui_tree must fail");
        server.join().unwrap();
        assert!(err.contains("locked"), "{err}");
        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 3, "{reqs:?}");
        assert!(
            reqs[0]
                .0
                .starts_with("POST /session/s-tree/appium/settings ")
        );
        assert_eq!(reqs[0].1["settings"]["snapshotMaxDepth"], 50);
        assert_eq!(reqs[0].1["settings"]["snapshotMaxChildren"], i32::MAX);
        assert!(reqs[1].0.starts_with("GET /session/s-tree/source "));
        assert!(
            reqs[2]
                .0
                .starts_with("POST /session/s-tree/appium/settings ")
        );
        assert_eq!(reqs[2].1["settings"]["snapshotMaxDepth"], 1);
        assert_eq!(reqs[2].1["settings"]["snapshotMaxChildren"], 1);
        let st = state().lock().unwrap();
        let key = WdaState::session_key(&info.serial, route);
        assert_eq!(st.sessions.get(&key).map(String::as_str), Some("s-tree"));
        assert_eq!(
            st.snapshot_modes.get(&key).copied(),
            Some(SnapshotMode::Interactive)
        );
        drop(st);
        stop_tunnels(&info.serial);
    }

    #[test]
    fn raw_wda_json_handles_chunked_trailing_bytes_and_error_bodies() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            // 1) Chunked response on keep-alive socket (held open until hold_rx).
            let (mut c1, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut c1);
            let part1 = br#"{"value":{"#;
            let part2 = br#""ok":true}}"#;
            let chunked_raw = format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                part1.len(),
                std::str::from_utf8(part1).unwrap(),
                part2.len(),
                std::str::from_utf8(part2).unwrap(),
            );
            c1.write_all(chunked_raw.as_bytes()).unwrap();
            c1.flush().unwrap();

            // 2) Content-Length with trailing garbage bytes past Content-Length.
            let (mut c2, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut c2);
            let body = br#"{"value":42}"#;
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            c2.write_all(resp.as_bytes()).unwrap();
            c2.write_all(body).unwrap();
            c2.write_all(b"TRAILING-GARBAGE").unwrap();
            c2.flush().unwrap();

            // 3) HTTP 500 with W3C error body.
            let (mut c3, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut c3);
            write_json_reply(
                &mut c3,
                "500 Internal Server Error",
                r#"{"value":{"error":"unknown error","message":"w3c boom detail"}}"#,
            );

            // 4) HTTP 200 with non-zero JSONWP status.
            let (mut c4, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut c4);
            write_json_reply(
                &mut c4,
                "200 OK",
                r#"{"status":13,"value":{"message":"jsonwp failure"}}"#,
            );

            // 5) Oversized Content-Length (> 16 MiB cap).
            let (mut c5, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut c5);
            let _ = c5.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 20000000\r\n\r\n");
            let _ = c5.flush();

            let _ = hold_rx.recv_timeout(Duration::from_secs(5));
            drop(c1);
        });

        let provider = TcpWdaProvider {
            host: "127.0.0.1".into(),
            connect_timeout: Duration::from_secs(2),
            label: "test-http".into(),
        };

        rt().block_on(async {
            let started = Instant::now();
            let chunked = raw_wda_json(
                &provider,
                port,
                "GET",
                "/status",
                None,
                Duration::from_secs(2),
            )
            .await
            .expect("chunked response must decode cleanly");
            assert_eq!(chunked["value"]["ok"], true);
            assert!(
                started.elapsed() < Duration::from_millis(500),
                "chunked keep-alive response should complete immediately"
            );

            let exact = raw_wda_json(
                &provider,
                port,
                "GET",
                "/exact",
                None,
                Duration::from_secs(2),
            )
            .await
            .expect("trailing bytes past Content-Length must be ignored");
            assert_eq!(exact["value"], 42);

            let err500 = raw_wda_json(&provider, port, "GET", "/err", None, Duration::from_secs(2))
                .await
                .expect_err("HTTP 500 must fail");
            assert_eq!(err500.status, Some(500));
            assert!(err500.message.contains("w3c boom detail"), "{err500:?}");

            let err_jsonwp = raw_wda_json(
                &provider,
                port,
                "GET",
                "/jsonwp",
                None,
                Duration::from_secs(2),
            )
            .await
            .expect_err("non-zero JSONWP status must fail");
            assert!(
                err_jsonwp.message.contains("jsonwp failure"),
                "{err_jsonwp:?}"
            );

            let err_big = raw_wda_json(
                &provider,
                port,
                "GET",
                "/huge",
                None,
                Duration::from_secs(2),
            )
            .await
            .expect_err("oversized Content-Length must be rejected");
            assert!(err_big.message.contains("exceeds"), "{err_big:?}");
        });
        let _ = hold_tx.send(());
        server.join().unwrap();
    }

    #[test]
    fn probe_for_discovery_uses_standalone_screens_and_caches_steady_state_polls() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_srv = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            // Keep-alive socket handles:
            // 1st probe: GET /status + GET /wda/screens
            // 2nd probe (after invalidate_probe): GET /status ONLY (metrics cached!)
            let (mut conn, _) = listener.accept().unwrap();
            for _ in 0..3 {
                let (line, _) = read_http_request(&mut conn);
                seen_srv.lock().unwrap().push(line.clone());
                if line.starts_with("GET /status ") {
                    write_json_reply(
                        &mut conn,
                        "200 OK",
                        r#"{"value":{"ready":true},"sessionId":null}"#,
                    );
                } else if line.starts_with("GET /wda/screens ") {
                    write_json_reply(
                        &mut conn,
                        "200 OK",
                        r#"{"value":[
                            {"displayId":2,"isMain":false,"scale":2,"bounds":{"x":0,"y":0,"width":1920,"height":1080}},
                            {"displayId":1,"isMain":true,"scale":3,"bounds":{"x":0,"y":0,"width":1179,"height":2556}}
                        ]}"#,
                    );
                } else {
                    write_json_reply(
                        &mut conn,
                        "500 Internal Server Error",
                        r#"{"value":{"message":"unexpected main-thread WDA call"}}"#,
                    );
                }
            }
        });

        let serial = format!("remote://127.0.0.1:{port}");
        let dims1 = probe_for_discovery(&serial);
        invalidate_probe(&serial);
        let dims2 = probe_for_discovery(&serial);
        server.join().unwrap();

        assert_eq!(dims1, Some((1179, 2556)));
        assert_eq!(dims2, Some((1179, 2556)));
        let paths = seen.lock().unwrap();
        assert_eq!(paths.len(), 3, "{paths:?}");
        assert!(paths[0].starts_with("GET /status "));
        assert!(paths[1].starts_with("GET /wda/screens "));
        assert!(paths[2].starts_with("GET /status "));
        assert!(!paths.iter().any(|p| p.starts_with("POST /session")));
        assert!(!paths.iter().any(|p| p.starts_with("GET /wda/screen ")));
        stop_tunnels(&serial);
    }

    #[test]
    fn unlock_wda_stops_after_one_request_on_http_500_passcode_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let count = Arc::new(AtomicU64::new(0));
        let count_srv = Arc::clone(&count);
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut conn);
            count_srv.fetch_add(1, Ordering::SeqCst);
            write_json_reply(
                &mut conn,
                "500 Internal Server Error",
                r#"{"value":{"error":"unknown error","message":"Device was not unlocked"}}"#,
            );
        });

        let provider = TcpWdaProvider {
            host: "127.0.0.1".into(),
            connect_timeout: Duration::from_secs(2),
            label: "test-unlock-500".into(),
        };
        let err = rt()
            .block_on(unlock_wda(&provider, None, port, Duration::from_secs(2)))
            .expect_err("HTTP 500 unlock must fail");
        server.join().unwrap();

        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert!(err.message.contains("passcode"), "{err:?}");
    }

    #[test]
    fn empty_type_is_noop_without_wda_request() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _ = listener.set_nonblocking(true);
        let (info, _) = remote_test_phone(port);
        let mut req = empty_req(ActionKind::Type);
        req.text = Some(String::new());
        let out = perform(&info, &req).expect("empty Type must be a no-op");
        assert!(out.note.is_none());
        assert!(
            listener.accept().is_err(),
            "empty Type must not connect to WDA"
        );
    }

    #[test]
    fn wda_scale_uses_standalone_screens_and_propagates_errors_without_fallback() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_srv = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            // 1) Error on /wda/screens -> propagated immediately, zero /wda/screen fallback.
            let (mut c1, _) = listener.accept().unwrap();
            let (line1, _) = read_http_request(&mut c1);
            seen_srv.lock().unwrap().push(line1);
            write_json_reply(
                &mut c1,
                "500 Internal Server Error",
                r#"{"value":{"message":"screens unavailable"}}"#,
            );

            // 2) Success on /wda/screens -> cached in WdaState::metrics.
            let (mut c2, _) = listener.accept().unwrap();
            let (line2, _) = read_http_request(&mut c2);
            seen_srv.lock().unwrap().push(line2);
            write_json_reply(
                &mut c2,
                "200 OK",
                r#"{"value":[{"displayId":1,"isMain":true,"scale":2,"bounds":{"x":0,"y":0,"width":750,"height":1334}}]}"#,
            );
        });

        let (info, route) = remote_test_phone(port);
        let provider = TcpWdaProvider {
            host: "127.0.0.1".into(),
            connect_timeout: Duration::from_secs(2),
            label: "test-scale".into(),
        };
        let err = rt()
            .block_on(wda_scale(&info.serial, route, &provider, None, port))
            .expect_err("wda_scale must propagate /wda/screens errors without silent (3.0, 3.0)");
        assert!(err.message.contains("screens unavailable"), "{err:?}");
        assert!(
            !state()
                .lock()
                .unwrap()
                .metrics
                .contains_key(&WdaState::session_key(&info.serial, route)),
            "failed scale must never be cached in WdaState::metrics"
        );

        let scale = rt()
            .block_on(wda_scale(&info.serial, route, &provider, None, port))
            .expect("wda_scale should succeed once /wda/screens answers");
        let cached = rt()
            .block_on(wda_scale(&info.serial, route, &provider, None, port))
            .expect("cached wda_scale must not hit WDA again");
        server.join().unwrap();

        assert_eq!(scale, (2.0, 2.0));
        assert_eq!(cached, (2.0, 2.0));
        let paths = seen.lock().unwrap();
        assert_eq!(paths.len(), 2, "{paths:?}");
        assert!(paths[0].starts_with("GET /wda/screens "));
        assert!(paths[1].starts_with("GET /wda/screens "));
        stop_tunnels(&info.serial);
    }

    #[test]
    fn select_usb_device_and_dedup_pick_max_device_id_and_map_lockdown_errors() {
        let devices = vec![
            UsbmuxdDevice {
                connection_type: Connection::Usb,
                udid: "0000813000125586187A8D3A".into(),
                device_id: 4,
            },
            UsbmuxdDevice {
                connection_type: Connection::Usb,
                udid: "00008130-00125586187A8D3A".into(),
                device_id: 19,
            },
            UsbmuxdDevice {
                connection_type: Connection::Network(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5))),
                udid: "00008130-00125586187A8D3A".into(),
                device_id: 99,
            },
        ];
        let picked = select_usb_device_for_udid(devices.clone(), "00008130-00125586187A8D3A")
            .expect("should find USB device");
        assert_eq!(picked.device_id, 19);

        let deduped = dedup_usb_devices_max_id(devices);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].device_id, 19);

        assert!(
            lockdown_pairing_note(&IdeviceError::InvalidHostID)
                .unwrap()
                .contains("Trust This Computer")
        );
        assert!(
            lockdown_pairing_note(&IdeviceError::DeviceLocked)
                .unwrap()
                .contains("Unlock")
        );
        assert!(
            lockdown_pairing_note(&IdeviceError::UnknownErrorType("PasswordProtected".into()))
                .unwrap()
                .contains("Unlock")
        );
    }

    #[test]
    fn format_host_port_brackets_bare_ipv6() {
        assert_eq!(format_host_port("10.223.1.5", 9100), "10.223.1.5:9100");
        assert_eq!(format_host_port("mac.mesh", 9100), "mac.mesh:9100");
        assert_eq!(
            format_host_port("fd65:7261:6d65::1", 9100),
            "[fd65:7261:6d65::1]:9100"
        );
        assert_eq!(format_host_port("[::1]", 9100), "[::1]:9100");
    }

    #[test]
    fn fallback_warn_rate_limiting_throttles_and_resets_on_clear() {
        let mut st = WdaState::default();
        let route = WdaRoute::Usbmux {
            device_port: DEFAULT_WDA_PORT,
        };
        let serial = "00008130-00125586187A8D3A";
        let t0 = Instant::now();
        assert!(st.should_warn_fallback(serial, route, FallbackWarnKind::LockdownError, t0));
        assert!(!st.should_warn_fallback(
            serial,
            route,
            FallbackWarnKind::LockdownError,
            t0 + Duration::from_secs(5),
        ));
        assert!(st.should_warn_fallback(
            serial,
            route,
            FallbackWarnKind::LockdownPairing,
            t0 + Duration::from_secs(5),
        ));
        assert!(st.should_warn_fallback(
            serial,
            route,
            FallbackWarnKind::LockdownError,
            t0 + FALLBACK_WARN_INTERVAL,
        ));
        st.clear_fallback_warn(serial, route, FallbackWarnKind::LockdownError);
        assert!(st.should_warn_fallback(
            serial,
            route,
            FallbackWarnKind::LockdownError,
            t0 + FALLBACK_WARN_INTERVAL + Duration::from_secs(1),
        ));
    }

    #[test]
    fn probe_wda_dimensions_propagates_error_when_wda_screens_fails() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_srv = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let (l1, _) = read_http_request(&mut conn);
            seen_srv.lock().unwrap().push(l1);
            write_json_reply(
                &mut conn,
                "200 OK",
                r#"{"value":{"ready":true},"sessionId":null}"#,
            );

            let (l2, _) = read_http_request(&mut conn);
            seen_srv.lock().unwrap().push(l2);
            write_json_reply(
                &mut conn,
                "500 Internal Server Error",
                r#"{"value":{"message":"screens unavailable"}}"#,
            );
        });

        let serial = format!("remote://127.0.0.1:{port}");
        let target = WdaTarget::remote_wda(serial.clone());
        let err = rt()
            .block_on(probe_for_discovery_detailed_async(&target))
            .expect_err("failed /wda/screens must propagate error without hardcoded (1179, 2556)");
        server.join().unwrap();
        assert!(err.contains("screens unavailable"), "{err}");
        let paths = seen.lock().unwrap();
        assert_eq!(paths.len(), 2, "{paths:?}");
        assert!(paths[0].starts_with("GET /status "));
        assert!(paths[1].starts_with("GET /wda/screens "));
        stop_tunnels(&serial);
    }

    #[test]
    fn perform_succeeds_with_none_shot_when_post_action_screenshot_fails() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let (line1, _) = read_http_request(&mut conn);
            assert!(
                line1.starts_with("POST /session/s-shot/actions "),
                "{line1}"
            );
            write_json_reply(&mut conn, "200 OK", r#"{"value":null}"#);

            let (line2, _) = read_http_request(&mut conn);
            assert!(
                line2.starts_with("GET /session/s-shot/screenshot "),
                "{line2}"
            );
            write_json_reply(
                &mut conn,
                "500 Internal Server Error",
                r#"{"value":{"message":"XCTDaemonErrorDomain Code=41 Not authorized for performing UI testing actions"}}"#,
            );
        });

        let (info, route) = remote_test_phone(port);
        {
            let mut st = state().lock().unwrap();
            st.record_session(&info.serial, route, "s-shot".into());
            st.mark_session_configured(&info.serial, route, "s-shot");
            st.record_metric(&info.serial, route, (393.0, 852.0, 3.0));
        }

        let mut req = empty_req(ActionKind::Tap);
        req.coordinate = Some((300.0, 600.0));
        req.screenshot = true;
        let out = perform(&info, &req).expect("tap must succeed even if post-action capture fails");
        server.join().unwrap();
        assert!(out.shot.is_none());
        stop_tunnels(&info.serial);
    }

    #[test]
    fn parse_wda_screens_value_selects_main_screen_and_rejects_invalid_payloads() {
        let payload = json!({
            "value": [
                {
                    "displayId": 2,
                    "isMain": false,
                    "scale": 2,
                    "bounds": { "x": 0, "y": 0, "width": 1920, "height": 1080 }
                },
                {
                    "displayId": 1,
                    "isMain": true,
                    "scale": 3,
                    "bounds": { "x": 0, "y": 0, "width": 1179, "height": 2556 }
                }
            ]
        });
        assert_eq!(parse_wda_screens_value(&payload), Ok((393.0, 852.0, 3.0)));
        assert!(parse_wda_screens_value(&json!({"value": []})).is_err());
        assert!(
            parse_wda_screens_value(&json!({
                "value": [{"isMain": true, "scale": 0, "bounds": {"width": 1179, "height": 2556}}]
            }))
            .is_err()
        );
    }

    #[test]
    fn wda_tap_double_tap_and_long_press_use_w3c_actions_only() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let seen_srv = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            for _ in 0..3 {
                let (line, body) = read_http_request(&mut conn);
                seen_srv
                    .lock()
                    .unwrap()
                    .push((line, serde_json::from_slice(&body).unwrap_or(Value::Null)));
                write_json_reply(&mut conn, "200 OK", r#"{"value":null}"#);
            }
        });

        let (info, route) = remote_test_phone(port);
        {
            let mut st = state().lock().unwrap();
            st.record_session(&info.serial, route, "s-act".into());
            st.mark_session_configured(&info.serial, route, "s-act");
            st.record_metric(&info.serial, route, (393.0, 852.0, 3.0));
        }

        let mut tap = empty_req(ActionKind::Tap);
        tap.coordinate = Some((300.0, 600.0));
        perform(&info, &tap).expect("tap via /actions");

        let mut dbl = empty_req(ActionKind::DoubleTap);
        dbl.coordinate = Some((300.0, 600.0));
        perform(&info, &dbl).expect("double tap via /actions");

        let mut hold = empty_req(ActionKind::LongPress);
        hold.coordinate = Some((300.0, 600.0));
        hold.duration_ms = Some(450);
        perform(&info, &hold).expect("long press via /actions");
        server.join().unwrap();

        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 3, "{reqs:?}");
        for (line, _) in reqs.iter() {
            assert!(line.starts_with("POST /session/s-act/actions "), "{line}");
        }
        assert_eq!(
            reqs[0].1["actions"][0]["actions"].as_array().unwrap().len(),
            3
        );
        assert_eq!(
            reqs[1].1["actions"][0]["actions"].as_array().unwrap().len(),
            6
        );
        assert_eq!(reqs[2].1["actions"][0]["actions"][2]["duration"], 450);
        stop_tunnels(&info.serial);
    }

    #[test]
    fn ui_tree_raises_snapshot_limits_for_source_and_restores_interactive_limits() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let seen_srv = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let (l1, b1) = read_http_request(&mut conn);
            seen_srv
                .lock()
                .unwrap()
                .push((l1, serde_json::from_slice(&b1).unwrap_or(Value::Null)));
            write_json_reply(&mut conn, "200 OK", r#"{"value":{}}"#);

            let (l2, b2) = read_http_request(&mut conn);
            seen_srv
                .lock()
                .unwrap()
                .push((l2, serde_json::from_slice(&b2).unwrap_or(Value::Null)));
            write_json_reply(
                &mut conn,
                "200 OK",
                r#"{"value":"<XCUIElementTypeApplication name=\"SpringBoard\" x=\"0\" y=\"0\" width=\"393\" height=\"852\" visible=\"true\" enabled=\"true\"/>"}"#,
            );

            let (l3, b3) = read_http_request(&mut conn);
            seen_srv
                .lock()
                .unwrap()
                .push((l3, serde_json::from_slice(&b3).unwrap_or(Value::Null)));
            write_json_reply(&mut conn, "200 OK", r#"{"value":{}}"#);
        });

        let (info, route) = remote_test_phone(port);
        {
            let mut st = state().lock().unwrap();
            st.record_session(&info.serial, route, "s-ok".into());
            st.mark_session_configured(&info.serial, route, "s-ok");
            st.record_metric(&info.serial, route, (393.0, 852.0, 3.0));
        }

        let tree = ui_tree(&info.serial).expect("ui_tree should succeed");
        server.join().unwrap();
        assert!(!tree.roots.is_empty());

        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 3, "{reqs:?}");
        assert!(reqs[0].0.starts_with("POST /session/s-ok/appium/settings "));
        assert_eq!(reqs[0].1["settings"]["snapshotMaxDepth"], 50);
        assert_eq!(reqs[0].1["settings"]["snapshotMaxChildren"], i32::MAX);
        assert!(reqs[1].0.starts_with("GET /session/s-ok/source "));
        assert!(reqs[2].0.starts_with("POST /session/s-ok/appium/settings "));
        assert_eq!(reqs[2].1["settings"]["snapshotMaxDepth"], 1);
        assert_eq!(reqs[2].1["settings"]["snapshotMaxChildren"], 1);
        stop_tunnels(&info.serial);
    }

    #[test]
    fn raw_wda_json_rejects_malformed_content_length() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut conn);
            let _ = conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: nope\r\n\r\n{}");
            let _ = conn.flush();
        });

        let provider = TcpWdaProvider {
            host: "127.0.0.1".into(),
            connect_timeout: Duration::from_secs(2),
            label: "test-bad-cl".into(),
        };
        let err = rt()
            .block_on(raw_wda_json(
                &provider,
                port,
                "GET",
                "/status",
                None,
                Duration::from_secs(2),
            ))
            .expect_err("malformed Content-Length must fail");
        server.join().unwrap();
        assert!(err.message.contains("Content-Length"), "{err:?}");
    }

    #[test]
    fn http_keep_alive_pool_reuses_socket_and_reconnects_once_on_stale_eof() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let accepts_srv = accepts.clone();

        let server = std::thread::spawn(move || {
            // Connection #1 serves two keep-alive requests, then closes (simulating idle timeout).
            let (mut conn1, _) = listener.accept().unwrap();
            accepts_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (req1, headers1, _) = read_http_request_with_headers(&mut conn1);
            assert!(req1.contains("GET /status HTTP/1.1"));
            assert!(
                headers1
                    .to_ascii_lowercase()
                    .contains("connection: keep-alive"),
                "expected Connection: keep-alive header, got: {headers1}"
            );
            write_json_reply(
                &mut conn1,
                "200 OK",
                r#"{"value":{"ready":true},"sessionId":"s1"}"#,
            );

            let (req2, _) = read_http_request(&mut conn1);
            assert!(req2.contains("GET /wda/screen HTTP/1.1"));
            write_json_reply(
                &mut conn1,
                "200 OK",
                r#"{"value":{"statusBarSize":{"width":390,"height":844},"scale":3}}"#,
            );
            drop(conn1);

            // Connection #2 handles the 3rd request after transparent 1-shot reconnect on EOF.
            let (mut conn2, _) = listener.accept().unwrap();
            accepts_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (req3, _) = read_http_request(&mut conn2);
            assert!(req3.contains("GET /status HTTP/1.1"));
            write_json_reply(
                &mut conn2,
                "200 OK",
                r#"{"value":{"ready":true},"sessionId":"s1"}"#,
            );
        });

        let (info, route) = remote_test_phone(port);
        let provider = TcpWdaProvider {
            host: "127.0.0.1".into(),
            connect_timeout: Duration::from_secs(2),
            label: "test-keepalive".into(),
        };
        let pool = http_conn_slot(&info.serial, route, port);

        rt().block_on(async {
            let r1 = raw_wda_json_pooled(
                &provider,
                pool.as_ref(),
                port,
                "GET",
                "/status",
                None,
                Duration::from_secs(2),
            )
            .await
            .expect("first keep-alive request");
            assert_eq!(r1.get("sessionId").and_then(Value::as_str), Some("s1"));
            assert_eq!(accepts.load(std::sync::atomic::Ordering::SeqCst), 1);

            let r2 = raw_wda_json_pooled(
                &provider,
                pool.as_ref(),
                port,
                "GET",
                "/wda/screen",
                None,
                Duration::from_secs(2),
            )
            .await
            .expect("second keep-alive request reuses socket");
            assert_eq!(r2["value"]["scale"].as_u64(), Some(3));
            assert_eq!(
                accepts.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "second request must reuse the first TCP connection"
            );

            // Wait briefly for server drop(conn1) FIN to arrive so the 3rd request hits EOF on pooled socket.
            tokio::time::sleep(Duration::from_millis(40)).await;
            let r3 = raw_wda_json_pooled(
                &provider,
                pool.as_ref(),
                port,
                "GET",
                "/status",
                None,
                Duration::from_secs(2),
            )
            .await
            .expect("third request must reconnect transparently once after stale EOF");
            assert_eq!(r3.get("sessionId").and_then(Value::as_str), Some("s1"));
            assert_eq!(accepts.load(std::sync::atomic::Ordering::SeqCst), 2);
        });

        server.join().unwrap();
        stop_tunnels(&info.serial);
    }

    #[test]
    fn wda_session_settings_applied_once_per_sid_and_reapplied_on_sid_change() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let settings_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_srv = settings_hits.clone();

        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            for expected_path in [
                "/session/sid-a/appium/settings",
                "/session/sid-b/appium/settings",
            ] {
                let (head, body) = read_http_request(&mut conn);
                assert!(head.contains(&format!("POST {expected_path} HTTP/1.1")));
                let json: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(json["settings"]["waitForIdleTimeout"], 0);
                assert_eq!(json["settings"]["animationCoolOffTimeout"], 0);
                assert_eq!(json["settings"]["maxTypingFrequency"], 1000);
                assert_eq!(json["settings"]["snapshotMaxDepth"], 1);
                assert_eq!(json["settings"]["snapshotMaxChildren"], 1);
                assert_eq!(json["settings"]["mjpegServerFramerate"], 60);
                assert_eq!(json["settings"]["mjpegScalingFactor"], 100);
                assert_eq!(json["settings"]["mjpegFixOrientation"], false);
                hits_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                write_json_reply(&mut conn, "200 OK", r#"{"value":{}}"#);
            }
        });

        let (info, route) = remote_test_phone(port);
        let provider = TcpWdaProvider {
            host: "127.0.0.1".into(),
            connect_timeout: Duration::from_secs(2),
            label: "test-settings".into(),
        };
        let pool = http_conn_slot(&info.serial, route, port);

        rt().block_on(async {
            apply_session_settings_if_needed(
                &info.serial,
                route,
                &provider,
                pool.as_ref(),
                port,
                "sid-a",
                Duration::from_secs(2),
            )
            .await
            .unwrap();
            // Second call for the same sid must be a cached no-op.
            apply_session_settings_if_needed(
                &info.serial,
                route,
                &provider,
                pool.as_ref(),
                port,
                "sid-a",
                Duration::from_secs(2),
            )
            .await
            .unwrap();
            assert_eq!(settings_hits.load(std::sync::atomic::Ordering::SeqCst), 1);

            // New sessionId re-applies settings once.
            apply_session_settings_if_needed(
                &info.serial,
                route,
                &provider,
                pool.as_ref(),
                port,
                "sid-b",
                Duration::from_secs(2),
            )
            .await
            .unwrap();
            assert_eq!(settings_hits.load(std::sync::atomic::Ordering::SeqCst), 2);
        });

        server.join().unwrap();
        stop_tunnels(&info.serial);
    }

    #[test]
    fn mjpeg_route_is_valid_fast_paths_usbmux_and_remote_tcp() {
        assert!(mjpeg_route_is_valid(
            "any-udid",
            WdaRoute::Usbmux { device_port: 9100 }
        ));
        assert!(mjpeg_route_is_valid(
            "remote://100.64.0.1:8100",
            WdaRoute::RemoteTcp {
                http_port: 8100,
                mjpeg_port: 9100,
            }
        ));
    }

    /// Discovers connected USB iPhones over `idevice` and captures a screenshot
    /// through WebDriverAgent with zero `libimobiledevice`:
    /// `AGENTSCREEN_IOS_USB_UDIDS=00008130-… cargo test -p agent-screen
    /// ios_usb::tests::live -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a connected iPhone running WebDriverAgent"]
    fn live() {
        let Ok(wanted) = std::env::var("AGENTSCREEN_IOS_USB_UDIDS") else {
            eprintln!("SKIP AGENTSCREEN_IOS_USB_UDIDS is not set");
            return;
        };
        let started = Instant::now();
        let found = discover();
        eprintln!("discover took {:?}", started.elapsed());
        for udid in wanted.split(',').filter(|s| !s.is_empty()) {
            let phone = found
                .iter()
                .find(|p| p.serial == udid)
                .unwrap_or_else(|| panic!("{udid} is not connected"));
            assert!(
                phone.available,
                "{udid}: discovery says {:?}",
                phone.status_note
            );
            let shot = capture(udid).expect("screenshot");
            assert!(shot.width > 0 && shot.height > 0 && !shot.png.is_empty());
            eprintln!("ok {udid}: {}x{} screenshot", shot.width, shot.height);
        }
    }
}
