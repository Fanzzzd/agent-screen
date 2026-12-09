//! Physical iPhone/iPad over USB via WebDriverAgent (WDA / XCUITest).
//!
//! Completely background: takes screenshots, reads the XCUI accessibility tree,
//! and injects touches/swipes/keys directly over localhost HTTP/1.1 tunneled
//! through `iproxy` without touching the Mac's mouse or keyboard.

use super::{ActionKind, ActionOutput, ActionRequest, PhoneShot, frame};
use agent_screen_model::phone::{
    PhoneInfo, PhoneKey, PhonePlatform, TunnelRecord, allow_shared_wda_port, http_response_len,
    ios_usb_id, is_leftover_tunnel, parse_tunnel_ledger, scroll_to_swipe, wda_point_scale,
    wda_type_timeout,
};
use agent_screen_model::phone_tree::{PhoneTree, parse_ios_xml};
use base64::Engine;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const DEFAULT_WDA_PORT: u16 = 8100;
const DEFAULT_MJPEG_PORT: u16 = 9100;
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const PROBE_TIMEOUT: Duration = Duration::from_millis(600);
const DEVICECTL_TIMEOUT: Duration = Duration::from_secs(4);
const IDEVICE_TIMEOUT: Duration = Duration::from_secs(3);
const TUNNEL_BIND_TIMEOUT: Duration = Duration::from_millis(400);
const TUNNEL_BIND_ATTEMPTS: usize = 3;

unsafe extern "C" {
    fn SSPidListensOnTcpPort(pid: i32, port: u16) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResolvedPort {
    port: u16,
    epoch: u64,
    shared: bool,
}

struct Tunnel {
    port: u16,
    child: Child,
}

#[derive(Default)]
struct WdaState {
    /// Active `iproxy <local>:8100 -u <udid>` tunnels by UDID.
    tunnels: HashMap<String, Tunnel>,
    /// Active `iproxy <local>:9100 -u <udid>` MJPEG live-stream tunnels by UDID.
    mjpeg_tunnels: HashMap<String, Tunnel>,
    /// Ports currently being bound by an in-flight `iproxy` spawn so concurrent
    /// callers never race on the same candidate port.
    pending_ports: HashSet<u16>,
    /// Cached WDA session IDs keyed by `(udid, port)` so an endpoint switch
    /// can never reuse another endpoint's session.
    sessions: HashMap<(String, u16), String>,
    /// Cached `(point_width, point_height, scale)` keyed by `(udid, port)`.
    metrics: HashMap<(String, u16), (f64, f64, f64)>,
    /// The last discovery probe's answer by UDID, when no tunnel was up:
    /// discovery starts a tunnel only for the probe, so it waits a while
    /// before starting another.
    probes: HashMap<String, (Instant, Option<(u32, u32)>)>,
    next_port: u16,
    next_mjpeg_port: u16,
    /// Exact set of USB iOS UDIDs the latest discovery saw. Shared 8100/9100
    /// ports are allowed only for that sole UDID when `len() == 1`.
    connected_udids: BTreeSet<String>,
    /// Monotonic discovery sequence so an older overlapping discovery cannot
    /// overwrite a newer USB topology snapshot.
    last_discover_seq: u64,
    /// Incremented on every `connected_udids` change so in-flight requests
    /// from an older topology cannot repopulate cleared caches.
    topology_epoch: u64,
    /// Per-UDID generation bumped by [`stop_tunnels`] so a tunnel spawned
    /// off-lock before release cannot be installed after release.
    stop_gen: HashMap<String, u64>,
    /// Global generation bumped by [`shutdown_tunnels`].
    shutdown_gen: u64,
    /// Tunnels an earlier run's ledger listed, read before this run can
    /// start one, until [`reap_leftover_tunnels`] has checked them.
    leftovers: Vec<TunnelRecord>,
}

impl WdaState {
    fn new_with_leftovers(leftovers: Vec<TunnelRecord>) -> Self {
        Self {
            next_port: 8101,
            next_mjpeg_port: 9101,
            leftovers,
            ..Default::default()
        }
    }

    fn allows_shared_port_for(&self, udid: &str) -> bool {
        allow_shared_wda_port(&self.connected_udids, udid)
    }

    /// Publish the USB UDIDs seen by discovery sequence `seq`. Ignores stale
    /// overlapping discoveries (`seq < last_discover_seq`). When the device set
    /// changes, bumps `topology_epoch`, clears discovery probes, and drops any
    /// cached sessions/metrics that belong to a departed device or a shared
    /// port while preserving live dedicated per-UDID tunnel caches.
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
        self.probes.clear();
        let connected = &self.connected_udids;
        let tunnels = &self.tunnels;
        let retain_dedicated = |udid: &String, port: u16| {
            connected.contains(udid) && tunnels.get(udid).is_some_and(|t| t.port == port)
        };
        self.sessions
            .retain(|(udid, port), _| retain_dedicated(udid, *port));
        self.metrics
            .retain(|(udid, port), _| retain_dedicated(udid, *port));
        true
    }

    fn stop_token(&self, udid: &str) -> (u64, u64) {
        (
            self.shutdown_gen,
            self.stop_gen.get(udid).copied().unwrap_or(0),
        )
    }

    fn bump_stop_gen(&mut self, udid: &str) {
        self.stop_gen
            .entry(udid.to_string())
            .and_modify(|g| *g = g.wrapping_add(1))
            .or_insert(1);
    }

    fn route_is_valid(&self, udid: &str, route: ResolvedPort) -> bool {
        if !route.shared {
            return true;
        }
        self.topology_epoch == route.epoch && self.allows_shared_port_for(udid)
    }

    fn can_cache(&self, udid: &str, route: ResolvedPort) -> bool {
        if self.topology_epoch != route.epoch {
            return false;
        }
        self.route_is_valid(udid, route)
    }

    fn record_session(&mut self, udid: &str, route: ResolvedPort, sid: String) {
        if self.can_cache(udid, route) {
            self.sessions.insert((udid.to_string(), route.port), sid);
        }
    }

    fn record_metric(&mut self, udid: &str, route: ResolvedPort, metric: (f64, f64, f64)) {
        if self.can_cache(udid, route) {
            self.metrics.insert((udid.to_string(), route.port), metric);
        }
    }

    fn record_probe(&mut self, udid: &str, epoch: u64, answer: Option<(u32, u32)>) {
        if self.topology_epoch == epoch && self.connected_udids.contains(udid) {
            self.probes
                .insert(udid.to_string(), (Instant::now(), answer));
        }
    }

    fn live_tunnel_port(&mut self, udid: &str, is_mjpeg: bool) -> Option<u16> {
        let map = if is_mjpeg {
            &mut self.mjpeg_tunnels
        } else {
            &mut self.tunnels
        };
        if let Some(tunnel) = map.get_mut(udid) {
            if tunnel.child.try_wait().ok().flatten().is_none() {
                return Some(tunnel.port);
            }
            map.remove(udid);
        }
        None
    }

    fn mjpeg_port_is_valid(&self, udid: &str, port: u16) -> bool {
        if self.mjpeg_tunnels.get(udid).is_some_and(|t| t.port == port) {
            return true;
        }
        self.allows_shared_port_for(udid)
    }

    fn port_in_use_by_state(&self, port: u16) -> bool {
        self.pending_ports.contains(&port)
            || self.tunnels.values().any(|t| t.port == port)
            || self.mjpeg_tunnels.values().any(|t| t.port == port)
    }

    /// Pick and reserve a localhost port in the tunnel range that is neither
    /// tracked by another tunnel/override nor currently bound by another
    /// process.
    fn reserve_free_port(&mut self, is_mjpeg: bool, env_ports: &[u16]) -> Option<u16> {
        let (min, max) = if is_mjpeg { (9101, 9199) } else { (8101, 8199) };
        let count = usize::from(max - min + 1);
        for _ in 0..count {
            let cursor = if is_mjpeg {
                &mut self.next_mjpeg_port
            } else {
                &mut self.next_port
            };
            if *cursor < min || *cursor > max {
                *cursor = min;
            }
            let port = *cursor;
            *cursor = if port >= max { min } else { port + 1 };
            if env_ports.contains(&port) || self.port_in_use_by_state(port) {
                continue;
            }
            // Skip ports occupied by any other local process.
            if port_is_free(port) {
                self.pending_ports.insert(port);
                return Some(port);
            }
        }
        None
    }
}

/// Whether no process listens on TCP `port`, at 127.0.0.1 or at the IPv6
/// wildcard address. `iproxy` listens on the wildcard, which takes IPv4
/// connections too, and macOS lets a bind to 127.0.0.1 succeed beside it:
/// with that bind alone, a port another `iproxy` holds looked free, and the
/// tunnel started on it exited with "Address already in use".
fn port_is_free(port: u16) -> bool {
    if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err() {
        return false;
    }
    // Only a taken address counts: a Mac without IPv6 fails this bind for
    // every port.
    !matches!(
        TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse
    )
}

/// Whether `port` is still a valid MJPEG endpoint for `udid`. Dedicated
/// per-UDID tunnels stay valid; shared ports (9100 / env override) become
/// invalid as soon as USB topology changes away from `udid` as the sole device.
pub fn mjpeg_port_is_valid(udid: &str, port: u16) -> bool {
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .mjpeg_port_is_valid(udid, port)
}

fn env_override_ports() -> Vec<u16> {
    ["AGENTSCREEN_WDA_URL", "AGENTSCREEN_WDA_MJPEG_URL"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .filter_map(|url| parse_local_port(&url))
        .collect()
}

fn state() -> &'static Mutex<WdaState> {
    static STATE: OnceLock<Mutex<WdaState>> = OnceLock::new();
    STATE.get_or_init(|| {
        // Every tunnel starts under this lock, so the earlier run's ledger
        // is read here, before the first save can overwrite it.
        let leftovers = ledger_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|text| parse_tunnel_ledger(&text))
            .unwrap_or_default();
        Mutex::new(WdaState::new_with_leftovers(leftovers))
    })
}

fn iproxy_path() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join("iproxy");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    ["/opt/homebrew/bin/iproxy", "/usr/local/bin/iproxy"]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

fn idevice_id_path() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join("idevice_id");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    ["/opt/homebrew/bin/idevice_id", "/usr/local/bin/idevice_id"]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

/// Discover physical iPhones/iPads connected over USB and check WDA reachability.
pub fn discover() -> Vec<PhoneInfo> {
    static DISCOVER_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = DISCOVER_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let mut raw_devices = discover_via_devicectl();
    if raw_devices.is_empty() {
        raw_devices = discover_via_idevice();
    }
    let udids: BTreeSet<String> = raw_devices.iter().map(|(u, _, _)| u.clone()).collect();
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .publish_connected_udids(seq, udids);
    let mut out = Vec::new();
    let has_iproxy = iproxy_path().is_some();
    for (udid, name, os_version) in raw_devices {
        let (available, status_note, screen_size) = match probe_for_discovery(&udid) {
            Some(size) => (true, None, size),
            None => (
                false,
                Some(if has_iproxy {
                    "Connected, but WebDriverAgent isn't answering. Run WebDriverAgentRunner on the iPhone from Xcode (port 8100, or set AGENTSCREEN_WDA_URL), or open iPhone Mirroring on this Mac."
                } else {
                    "Connected, but iproxy isn't installed, so WebDriverAgent can't be reached. Install it (brew install libimobiledevice) and run WebDriverAgentRunner on the iPhone from Xcode, or open iPhone Mirroring on this Mac."
                }
                .to_string()),
                (1179, 2556),
            ),
        };
        out.push(PhoneInfo {
            id: ios_usb_id(&udid),
            platform: PhonePlatform::IosUsb,
            name,
            serial: udid,
            os_version,
            screen_size,
            available,
            status_note,
            is_physical: true,
        });
    }
    out
}

fn discover_via_devicectl() -> Vec<(String, String, Option<String>)> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    // Discoveries can overlap (Peek's refresh and use_display), so each
    // writes its own file.
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!(
        "agent-screen-devicectl-{}-{seq}.json",
        std::process::id()
    ));
    let args = [
        OsString::from("devicectl"),
        OsString::from("list"),
        OsString::from("devices"),
        OsString::from("--json-output"),
        tmp.as_os_str().to_os_string(),
    ];
    let out = super::run_cmd_with_timeout(Path::new("/usr/bin/xcrun"), &args, DEVICECTL_TIMEOUT);
    let data = std::fs::read_to_string(&tmp).ok();
    let _ = std::fs::remove_file(&tmp);
    if !out.is_ok_and(|o| o.status.success()) {
        return Vec::new();
    }
    let Some(data) = data else {
        return Vec::new();
    };
    let Ok(json) = serde_json::from_str::<Value>(&data) else {
        return Vec::new();
    };
    let Some(devices) = json.pointer("/result/devices").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for dev in devices {
        let transport = dev
            .pointer("/connectionProperties/transportType")
            .and_then(Value::as_str)
            .unwrap_or("");
        let pairing = dev
            .pointer("/connectionProperties/pairingState")
            .and_then(Value::as_str)
            .unwrap_or("");
        let tunnel_state = dev
            .pointer("/connectionProperties/tunnelState")
            .and_then(Value::as_str)
            .unwrap_or("");
        // Only include actively connected/wired iOS devices (not offline paired history).
        let connected = transport == "wired"
            || tunnel_state == "connected"
            || (pairing == "paired"
                && transport == "localNetwork"
                && tunnel_state != "unavailable");
        if !connected {
            continue;
        }
        let platform = dev
            .pointer("/hardwareProperties/platform")
            .and_then(Value::as_str)
            .unwrap_or("");
        let device_type = dev
            .pointer("/hardwareProperties/deviceType")
            .and_then(Value::as_str)
            .unwrap_or("");
        if platform != "iOS" || !matches!(device_type, "iPhone" | "iPad") {
            continue;
        }
        let Some(udid) = dev
            .pointer("/hardwareProperties/udid")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let name = dev
            .pointer("/deviceProperties/name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(device_type)
            .to_string();
        // iPadOS for an iPad: iPhone Mirroring never shows one
        // (`phone::mirrored_usb`).
        let os = if device_type == "iPad" {
            "iPadOS"
        } else {
            "iOS"
        };
        // An iPad stays marked iPadOS even without a version number.
        let os_version = match dev
            .pointer("/deviceProperties/osVersionNumber")
            .and_then(Value::as_str)
        {
            Some(v) => Some(format!("{os} {v}")),
            None => (device_type == "iPad").then(|| os.to_string()),
        };
        result.push((udid.to_string(), name, os_version));
    }
    result
}

fn discover_via_idevice() -> Vec<(String, String, Option<String>)> {
    let Some(bin) = idevice_id_path() else {
        return Vec::new();
    };
    let Ok(out) = super::run_cmd_with_timeout(&bin, &["-l"], IDEVICE_TIMEOUT) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut devices = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let udid = line.trim();
        if udid.is_empty() {
            continue;
        }
        let name = query_idevice_key(udid, "DeviceName")
            .unwrap_or_else(|| format!("iPhone ({})", udid.chars().take(8).collect::<String>()));
        // DeviceClass tells an iPad apart: iPhone Mirroring never shows one.
        let os = match query_idevice_key(udid, "DeviceClass").as_deref() {
            Some("iPad") => "iPadOS",
            _ => "iOS",
        };
        let os_version = match query_idevice_key(udid, "ProductVersion") {
            Some(v) => Some(format!("{os} {v}")),
            None => (os == "iPadOS").then(|| os.to_string()),
        };
        devices.push((udid.to_string(), name, os_version));
    }
    devices
}

fn query_idevice_key(udid: &str, key: &str) -> Option<String> {
    let bin = PathBuf::from("/opt/homebrew/bin/ideviceinfo");
    let exe = if bin.is_file() {
        bin
    } else {
        PathBuf::from("ideviceinfo")
    };
    let out =
        super::run_cmd_with_timeout(&exe, &["-u", udid, "-k", key], Duration::from_secs(2)).ok()?;
    if !out.status.success() {
        return None;
    }
    let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!val.is_empty()).then_some(val)
}

/// A port that reaches WDA for `udid` without starting a new tunnel: prefers a
/// live dedicated per-UDID tunnel, and only falls back to `AGENTSCREEN_WDA_URL`
/// or default 8100 when `udid` is the sole connected USB device (verified both
/// before and after probing).
fn existing_wda_port(udid: &str) -> Option<ResolvedPort> {
    let env_port = std::env::var("AGENTSCREEN_WDA_URL")
        .ok()
        .and_then(|url| parse_local_port(&url));
    resolve_existing_port(state(), udid, false, env_port, |route| {
        wda_get_for(udid, route, "/status", PROBE_TIMEOUT).is_ok()
    })
}

fn resolve_existing_port(
    state_mutex: &Mutex<WdaState>,
    udid: &str,
    is_mjpeg: bool,
    env_port: Option<u16>,
    probe_default: impl FnOnce(ResolvedPort) -> bool,
) -> Option<ResolvedPort> {
    let (allow_shared, epoch) = {
        let mut st = state_mutex.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(port) = st.live_tunnel_port(udid, is_mjpeg) {
            return Some(ResolvedPort {
                port,
                epoch: st.topology_epoch,
                shared: false,
            });
        }
        (st.allows_shared_port_for(udid), st.topology_epoch)
    };
    if !allow_shared {
        return None;
    }
    let default_port = if is_mjpeg {
        DEFAULT_MJPEG_PORT
    } else {
        DEFAULT_WDA_PORT
    };
    let tentative = ResolvedPort {
        port: default_port,
        epoch,
        shared: true,
    };
    let candidate = env_port.or_else(|| probe_default(tentative).then_some(default_port))?;
    let mut st = state_mutex.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(port) = st.live_tunnel_port(udid, is_mjpeg) {
        return Some(ResolvedPort {
            port,
            epoch: st.topology_epoch,
            shared: false,
        });
    }
    (st.topology_epoch == epoch && st.allows_shared_port_for(udid)).then_some(ResolvedPort {
        port: candidate,
        epoch,
        shared: true,
    })
}

fn pid_listens_on_port(pid: u32, port: u16) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: `SSPidListensOnTcpPort` queries macOS libproc for `pid`'s open
    // socket descriptors using bounded buffers and takes no caller pointers.
    unsafe { SSPidListensOnTcpPort(pid, port) }
}

fn wait_for_tunnel_bind(child: &mut Child, port: u16, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let pid = child.id();
    loop {
        if child.try_wait().ok().flatten().is_some() {
            return false;
        }
        if pid_listens_on_port(pid, port) {
            return child.try_wait().ok().flatten().is_none();
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn spawn_verified_tunnel(
    state_mutex: &Mutex<WdaState>,
    udid: &str,
    is_mjpeg: bool,
) -> Option<Tunnel> {
    let iproxy = iproxy_path()?;
    let device_port = if is_mjpeg {
        DEFAULT_MJPEG_PORT
    } else {
        DEFAULT_WDA_PORT
    };
    let env_ports = env_override_ports();
    spawn_verified_tunnel_with(
        state_mutex,
        is_mjpeg,
        &env_ports,
        TUNNEL_BIND_TIMEOUT,
        |port| {
            Command::new(&iproxy)
                .args([&format!("{port}:{device_port}"), "-u", udid])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()
        },
    )
}

fn spawn_verified_tunnel_with(
    state_mutex: &Mutex<WdaState>,
    is_mjpeg: bool,
    env_ports: &[u16],
    bind_timeout: Duration,
    mut spawn_child: impl FnMut(u16) -> Option<Child>,
) -> Option<Tunnel> {
    for _ in 0..TUNNEL_BIND_ATTEMPTS {
        let port = state_mutex
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reserve_free_port(is_mjpeg, env_ports)?;
        let Some(mut child) = spawn_child(port) else {
            state_mutex
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pending_ports
                .remove(&port);
            return None;
        };
        if wait_for_tunnel_bind(&mut child, port, bind_timeout) {
            return Some(Tunnel { port, child });
        }
        let _ = child.kill();
        let _ = child.wait();
        state_mutex
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending_ports
            .remove(&port);
    }
    None
}

/// Install a verified tunnel unless `stop_tunnels`/`shutdown_tunnels` ran while
/// spawning or another thread already installed a live tunnel for `udid`.
fn install_tunnel(
    state_mutex: &Mutex<WdaState>,
    udid: &str,
    is_mjpeg: bool,
    spawn_token: (u64, u64),
    mut tunnel: Tunnel,
    persist_ledger: bool,
) -> Option<(u16, u64)> {
    let port = tunnel.port;
    let mut st = state_mutex.lock().unwrap_or_else(|e| e.into_inner());
    st.pending_ports.remove(&port);
    if st.stop_token(udid) != spawn_token {
        drop(st);
        let _ = tunnel.child.kill();
        let _ = tunnel.child.wait();
        return None;
    }
    if let Some(existing_port) = st.live_tunnel_port(udid, is_mjpeg) {
        let epoch = st.topology_epoch;
        drop(st);
        let _ = tunnel.child.kill();
        let _ = tunnel.child.wait();
        return Some((existing_port, epoch));
    }
    if is_mjpeg {
        st.mjpeg_tunnels.insert(udid.to_string(), tunnel);
    } else {
        st.tunnels.insert(udid.to_string(), tunnel);
    }
    if persist_ledger {
        save_ledger(&st);
    }
    Some((port, st.topology_epoch))
}

/// Resolve an existing route or spawn and install a verified per-UDID tunnel.
/// Captures `stop_token` BEFORE the shared-port probe so a `stop_tunnels` or
/// `shutdown_tunnels` call during a failed probe prevents spawning or installing
/// a new tunnel for a released phone.
fn resolve_or_spawn_tunnel(
    state_mutex: &Mutex<WdaState>,
    udid: &str,
    is_mjpeg: bool,
    env_port: Option<u16>,
    persist_ledger: bool,
    probe_default: impl FnOnce(ResolvedPort) -> bool,
    spawn_tunnel: impl FnOnce() -> Option<Tunnel>,
) -> Option<ResolvedPort> {
    let spawn_token = state_mutex
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .stop_token(udid);
    if let Some(route) = resolve_existing_port(state_mutex, udid, is_mjpeg, env_port, probe_default)
    {
        return Some(route);
    }
    if state_mutex
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .stop_token(udid)
        != spawn_token
    {
        return None;
    }
    let tunnel = spawn_tunnel()?;
    let (port, epoch) = install_tunnel(
        state_mutex,
        udid,
        is_mjpeg,
        spawn_token,
        tunnel,
        persist_ledger,
    )?;
    Some(ResolvedPort {
        port,
        epoch,
        shared: false,
    })
}

/// Resolve a localhost port reaching WDA for `udid` while a session uses the
/// phone, starting a verified per-UDID `iproxy` tunnel that lasts until
/// [`stop_tunnels`].
fn resolve_wda_port(udid: &str) -> Option<ResolvedPort> {
    let env_port = std::env::var("AGENTSCREEN_WDA_URL")
        .ok()
        .and_then(|url| parse_local_port(&url));
    resolve_or_spawn_tunnel(
        state(),
        udid,
        false,
        env_port,
        true,
        |route| wda_get_for(udid, route, "/status", PROBE_TIMEOUT).is_ok(),
        || spawn_verified_tunnel(state(), udid, false),
    )
}

/// How long discovery trusts a probe made through a tunnel of its own.
const PROBE_TTL: Duration = Duration::from_secs(30);

/// Whether WDA answers for `udid`, and the screen's size, for discovery.
/// Discovery never leaves a tunnel running: without one already up, it
/// starts a verified tunnel for the probe, stops it after, and reuses the
/// answer for [`PROBE_TTL`].
fn probe_for_discovery(udid: &str) -> Option<(u32, u32)> {
    if let Some(route) = existing_wda_port(udid) {
        return probe_wda(route, udid);
    }
    let epoch = {
        let st = state().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, answer)) = st.probes.get(udid)
            && at.elapsed() < PROBE_TTL
        {
            return *answer;
        }
        st.topology_epoch
    };
    let tunnel = spawn_verified_tunnel(state(), udid, false);
    let answer = tunnel.and_then(|mut tunnel| {
        let port = tunnel.port;
        let route = ResolvedPort {
            port,
            epoch,
            shared: false,
        };
        let answer = probe_wda(route, udid);
        let _ = tunnel.child.kill();
        let _ = tunnel.child.wait();
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        st.pending_ports.remove(&port);
        st.sessions.remove(&(udid.to_string(), port));
        st.metrics.remove(&(udid.to_string(), port));
        answer
    });
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_probe(udid, epoch, answer);
    answer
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

fn ensure_route_valid_in(
    state_mutex: &Mutex<WdaState>,
    udid: &str,
    route: ResolvedPort,
) -> Result<(), String> {
    if !route.shared {
        return Ok(());
    }
    let st = state_mutex.lock().unwrap_or_else(|e| e.into_inner());
    if st.route_is_valid(udid, route) {
        Ok(())
    } else {
        Err(
            "USB iPhone topology changed while routing WebDriverAgent; retry on dedicated tunnel"
                .to_string(),
        )
    }
}

fn wda_get_for(
    udid: &str,
    route: ResolvedPort,
    path: &str,
    timeout: Duration,
) -> Result<Value, String> {
    http_request_for(state(), udid, route, "GET", path, None, timeout)
}

fn wda_post_for(
    udid: &str,
    route: ResolvedPort,
    path: &str,
    body: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    let payload = serde_json::to_string(body).map_err(|e| e.to_string())?;
    http_request_for(
        state(),
        udid,
        route,
        "POST",
        path,
        Some(payload.as_bytes()),
        timeout,
    )
}

fn probe_wda(route: ResolvedPort, udid: &str) -> Option<(u32, u32)> {
    let status = wda_get_for(udid, route, "/status", PROBE_TIMEOUT).ok()?;
    if let Some(sid) = status.get("sessionId").and_then(Value::as_str)
        && !sid.is_empty()
    {
        state()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_session(udid, route, sid.to_string());
    }
    let cached = state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .metrics
        .get(&(udid.to_string(), route.port))
        .copied();
    if let Some((pw, ph, scale)) = cached {
        return Some(((pw * scale).round() as u32, (ph * scale).round() as u32));
    }
    // Lightweight screen/window size check.
    let (reported_scale, screen_pt) = query_wda_screen(route, udid, PROBE_TIMEOUT);
    let logical = screen_pt.or_else(|| query_wda_window_size(route, udid, PROBE_TIMEOUT));
    if let Some((w, h)) = logical {
        let scale = wda_point_scale((0, 0), None, reported_scale);
        state()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_metric(udid, route, (w, h, scale));
        return Some(((w * scale).round() as u32, (h * scale).round() as u32));
    }
    Some((1179, 2556))
}

fn invalidate_session(udid: &str, port: u16) {
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .sessions
        .remove(&(udid.to_string(), port));
}

fn is_stale_session_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("invalid session id")
        || lower.contains("session does not exist")
        || lower.contains("nosuchsession")
        || lower.contains("wda http 404")
}

fn wda_session_get(
    route: ResolvedPort,
    udid: &str,
    suffix: &str,
    timeout: Duration,
) -> Result<Value, String> {
    let sid = ensure_session(route, udid)?;
    match wda_get_for(udid, route, &format!("/session/{sid}{suffix}"), timeout) {
        Ok(v) => Ok(v),
        Err(e) if is_stale_session_error(&e) => {
            invalidate_session(udid, route.port);
            let sid = ensure_session(route, udid)?;
            wda_get_for(udid, route, &format!("/session/{sid}{suffix}"), timeout)
        }
        Err(e) => Err(e),
    }
}

fn wda_session_post(
    route: ResolvedPort,
    udid: &str,
    suffix: &str,
    body: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    let sid = ensure_session(route, udid)?;
    match wda_post_for(
        udid,
        route,
        &format!("/session/{sid}{suffix}"),
        body,
        timeout,
    ) {
        Ok(v) => Ok(v),
        Err(e) if is_stale_session_error(&e) => {
            invalidate_session(udid, route.port);
            let sid = ensure_session(route, udid)?;
            wda_post_for(
                udid,
                route,
                &format!("/session/{sid}{suffix}"),
                body,
                timeout,
            )
        }
        Err(e) => Err(e),
    }
}

fn query_wda_screen(
    route: ResolvedPort,
    udid: &str,
    timeout: Duration,
) -> (Option<f64>, Option<(f64, f64)>) {
    let Ok(resp) = wda_session_get(route, udid, "/wda/screen", timeout) else {
        return (None, None);
    };
    let Some(val) = resp.get("value") else {
        return (None, None);
    };
    let scale = val.get("scale").and_then(Value::as_f64);
    let size = val.get("screenSize").and_then(|sz| {
        Some((
            sz.get("width").and_then(Value::as_f64)?,
            sz.get("height").and_then(Value::as_f64)?,
        ))
    });
    (scale, size)
}

fn query_wda_window_size(route: ResolvedPort, udid: &str, timeout: Duration) -> Option<(f64, f64)> {
    let resp = wda_session_get(route, udid, "/window/size", timeout).ok()?;
    let val = resp.get("value")?;
    let w = val.get("width").and_then(Value::as_f64)?;
    let h = val.get("height").and_then(Value::as_f64)?;
    (w > 0.0 && h > 0.0).then_some((w, h))
}

fn ensure_session(route: ResolvedPort, udid: &str) -> Result<String, String> {
    ensure_route_valid_in(state(), udid, route)?;
    if let Some(existing) = state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .sessions
        .get(&(udid.to_string(), route.port))
        .cloned()
    {
        return Ok(existing);
    }
    if let Ok(status) = wda_get_for(udid, route, "/status", HTTP_TIMEOUT)
        && let Some(sid) = status.get("sessionId").and_then(Value::as_str)
        && !sid.is_empty()
    {
        state()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_session(udid, route, sid.to_string());
        return Ok(sid.to_string());
    }
    let body = json!({ "capabilities": {} });
    let resp = wda_post_for(udid, route, "/session", &body, HTTP_TIMEOUT)?;
    let sid = resp
        .get("sessionId")
        .and_then(Value::as_str)
        .or_else(|| resp.pointer("/value/sessionId").and_then(Value::as_str))
        .ok_or_else(|| "WDA did not return a sessionId".to_string())?
        .to_string();
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_session(udid, route, sid.clone());
    Ok(sid)
}

fn require_wda_port(udid: &str) -> Result<ResolvedPort, String> {
    let route = resolve_wda_port(udid).ok_or_else(|| {
        "WebDriverAgent is not reachable; start WDA on port 8100 or install iproxy (libimobiledevice).".to_string()
    })?;
    wda_get_for(udid, route, "/status", Duration::from_secs(2)).map_err(|e| {
        format!(
            "WebDriverAgent not responding on 127.0.0.1:{} ({e}). Run WebDriverAgentRunner on the iPhone via Xcode or set AGENTSCREEN_WDA_URL.",
            route.port
        )
    })?;
    Ok(route)
}

fn scale_for(route: ResolvedPort, udid: &str, pixel_size: Option<(u32, u32)>) -> f64 {
    if let Some((pw, ph)) = pixel_size
        && pw > 0
        && ph > 0
    {
        let (reported_scale, screen_pt) = query_wda_screen(route, udid, HTTP_TIMEOUT);
        let logical = screen_pt.or_else(|| query_wda_window_size(route, udid, HTTP_TIMEOUT));
        if reported_scale.is_some() || logical.is_some() {
            let scale = wda_point_scale((pw, ph), logical, reported_scale);
            let (lw, lh) = logical.unwrap_or((pw as f64 / scale, ph as f64 / scale));
            state()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .record_metric(udid, route, (lw, lh, scale));
            return scale;
        }
    }
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .metrics
        .get(&(udid.to_string(), route.port))
        .map(|(_, _, s)| *s)
        .unwrap_or(3.0)
}

/// Capture a screenshot PNG via WDA `GET /screenshot`.
pub fn capture(udid: &str) -> Result<PhoneShot, String> {
    let route = require_wda_port(udid)?;
    let resp = wda_get_for(udid, route, "/screenshot", HTTP_TIMEOUT)?;
    let b64 = resp
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| "WDA /screenshot returned no image value".to_string())?;
    let png = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| format!("invalid WDA screenshot base64: {e}"))?;
    let (width, height) = frame::png_dimensions(&png)
        .ok_or_else(|| "WDA screenshot was not a valid PNG".to_string())?;
    let _ = scale_for(route, udid, Some((width, height)));
    Ok(PhoneShot { png, width, height })
}

/// Fetch and parse the live iOS XCUI accessibility hierarchy via WDA `/source`.
pub fn ui_tree(udid: &str) -> Result<PhoneTree, String> {
    let route = require_wda_port(udid)?;
    let scale = scale_for(route, udid, None);
    let resp = wda_get_for(udid, route, "/source", HTTP_TIMEOUT)?;
    let xml = resp
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| "WDA /source returned no XML hierarchy".to_string())?;
    parse_ios_xml(xml, scale)
}

/// Execute an action on a USB-connected iPhone through WebDriverAgent.
pub fn perform(info: &PhoneInfo, req: &ActionRequest) -> Result<ActionOutput, String> {
    let udid = &info.serial;
    let route = require_wda_port(udid)?;
    let scale = scale_for(route, udid, Some(info.screen_size));
    let to_pt = |(x, y): (f64, f64)| (x / scale, y / scale);
    let mut note = None;
    let mut apps = None;

    match req.kind {
        ActionKind::Tap => {
            let (x, y) = to_pt(req.coordinate.ok_or("coordinate is required for tap")?);
            wda_session_post(
                route,
                udid,
                "/wda/tap",
                &json!({ "x": x, "y": y }),
                HTTP_TIMEOUT,
            )?;
        }
        ActionKind::DoubleTap => {
            let (x, y) = to_pt(
                req.coordinate
                    .ok_or("coordinate is required for double_tap")?,
            );
            wda_session_post(
                route,
                udid,
                "/wda/doubleTap",
                &json!({ "x": x, "y": y }),
                HTTP_TIMEOUT,
            )?;
        }
        ActionKind::LongPress => {
            let (x, y) = to_pt(
                req.coordinate
                    .ok_or("coordinate is required for long_press")?,
            );
            let dur = req.duration_ms.unwrap_or(700).clamp(300, 5000) as f64 / 1000.0;
            wda_session_post(
                route,
                udid,
                "/wda/touchAndHold",
                &json!({ "x": x, "y": y, "duration": dur }),
                HTTP_TIMEOUT,
            )?;
        }
        ActionKind::Swipe => {
            let (x1, y1) = to_pt(
                req.start_coordinate
                    .ok_or("start_coordinate is required for swipe")?,
            );
            let (x2, y2) = to_pt(req.coordinate.ok_or("coordinate is required for swipe")?);
            let dur = req.duration_ms.unwrap_or(300).clamp(50, 5000) as f64 / 1000.0;
            wda_session_post(
                route,
                udid,
                "/wda/dragfromtoforduration",
                &json!({
                    "fromX": x1,
                    "fromY": y1,
                    "toX": x2,
                    "toY": y2,
                    "duration": dur
                }),
                HTTP_TIMEOUT,
            )?;
        }
        ActionKind::Scroll => {
            let dir = req
                .scroll_direction
                .ok_or("scroll_direction is required for scroll")?;
            let amount = req.scroll_amount.unwrap_or(5);
            let ((px1, py1), (px2, py2), dur_ms) =
                scroll_to_swipe(req.coordinate, dir, amount, info.screen_size);
            let (x1, y1) = to_pt((px1, py1));
            let (x2, y2) = to_pt((px2, py2));
            wda_session_post(
                route,
                udid,
                "/wda/dragfromtoforduration",
                &json!({
                    "fromX": x1,
                    "fromY": y1,
                    "toX": x2,
                    "toY": y2,
                    "duration": dur_ms as f64 / 1000.0
                }),
                HTTP_TIMEOUT,
            )?;
        }
        ActionKind::Type => {
            let text = req.text.as_deref().ok_or("text is required for type")?;
            let chars: Vec<String> = text.chars().map(|c| c.to_string()).collect();
            let timeout = wda_type_timeout(chars.len());
            wda_session_post(
                route,
                udid,
                "/wda/keys",
                &json!({ "value": chars }),
                timeout,
            )?;
        }
        ActionKind::Key => {
            let key_str = req.key.as_deref().ok_or("key is required for key")?;
            let key = PhoneKey::parse(key_str)
                .ok_or_else(|| format!("unsupported phone key: {key_str}"))?;
            match key {
                PhoneKey::Home => {
                    wda_post_for(udid, route, "/wda/homescreen", &json!({}), HTTP_TIMEOUT)?;
                }
                PhoneKey::Lock | PhoneKey::Power | PhoneKey::Sleep => {
                    wda_session_post(route, udid, "/wda/lock", &json!({}), HTTP_TIMEOUT)?;
                }
                PhoneKey::Unlock | PhoneKey::Wake => {
                    wda_session_post(route, udid, "/wda/unlock", &json!({}), HTTP_TIMEOUT)?;
                }
                PhoneKey::VolumeUp | PhoneKey::VolumeDown => {
                    let name = key.wda_button().ok_or("no WDA button for this key")?;
                    wda_session_post(
                        route,
                        udid,
                        "/wda/pressButton",
                        &json!({ "name": name }),
                        HTTP_TIMEOUT,
                    )?;
                }
                PhoneKey::Enter => {
                    wda_session_post(
                        route,
                        udid,
                        "/wda/keys",
                        &json!({ "value": ["\n"] }),
                        HTTP_TIMEOUT,
                    )?;
                }
                PhoneKey::Backspace => {
                    wda_session_post(
                        route,
                        udid,
                        "/wda/keys",
                        &json!({ "value": ["\u{0008}"] }),
                        HTTP_TIMEOUT,
                    )?;
                }
                PhoneKey::Back => {
                    // iOS has no hardware Back button; perform a standard left-edge back swipe.
                    let (w, h) = (
                        info.screen_size.0 as f64 / scale,
                        info.screen_size.1 as f64 / scale,
                    );
                    wda_session_post(
                        route,
                        udid,
                        "/wda/dragfromtoforduration",
                        &json!({
                            "fromX": 6.0,
                            "fromY": h * 0.5,
                            "toX": w * 0.72,
                            "toY": h * 0.5,
                            "duration": 0.25
                        }),
                        HTTP_TIMEOUT,
                    )?;
                    note = Some("Performed iOS edge-back swipe.".into());
                }
                other => {
                    return Err(format!(
                        "key {} is not supported by iOS WebDriverAgent",
                        other.as_str()
                    ));
                }
            }
        }
        ActionKind::LaunchApp => {
            let app = req.app.as_deref().ok_or("app bundle ID is required")?;
            wda_session_post(
                route,
                udid,
                "/wda/apps/launch",
                &json!({ "bundleId": app }),
                HTTP_TIMEOUT,
            )?;
        }
        ActionKind::OpenUrl => {
            let url = req.url.as_deref().ok_or("url is required")?;
            wda_session_post(route, udid, "/url", &json!({ "url": url }), HTTP_TIMEOUT)?;
        }
        ActionKind::ListApps => {
            if let Ok(resp) = wda_get_for(udid, route, "/wda/activeAppInfo", HTTP_TIMEOUT)
                && let Some(bundle) = resp.pointer("/value/bundleId").and_then(Value::as_str)
            {
                apps = Some(vec![bundle.to_string()]);
                note = Some("WebDriverAgent reports the currently active app bundle ID.".into());
            } else {
                apps = Some(Vec::new());
            }
        }
    }

    let shot = if req.screenshot {
        if !matches!(req.kind, ActionKind::ListApps) {
            std::thread::sleep(Duration::from_millis(120));
        }
        Some(capture(udid)?)
    } else {
        None
    };
    Ok(ActionOutput { note, apps, shot })
}

/// Stop the `iproxy` tunnels started for `udid`: nothing uses or shows
/// the phone any more, or it went away. Called on the main thread: does
/// nothing when no tunnel is up, and waits for the exits on a thread.
pub fn stop_tunnels(udid: &str) {
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    // Always bump `stop_gen` even if no tunnel is installed yet so an off-lock
    // spawn in flight for `udid` is discarded rather than installed after release.
    st.bump_stop_gen(udid);
    if !st.tunnels.contains_key(udid) && !st.mjpeg_tunnels.contains_key(udid) {
        return;
    }
    let wda_tunnel = st.tunnels.remove(udid);
    if let Some(t) = &wda_tunnel {
        st.sessions.remove(&(udid.to_string(), t.port));
        st.metrics.remove(&(udid.to_string(), t.port));
    }
    let tunnels = [wda_tunnel, st.mjpeg_tunnels.remove(udid)];
    st.probes.remove(udid);
    save_ledger(&st);
    drop(st);
    let udid = udid.to_string();
    std::thread::spawn(move || {
        for mut tunnel in tunnels.into_iter().flatten() {
            let _ = tunnel.child.kill();
            let _ = tunnel.child.wait();
            log::debug!(
                "phone ios-usb:{udid}: stopped the iproxy tunnel on port {}",
                tunnel.port
            );
        }
    });
}

/// Tear down any spawned `iproxy` tunnels when Agent Screen quits.
pub fn shutdown_tunnels() {
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    st.shutdown_gen = st.shutdown_gen.wrapping_add(1);
    for (_, mut tunnel) in st.tunnels.drain() {
        let _ = tunnel.child.kill();
        let _ = tunnel.child.wait();
    }
    for (_, mut tunnel) in st.mjpeg_tunnels.drain() {
        let _ = tunnel.child.kill();
        let _ = tunnel.child.wait();
    }
    save_ledger(&st);
}

/// Where this instance lists the `iproxy` tunnels it started, so the next
/// launch can stop the ones a run left behind when it ended without its
/// quit path (killed, crashed or replaced by an install).
fn ledger_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let name = match agent_screen_mcp::endpoint::instance() {
        Some(instance) => format!("iproxy-{instance}.pids"),
        None => "iproxy.pids".to_string(),
    };
    Some(
        PathBuf::from(home)
            .join("Library/Application Support/Agent Screen")
            .join(name),
    )
}

fn save_ledger(st: &WdaState) {
    let Some(path) = ledger_path() else {
        return;
    };
    let record = |device_port: u16, (udid, t): (&String, &Tunnel)| TunnelRecord {
        pid: t.child.id() as i32,
        port: t.port,
        device_port,
        udid: udid.clone(),
    };
    // Leftovers not checked yet stay listed, should this run end first.
    let lines: Vec<String> = st
        .tunnels
        .iter()
        .map(|e| record(DEFAULT_WDA_PORT, e))
        .chain(
            st.mjpeg_tunnels
                .iter()
                .map(|e| record(DEFAULT_MJPEG_PORT, e)),
        )
        .chain(st.leftovers.iter().cloned())
        .map(|r| r.line())
        .collect();
    let _ = if lines.is_empty() {
        std::fs::remove_file(&path)
    } else {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(&path, lines.join("\n") + "\n")
    };
}

/// Stop the `iproxy` tunnels an earlier run of this instance left behind:
/// each ledger record whose pid is still an orphaned `iproxy` with the
/// record's port and phone ([`is_leftover_tunnel`]). Any other process on
/// that pid stays, and so does an `iproxy` this instance never listed.
/// Blocking: call off the main thread.
pub fn reap_leftover_tunnels() {
    let leftovers = {
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut st.leftovers)
    };
    for record in &leftovers {
        let Ok(out) = Command::new("/bin/ps")
            .args(["-o", "ppid=,args=", "-p", &record.pid.to_string()])
            .stderr(Stdio::null())
            .output()
        else {
            continue;
        };
        if !out.status.success()
            || !is_leftover_tunnel(record, &String::from_utf8_lossy(&out.stdout))
        {
            continue;
        }
        // SIGKILL, as `Child::kill` sends: an orphaned iproxy left
        // SIGTERM unanswered here (10 of them on 2026-12-04).
        // SAFETY: plain kill(2) on a pid > 1 just checked to be the
        // orphaned iproxy this instance recorded.
        unsafe { libc::kill(record.pid, libc::SIGKILL) };
        log::info!(
            "phone: stopped iproxy {} on port {}, left by an earlier run",
            record.pid,
            record.port
        );
    }
    let st = state().lock().unwrap_or_else(|e| e.into_inner());
    save_ledger(&st);
}

/// Resolve a localhost port reaching WDA's built-in MJPEG server (device port
/// 9100), preferring a live dedicated per-UDID tunnel and spawning a verified
/// `iproxy` tunnel if needed.
///
/// Mirrors Appium / go-ios / Sonic live-preview architecture: streaming
/// continuous JPEG frames over `multipart/x-mixed-replace` achieves 15–30 FPS
/// instead of HTTP `/screenshot` PNG polling.
pub fn resolve_mjpeg_port(udid: &str) -> Option<u16> {
    let env_port = std::env::var("AGENTSCREEN_WDA_MJPEG_URL")
        .ok()
        .and_then(|url| parse_local_port(&url));
    resolve_or_spawn_tunnel(
        state(),
        udid,
        true,
        env_port,
        true,
        |route| {
            if ensure_route_valid_in(state(), udid, route).is_err() {
                return false;
            }
            let addr = SocketAddr::from(([127, 0, 0, 1], route.port));
            TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
                && ensure_route_valid_in(state(), udid, route).is_ok()
        },
        || spawn_verified_tunnel(state(), udid, true),
    )
    .map(|r| r.port)
}

/// Extract the next complete JPEG frame (`0xFF 0xD8` .. `0xFF 0xD9`) from an
/// MJPEG `multipart/x-mixed-replace` byte buffer, draining consumed bytes.
pub fn extract_mjpeg_frame(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    let soi = buf.windows(2).position(|w| w == [0xFF, 0xD8])?;
    if soi > 0 {
        buf.drain(..soi);
    }
    let eoi_rel = buf[2..].windows(2).position(|w| w == [0xFF, 0xD9])?;
    let end = 2 + eoi_rel + 2;
    let frame = buf[..end].to_vec();
    buf.drain(..end);
    Some(frame)
}

// MARK: Minimal local HTTP/1.1 client for WebDriverAgent (loopback only)

fn http_request_for(
    state_mutex: &Mutex<WdaState>,
    udid: &str,
    route: ResolvedPort,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<Value, String> {
    ensure_route_valid_in(state_mutex, udid, route)?;
    let port = route.port;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("connect 127.0.0.1:{port}: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let body_bytes = body.unwrap_or(&[]);
    let header = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body_bytes.len()
    );
    let mut wire = Vec::with_capacity(header.len() + body_bytes.len());
    wire.extend_from_slice(header.as_bytes());
    wire.extend_from_slice(body_bytes);
    // Re-check right before writing any request bytes so a shared route that
    // expired during TCP connect never sends an action to another phone.
    ensure_route_valid_in(state_mutex, udid, route)?;
    stream
        .write_all(&wire)
        .map_err(|e| format!("WDA write error: {e}"))?;
    let _ = stream.flush();

    let mut raw = Vec::new();
    let start = Instant::now();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                // WebDriverAgent 16 keeps the connection open after its
                // response, whatever `Connection: close` asked for: the
                // response ends at its declared length, not at the close.
                if let Some(len) = http_response_len(&raw) {
                    raw.truncate(len);
                    break;
                }
                if start.elapsed() > timeout {
                    return Err("WDA response read timed out".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("WDA read error: {e}")),
        }
    }
    ensure_route_valid_in(state_mutex, udid, route)?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "invalid HTTP response from WDA".to_string())?;
    let header_str = String::from_utf8_lossy(&raw[..split]);
    let status_code = header_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    let body_raw = &raw[split + 4..];
    let decoded_body = if header_str
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        decode_chunked(body_raw)
    } else {
        body_raw.to_vec()
    };
    let json: Value = serde_json::from_slice(&decoded_body)
        .map_err(|e| format!("WDA HTTP {status_code} non-JSON response: {e}"))?;
    if status_code >= 400 {
        let msg = json
            .pointer("/value/message")
            .and_then(Value::as_str)
            .unwrap_or("WDA error");
        return Err(format!("WDA HTTP {status_code}: {msg}"));
    }
    Ok(json)
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&data[..pos]).unwrap_or("").trim();
        let size_hex = size_str.split(';').next().unwrap_or("");
        let Ok(size) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        data = &data[pos + 2..];
        if size == 0 || data.len() < size {
            break;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_tunnel(port: u16) -> Tunnel {
        let child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Tunnel { port, child }
    }

    fn udids(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    fn kill_tunnels(st: &mut WdaState) {
        for t in st.tunnels.values_mut().chain(st.mjpeg_tunnels.values_mut()) {
            let _ = t.child.kill();
            let _ = t.child.wait();
        }
    }

    #[test]
    fn second_usb_device_clears_shared_caches_keeps_dedicated_and_blocks_inflight_writes() {
        let mut st = WdaState::new_with_leftovers(Vec::new());
        st.publish_connected_udids(1, udids(&["A"]));
        let shared_route = ResolvedPort {
            port: DEFAULT_WDA_PORT,
            epoch: st.topology_epoch,
            shared: true,
        };
        st.record_session("A", shared_route, "shared-sid".into());
        st.record_metric("A", shared_route, (390.0, 844.0, 3.0));
        st.record_probe("A", shared_route.epoch, Some((1, 2)));
        st.tunnels.insert("A".into(), dummy_tunnel(8101));
        st.mjpeg_tunnels.insert("A".into(), dummy_tunnel(9101));
        let dedicated_route = ResolvedPort {
            port: 8101,
            epoch: st.topology_epoch,
            shared: false,
        };
        st.record_session("A", dedicated_route, "ded-sid".into());
        assert!(st.mjpeg_port_is_valid("A", DEFAULT_MJPEG_PORT));
        assert!(st.mjpeg_port_is_valid("A", 9101));

        // 1 -> 2: clears shared caches & probes, keeps dedicated tunnel cache,
        // and invalidates shared MJPEG route while keeping dedicated MJPEG.
        assert!(st.publish_connected_udids(2, udids(&["A", "B"])));
        assert!(!st.allows_shared_port_for("A"));
        assert!(!st.allows_shared_port_for("B"));
        assert!(!st.sessions.contains_key(&("A".into(), DEFAULT_WDA_PORT)));
        assert_eq!(
            st.sessions.get(&("A".into(), 8101)).map(String::as_str),
            Some("ded-sid")
        );
        assert!(st.metrics.is_empty());
        assert!(st.probes.is_empty());
        assert!(!st.mjpeg_port_is_valid("A", DEFAULT_MJPEG_PORT));
        assert!(st.mjpeg_port_is_valid("A", 9101));

        // An in-flight shared request from the old epoch cannot repopulate caches.
        st.record_session("A", shared_route, "stale-sid".into());
        st.record_metric("A", shared_route, (100.0, 200.0, 2.0));
        st.record_probe("A", shared_route.epoch, Some((9, 9)));
        assert!(!st.sessions.contains_key(&("A".into(), DEFAULT_WDA_PORT)));
        assert!(st.metrics.is_empty());
        assert!(st.probes.is_empty());

        // Stale overlapping discovery (seq 1 < 2) cannot overwrite [A, B] back to [A].
        assert!(!st.publish_connected_udids(1, udids(&["A"])));
        assert!(!st.allows_shared_port_for("A"));

        // Repeated 2 -> 2 tick keeps caches warm.
        let epoch_before = st.topology_epoch;
        let b_route = ResolvedPort {
            port: 8102,
            epoch: epoch_before,
            shared: false,
        };
        st.record_session("B", b_route, "b-sid".into());
        assert!(!st.publish_connected_udids(3, udids(&["A", "B"])));
        assert_eq!(st.topology_epoch, epoch_before);
        assert_eq!(
            st.sessions.get(&("B".into(), 8102)).map(String::as_str),
            Some("b-sid")
        );
        kill_tunnels(&mut st);
    }

    #[test]
    fn resolver_blocks_departing_phone_keeps_survivor_tunnel_and_rejects_mid_probe_topology_change()
    {
        let st_mutex = Mutex::new(WdaState::new_with_leftovers(Vec::new()));
        {
            let mut st = st_mutex.lock().unwrap();
            st.publish_connected_udids(1, udids(&["A", "B"]));
            st.tunnels.insert("A".into(), dummy_tunnel(8101));
            st.mjpeg_tunnels.insert("A".into(), dummy_tunnel(9101));
        }

        // 2 -> 1: B departs, A survives.
        {
            let mut st = st_mutex.lock().unwrap();
            st.publish_connected_udids(2, udids(&["A"]));
            // Departing B cannot use shared WDA or MJPEG ports even with overrides.
            assert!(!st.allows_shared_port_for("B"));
            assert!(!st.mjpeg_port_is_valid("B", DEFAULT_MJPEG_PORT));
        }
        assert_eq!(
            resolve_existing_port(&st_mutex, "B", false, Some(8100), |_| true),
            None
        );
        assert_eq!(
            resolve_existing_port(&st_mutex, "B", true, Some(9100), |_| true),
            None
        );

        // Surviving A keeps its dedicated tunnel (8101 / 9101) instead of
        // flipping back to shared 8100/9100 or env overrides.
        let a_wda = resolve_existing_port(&st_mutex, "A", false, Some(8888), |_| true).unwrap();
        assert_eq!(a_wda.port, 8101);
        assert!(!a_wda.shared);
        let a_mjpeg = resolve_existing_port(&st_mutex, "A", true, Some(9888), |_| true).unwrap();
        assert_eq!(a_mjpeg.port, 9101);
        assert!(!a_mjpeg.shared);

        // Clean up A's tunnels so A exercises shared-port resolution, then
        // simulate 1 -> 2 hot-plug DURING the default-port probe.
        {
            let mut st = st_mutex.lock().unwrap();
            kill_tunnels(&mut st);
            st.tunnels.clear();
            st.mjpeg_tunnels.clear();
        }
        let sole = resolve_existing_port(&st_mutex, "A", false, Some(8155), |_| false).unwrap();
        assert_eq!(sole.port, 8155);
        assert!(sole.shared);

        let mid_probe_changed = resolve_existing_port(&st_mutex, "A", false, None, |_| {
            st_mutex
                .lock()
                .unwrap()
                .publish_connected_udids(3, udids(&["A", "B"]));
            true
        });
        assert_eq!(
            mid_probe_changed, None,
            "shared port must be rejected when a second phone connects during probe"
        );

        // Expired shared route is rejected before any follow-up HTTP request
        // opens a connection to the loopback port.
        let dummy_server = TcpListener::bind(("127.0.0.1", 0)).expect("bind dummy");
        let dummy_port = dummy_server.local_addr().unwrap().port();
        dummy_server.set_nonblocking(true).unwrap();
        let expired_shared = ResolvedPort {
            port: dummy_port,
            epoch: sole.epoch,
            shared: true,
        };
        assert!(
            http_request_for(
                &st_mutex,
                "A",
                expired_shared,
                "POST",
                "/session/x/wda/tap",
                Some(b"{}"),
                Duration::from_secs(1),
            )
            .is_err()
        );
        assert!(
            dummy_server.accept().is_err(),
            "expired shared route must never open a TCP connection"
        );
        drop(dummy_server);

        // Release (`stop_tunnels`) during a failed shared-port probe must
        // prevent `resolve_or_spawn_tunnel` from spawning or installing a tunnel.
        {
            let mut st = st_mutex.lock().unwrap();
            st.publish_connected_udids(4, udids(&["A"]));
        }
        let mut spawned_after_release = false;
        let released_mid_probe = resolve_or_spawn_tunnel(
            &st_mutex,
            "A",
            false,
            None,
            false,
            |_tentative| {
                st_mutex.lock().unwrap().bump_stop_gen("A");
                false
            },
            || {
                spawned_after_release = true;
                Some(dummy_tunnel(8151))
            },
        );
        assert_eq!(released_mid_probe, None);
        assert!(
            !spawned_after_release,
            "release during shared-port probe must suppress tunnel spawn"
        );
        assert!(!st_mutex.lock().unwrap().tunnels.contains_key("A"));

        // 1 -> 0: verify genuine 1 -> 0 transition disables shared ports.
        {
            let mut st = st_mutex.lock().unwrap();
            assert!(st.allows_shared_port_for("A"));
            assert!(st.publish_connected_udids(5, udids(&[])));
            assert!(!st.allows_shared_port_for("A"));
            assert!(!st.mjpeg_port_is_valid("A", DEFAULT_MJPEG_PORT));
        }
        assert_eq!(
            resolve_existing_port(&st_mutex, "A", false, Some(8100), |_| true),
            None
        );
    }

    #[test]
    fn tunnel_allocator_skips_occupied_ports_verifies_pid_ownership_and_guards_release() {
        let st_mutex = Mutex::new(WdaState::new_with_leftovers(Vec::new()));
        // Hold 8101 externally to simulate another phone/override already using it.
        let occupied = TcpListener::bind(("127.0.0.1", 8101)).ok();
        let env_ports = vec![8102];
        let picked = st_mutex
            .lock()
            .unwrap()
            .reserve_free_port(false, &env_ports)
            .expect("free port");
        if occupied.is_some() {
            assert_ne!(picked, 8101, "must skip externally bound port");
        }
        assert_ne!(picked, 8102, "must skip env override port");
        assert!(st_mutex.lock().unwrap().pending_ports.contains(&picked));
        st_mutex.lock().unwrap().pending_ports.remove(&picked);

        // Ownership check: our own listener matches our PID, never another live child.
        let probe_listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral");
        let probe_port = probe_listener.local_addr().unwrap().port();
        assert!(pid_listens_on_port(std::process::id(), probe_port));
        let mut live_impostor = dummy_tunnel(probe_port);
        assert!(
            !wait_for_tunnel_bind(
                &mut live_impostor.child,
                probe_port,
                Duration::from_millis(60)
            ),
            "a live child that does not own the listener must be rejected"
        );
        let _ = live_impostor.child.kill();
        let _ = live_impostor.child.wait();
        drop(probe_listener);

        // Live-child bind race: another process binds the reserved port while
        // the child stays alive; verification must reject it and release pending_ports.
        let race_holders: Mutex<Vec<TcpListener>> = Mutex::new(Vec::new());
        let collided = spawn_verified_tunnel_with(
            &st_mutex,
            false,
            &env_ports,
            Duration::from_millis(60),
            |port| {
                if let Ok(l) = TcpListener::bind(("127.0.0.1", port)) {
                    race_holders.lock().unwrap().push(l);
                }
                Command::new("sleep")
                    .arg("30")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .ok()
            },
        );
        assert!(
            collided.is_none(),
            "must reject port owned by another process"
        );
        assert!(st_mutex.lock().unwrap().pending_ports.is_empty());
        drop(race_holders);

        // Pending spawn race with stop_tunnels: bumping stop_gen while a spawn
        // is in flight prevents installing the tunnel and cleans up pending_ports.
        let spawn_token = st_mutex.lock().unwrap().stop_token("A");
        let pending = dummy_tunnel(8150);
        st_mutex.lock().unwrap().pending_ports.insert(8150);
        st_mutex.lock().unwrap().bump_stop_gen("A");
        let installed = install_tunnel(&st_mutex, "A", false, spawn_token, pending, false);
        assert!(installed.is_none());
        let st = st_mutex.lock().unwrap();
        assert!(!st.tunnels.contains_key("A"));
        assert!(!st.pending_ports.contains(&8150));
        drop(occupied);
    }

    #[test]
    fn port_held_at_the_ipv6_wildcard_or_at_localhost_is_not_free() {
        // An `iproxy` left by an earlier run listens as this one does: at
        // the IPv6 wildcard address, which a bind to 127.0.0.1 doesn't see.
        let (wildcard, wildcard_port) = (8101..=8199u16)
            .find_map(|port| {
                let listener = TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)).ok()?;
                Some((listener, port))
            })
            .expect("a port free at the IPv6 wildcard address");
        assert!(!port_is_free(wildcard_port));
        let mut st = WdaState::new_with_leftovers(Vec::new());
        st.next_port = wildcard_port;
        let picked = st.reserve_free_port(false, &[]).expect("free port");
        assert_ne!(picked, wildcard_port, "must skip the other iproxy's port");
        drop(wildcard);

        let local = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        assert!(!port_is_free(local.local_addr().unwrap().port()));
    }

    /// Answers each connection's request with `response`, then keeps the
    /// connection open until the client closes it, as WebDriverAgent 16 does.
    fn serve_without_closing(listener: TcpListener, response: &'static [u8], requests: usize) {
        for stream in listener.incoming().take(requests) {
            let Ok(mut s) = stream else { break };
            let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
            let mut request = Vec::new();
            let mut tmp = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match s.read(&mut tmp) {
                    Ok(n) if n > 0 => request.extend_from_slice(&tmp[..n]),
                    _ => break,
                }
            }
            let _ = s.write_all(response);
            let _ = s.flush();
            // Returns at the client's close, or after 10 s without one.
            while matches!(s.read(&mut tmp), Ok(n) if n > 0) {}
        }
    }

    #[test]
    fn wda_response_is_read_to_its_length_when_the_connection_stays_open() {
        // WebDriverAgent 16.17.7 on iOS 27.2: /status answered in 10 ms and
        // the connection stayed open, so reading until the close timed out
        // and discovery said WebDriverAgent wasn't answering.
        for response in [
            &b"HTTP/1.1 200 OK\r\nContent-Type: application/json;charset=UTF-8\r\nContent-Length: 38\r\nServer: WebDriverAgent/1.0\r\n\r\n{\"value\":{\"ready\":true},\"sessionId\":1}"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1a\r\n{\"value\":{\"ready\":true},\"s\r\nc\r\nessionId\":1}\r\n0\r\n\r\n"[..],
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = std::thread::spawn(move || serve_without_closing(listener, response, 1));
            let st = Mutex::new(WdaState::new_with_leftovers(Vec::new()));
            let route = ResolvedPort {
                port,
                epoch: 0,
                shared: false,
            };
            let started = Instant::now();
            let answer = http_request_for(
                &st,
                "A",
                route,
                "GET",
                "/status",
                None,
                Duration::from_secs(5),
            );
            assert_eq!(
                answer,
                Ok(json!({ "value": { "ready": true }, "sessionId": 1 }))
            );
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "waited for the close: {:?}",
                started.elapsed()
            );
            let _ = server.join();
        }
    }

    #[test]
    fn wda_session_post_recovers_from_stale_session_and_reads_screen_scale() {
        // Mock loopback WDA server:
        // 1. First tap with stale session "old-sid" returns 404 invalid session id.
        // 2. Client invalidates session, checks /status (empty sid), POSTs /session -> "fresh-sid".
        // 3. Client retries tap on "fresh-sid" -> 200 OK.
        // 4. Client queries /session/fresh-sid/wda/screen -> scale 2.0 (iPad).
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let udid = format!("test-udid-{port}");
        let route = {
            let mut st = state().lock().unwrap();
            let route = ResolvedPort {
                port,
                epoch: st.topology_epoch,
                shared: false,
            };
            st.record_session(&udid, route, "old-sid".to_string());
            route
        };

        let server = std::thread::spawn(move || {
            let mut handled = 0usize;
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut req_buf = Vec::new();
                let mut tmp = [0u8; 1024];
                let mut expected_total: Option<usize> = None;
                loop {
                    match s.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => {
                            req_buf.extend_from_slice(&tmp[..n]);
                            if expected_total.is_none()
                                && let Some(hdr_end) =
                                    req_buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                let hdr = String::from_utf8_lossy(&req_buf[..hdr_end]);
                                let cl = hdr
                                    .lines()
                                    .find_map(|l| {
                                        let (k, v) = l.split_once(':')?;
                                        k.eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                expected_total = Some(hdr_end + 4 + cl);
                            }
                            if let Some(total) = expected_total
                                && req_buf.len() >= total
                            {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let req = String::from_utf8_lossy(&req_buf);
                let first_line = req.lines().next().unwrap_or("");
                let (status, body) = if first_line.starts_with("POST /session/old-sid/wda/tap ") {
                    (
                        "404 Not Found",
                        r#"{"value":{"error":"invalid session id","message":"Session does not exist"}}"#,
                    )
                } else if first_line.starts_with("GET /status ") {
                    (
                        "200 OK",
                        r#"{"value":{"state":"success"},"sessionId":null}"#,
                    )
                } else if first_line.starts_with("POST /session ") {
                    (
                        "200 OK",
                        r#"{"value":{"sessionId":"fresh-sid"},"sessionId":"fresh-sid"}"#,
                    )
                } else if first_line.starts_with("POST /session/fresh-sid/wda/tap ") {
                    ("200 OK", r#"{"value":null,"sessionId":"fresh-sid"}"#)
                } else if first_line.starts_with("GET /session/fresh-sid/wda/screen ") {
                    (
                        "200 OK",
                        r#"{"value":{"scale":2,"screenSize":{"width":820,"height":1180}}}"#,
                    )
                } else {
                    (
                        "404 Not Found",
                        r#"{"value":{"message":"unexpected path"}}"#,
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
                let _ = s.shutdown(std::net::Shutdown::Both);
                handled += 1;
                if handled >= 5 {
                    break;
                }
            }
        });

        let tap_res = wda_session_post(
            route,
            &udid,
            "/wda/tap",
            &json!({ "x": 100.0, "y": 200.0 }),
            Duration::from_secs(2),
        );
        assert!(
            tap_res.is_ok(),
            "stale session should auto-recover: {tap_res:?}"
        );

        let scale = scale_for(route, &udid, Some((2360, 1640)));
        assert_eq!(scale, 2.0);

        let _ = server.join();
        invalidate_session(&udid, port);
        state().lock().unwrap().metrics.remove(&(udid, port));
    }

    /// Discovers each USB iPhone in `AGENTSCREEN_IOS_USB_UDIDS`
    /// (comma-separated) and takes a screenshot of it through WebDriverAgent:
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
            stop_tunnels(udid);
        }
    }

    #[test]
    fn extracts_jpeg_frames_from_wda_mjpeg_stream() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=--boundarydonotcross\r\n\r\n");
        buf.extend_from_slice(b"--boundarydonotcross\r\nContent-Type: image/jpeg\r\n\r\n");
        buf.extend_from_slice(&[0xFF, 0xD8, 0x01, 0x02, 0xFF, 0xD9]);
        buf.extend_from_slice(b"\r\n--boundarydonotcross\r\nContent-Type: image/jpeg\r\n\r\n");
        buf.extend_from_slice(&[0xFF, 0xD8, 0x03, 0x04]);

        let f1 = extract_mjpeg_frame(&mut buf).unwrap();
        assert_eq!(f1, vec![0xFF, 0xD8, 0x01, 0x02, 0xFF, 0xD9]);
        assert!(extract_mjpeg_frame(&mut buf).is_none());

        buf.extend_from_slice(&[0x05, 0xFF, 0xD9]);
        let f2 = extract_mjpeg_frame(&mut buf).unwrap();
        assert_eq!(f2, vec![0xFF, 0xD8, 0x03, 0x04, 0x05, 0xFF, 0xD9]);
        assert!(buf.is_empty());
    }
}
