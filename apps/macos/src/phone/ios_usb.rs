//! Physical iPhone/iPad over USB via WebDriverAgent (WDA / XCUITest).
//!
//! Completely background: takes screenshots, reads the XCUI accessibility tree,
//! and injects touches/swipes/keys directly over localhost HTTP/1.1 tunneled
//! through `iproxy` without touching the Mac's mouse or keyboard.

use super::{ActionKind, ActionOutput, ActionRequest, PhoneShot, frame};
use agent_screen_model::phone::{
    PhoneInfo, PhoneKey, PhonePlatform, TunnelRecord, allow_shared_wda_port, ios_usb_id,
    is_leftover_tunnel, parse_tunnel_ledger, scroll_to_swipe, wda_point_scale, wda_type_timeout,
};
use agent_screen_model::phone_tree::{PhoneTree, parse_ios_xml};
use base64::Engine;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const DEFAULT_WDA_PORT: u16 = 8100;
const DEFAULT_MJPEG_PORT: u16 = 9100;
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const PROBE_TIMEOUT: Duration = Duration::from_millis(600);
const DEVICECTL_TIMEOUT: Duration = Duration::from_secs(4);
const IDEVICE_TIMEOUT: Duration = Duration::from_secs(3);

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
    /// Cached WDA session IDs by UDID.
    sessions: HashMap<String, String>,
    /// Cached `(point_width, point_height, scale)` by UDID.
    metrics: HashMap<String, (f64, f64, f64)>,
    /// The last discovery probe's answer by UDID, when no tunnel was up:
    /// discovery starts a tunnel only for the probe, so it waits a while
    /// before starting another.
    probes: HashMap<String, (Instant, Option<(u32, u32)>)>,
    next_port: u16,
    next_mjpeg_port: u16,
    /// USB iOS devices the last discovery saw. With more than one, the
    /// shared 8100/9100 ports could belong to any of them.
    connected_usb_count: usize,
    /// Tunnels an earlier run's ledger listed, read before this run can
    /// start one, until [`reap_leftover_tunnels`] has checked them.
    leftovers: Vec<TunnelRecord>,
}

impl WdaState {
    /// Records how many USB devices discovery saw. Going from at most one to
    /// several drops the sessions, metrics and probes that a shared port may
    /// have filled under the wrong UDID; live tunnels stay.
    fn set_connected_usb_count(&mut self, count: usize) {
        let was_shared = allow_shared_wda_port(self.connected_usb_count);
        self.connected_usb_count = count;
        if was_shared && !allow_shared_wda_port(count) {
            self.sessions.clear();
            self.metrics.clear();
            self.probes.clear();
        }
    }
}

fn shared_ports_allowed() -> bool {
    let st = state().lock().unwrap_or_else(|e| e.into_inner());
    allow_shared_wda_port(st.connected_usb_count)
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
        Mutex::new(WdaState {
            next_port: 8101,
            next_mjpeg_port: 9101,
            leftovers,
            ..Default::default()
        })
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
    let mut raw_devices = discover_via_devicectl();
    if raw_devices.is_empty() {
        raw_devices = discover_via_idevice();
    }
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_connected_usb_count(raw_devices.len());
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

/// A port that reaches WDA for `udid` without starting anything: the
/// `AGENTSCREEN_WDA_URL` override, a WDA already on 8100, or a live tunnel.
fn existing_wda_port(udid: &str) -> Option<u16> {
    if shared_ports_allowed() {
        if let Ok(url) = std::env::var("AGENTSCREEN_WDA_URL")
            && let Some(port) = parse_local_port(&url)
        {
            return Some(port);
        }
        // Check if an existing WDA server is already listening on default 8100.
        if wda_get_json(DEFAULT_WDA_PORT, "/status", PROBE_TIMEOUT).is_ok() {
            return Some(DEFAULT_WDA_PORT);
        }
    }
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tunnel) = st.tunnels.get_mut(udid) {
        if tunnel.child.try_wait().ok().flatten().is_none() {
            return Some(tunnel.port);
        }
        st.tunnels.remove(udid);
    }
    None
}

fn spawn_tunnel(st: &mut WdaState, udid: &str) -> Option<Tunnel> {
    let iproxy = iproxy_path()?;
    let port = st.next_port;
    st.next_port = if port >= 8199 { 8101 } else { port + 1 };
    let child = Command::new(iproxy)
        .args([&format!("{port}:{DEFAULT_WDA_PORT}"), "-u", udid])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    Some(Tunnel { port, child })
}

/// Resolve a localhost port reaching WDA for `udid` while a session uses the
/// phone, starting an `iproxy` tunnel that lasts until [`stop_tunnels`].
fn resolve_wda_port(udid: &str) -> Option<u16> {
    if let Some(port) = existing_wda_port(udid) {
        return Some(port);
    }
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    // Another thread may have started one meanwhile.
    if let Some(tunnel) = st.tunnels.get_mut(udid)
        && tunnel.child.try_wait().ok().flatten().is_none()
    {
        return Some(tunnel.port);
    }
    let tunnel = spawn_tunnel(&mut st, udid)?;
    let port = tunnel.port;
    st.tunnels.insert(udid.to_string(), tunnel);
    save_ledger(&st);
    drop(st);
    // Give iproxy a brief moment to bind.
    std::thread::sleep(Duration::from_millis(80));
    Some(port)
}

/// How long discovery trusts a probe made through a tunnel of its own.
const PROBE_TTL: Duration = Duration::from_secs(30);

/// Whether WDA answers for `udid`, and the screen's size, for discovery.
/// Discovery never leaves a tunnel running: without one already up, it
/// starts one for the probe, stops it after, and reuses the answer for
/// [`PROBE_TTL`].
fn probe_for_discovery(udid: &str) -> Option<(u32, u32)> {
    if let Some(port) = existing_wda_port(udid) {
        return probe_wda(port, udid);
    }
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, answer)) = st.probes.get(udid)
        && at.elapsed() < PROBE_TTL
    {
        return *answer;
    }
    let tunnel = spawn_tunnel(&mut st, udid);
    drop(st);
    let answer = tunnel.and_then(|mut tunnel| {
        std::thread::sleep(Duration::from_millis(80));
        let answer = probe_wda(tunnel.port, udid);
        let _ = tunnel.child.kill();
        let _ = tunnel.child.wait();
        answer
    });
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .probes
        .insert(udid.to_string(), (Instant::now(), answer));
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

fn probe_wda(port: u16, udid: &str) -> Option<(u32, u32)> {
    let status = wda_get_json(port, "/status", PROBE_TIMEOUT).ok()?;
    if let Some(sid) = status.get("sessionId").and_then(Value::as_str)
        && !sid.is_empty()
    {
        state()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sessions
            .insert(udid.to_string(), sid.to_string());
    }
    let cached = state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .metrics
        .get(udid)
        .copied();
    if let Some((pw, ph, scale)) = cached {
        return Some(((pw * scale).round() as u32, (ph * scale).round() as u32));
    }
    // Lightweight screen/window size check.
    let (reported_scale, screen_pt) = query_wda_screen(port, udid, PROBE_TIMEOUT);
    let logical = screen_pt.or_else(|| query_wda_window_size(port, udid, PROBE_TIMEOUT));
    if let Some((w, h)) = logical {
        let scale = wda_point_scale((0, 0), None, reported_scale);
        state()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .metrics
            .insert(udid.to_string(), (w, h, scale));
        return Some(((w * scale).round() as u32, (h * scale).round() as u32));
    }
    Some((1179, 2556))
}

fn invalidate_session(udid: &str) {
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .sessions
        .remove(udid);
}

fn is_stale_session_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("invalid session id")
        || lower.contains("session does not exist")
        || lower.contains("nosuchsession")
        || lower.contains("wda http 404")
}

fn wda_session_get(
    port: u16,
    udid: &str,
    suffix: &str,
    timeout: Duration,
) -> Result<Value, String> {
    let sid = ensure_session(port, udid)?;
    match wda_get_json(port, &format!("/session/{sid}{suffix}"), timeout) {
        Ok(v) => Ok(v),
        Err(e) if is_stale_session_error(&e) => {
            invalidate_session(udid);
            let sid = ensure_session(port, udid)?;
            wda_get_json(port, &format!("/session/{sid}{suffix}"), timeout)
        }
        Err(e) => Err(e),
    }
}

fn wda_session_post(
    port: u16,
    udid: &str,
    suffix: &str,
    body: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    let sid = ensure_session(port, udid)?;
    match wda_post_json(port, &format!("/session/{sid}{suffix}"), body, timeout) {
        Ok(v) => Ok(v),
        Err(e) if is_stale_session_error(&e) => {
            invalidate_session(udid);
            let sid = ensure_session(port, udid)?;
            wda_post_json(port, &format!("/session/{sid}{suffix}"), body, timeout)
        }
        Err(e) => Err(e),
    }
}

fn query_wda_screen(port: u16, udid: &str, timeout: Duration) -> (Option<f64>, Option<(f64, f64)>) {
    let Ok(resp) = wda_session_get(port, udid, "/wda/screen", timeout) else {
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

fn query_wda_window_size(port: u16, udid: &str, timeout: Duration) -> Option<(f64, f64)> {
    let resp = wda_session_get(port, udid, "/window/size", timeout).ok()?;
    let val = resp.get("value")?;
    let w = val.get("width").and_then(Value::as_f64)?;
    let h = val.get("height").and_then(Value::as_f64)?;
    (w > 0.0 && h > 0.0).then_some((w, h))
}

fn ensure_session(port: u16, udid: &str) -> Result<String, String> {
    if let Some(existing) = state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .sessions
        .get(udid)
        .cloned()
    {
        return Ok(existing);
    }
    if let Ok(status) = wda_get_json(port, "/status", HTTP_TIMEOUT)
        && let Some(sid) = status.get("sessionId").and_then(Value::as_str)
        && !sid.is_empty()
    {
        state()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sessions
            .insert(udid.to_string(), sid.to_string());
        return Ok(sid.to_string());
    }
    let body = json!({ "capabilities": {} });
    let resp = wda_post_json(port, "/session", &body, HTTP_TIMEOUT)?;
    let sid = resp
        .get("sessionId")
        .and_then(Value::as_str)
        .or_else(|| resp.pointer("/value/sessionId").and_then(Value::as_str))
        .ok_or_else(|| "WDA did not return a sessionId".to_string())?
        .to_string();
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .sessions
        .insert(udid.to_string(), sid.clone());
    Ok(sid)
}

fn require_wda_port(udid: &str) -> Result<u16, String> {
    let port = resolve_wda_port(udid).ok_or_else(|| {
        "WebDriverAgent is not reachable; start WDA on port 8100 or install iproxy (libimobiledevice).".to_string()
    })?;
    wda_get_json(port, "/status", Duration::from_secs(2)).map_err(|e| {
        format!(
            "WebDriverAgent not responding on 127.0.0.1:{port} ({e}). Run WebDriverAgentRunner on the iPhone via Xcode or set AGENTSCREEN_WDA_URL."
        )
    })?;
    Ok(port)
}

fn scale_for(port: u16, udid: &str, pixel_size: Option<(u32, u32)>) -> f64 {
    if let Some((pw, ph)) = pixel_size
        && pw > 0
        && ph > 0
    {
        let (reported_scale, screen_pt) = query_wda_screen(port, udid, HTTP_TIMEOUT);
        let logical = screen_pt.or_else(|| query_wda_window_size(port, udid, HTTP_TIMEOUT));
        if reported_scale.is_some() || logical.is_some() {
            let scale = wda_point_scale((pw, ph), logical, reported_scale);
            let (lw, lh) = logical.unwrap_or((pw as f64 / scale, ph as f64 / scale));
            state()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .metrics
                .insert(udid.to_string(), (lw, lh, scale));
            return scale;
        }
    }
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .metrics
        .get(udid)
        .map(|(_, _, s)| *s)
        .unwrap_or(3.0)
}

/// Capture a screenshot PNG via WDA `GET /screenshot`.
pub fn capture(udid: &str) -> Result<PhoneShot, String> {
    let port = require_wda_port(udid)?;
    let resp = wda_get_json(port, "/screenshot", HTTP_TIMEOUT)?;
    let b64 = resp
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| "WDA /screenshot returned no image value".to_string())?;
    let png = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| format!("invalid WDA screenshot base64: {e}"))?;
    let (width, height) = frame::png_dimensions(&png)
        .ok_or_else(|| "WDA screenshot was not a valid PNG".to_string())?;
    let _ = scale_for(port, udid, Some((width, height)));
    Ok(PhoneShot { png, width, height })
}

/// Fetch and parse the live iOS XCUI accessibility hierarchy via WDA `/source`.
pub fn ui_tree(udid: &str) -> Result<PhoneTree, String> {
    let port = require_wda_port(udid)?;
    let scale = scale_for(port, udid, None);
    let resp = wda_get_json(port, "/source", HTTP_TIMEOUT)?;
    let xml = resp
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| "WDA /source returned no XML hierarchy".to_string())?;
    parse_ios_xml(xml, scale)
}

/// Execute an action on a USB-connected iPhone through WebDriverAgent.
pub fn perform(info: &PhoneInfo, req: &ActionRequest) -> Result<ActionOutput, String> {
    let udid = &info.serial;
    let port = require_wda_port(udid)?;
    let scale = scale_for(port, udid, Some(info.screen_size));
    let to_pt = |(x, y): (f64, f64)| (x / scale, y / scale);
    let mut note = None;
    let mut apps = None;

    match req.kind {
        ActionKind::Tap => {
            let (x, y) = to_pt(req.coordinate.ok_or("coordinate is required for tap")?);
            wda_session_post(
                port,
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
                port,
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
                port,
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
                port,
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
                port,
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
            wda_session_post(port, udid, "/wda/keys", &json!({ "value": chars }), timeout)?;
        }
        ActionKind::Key => {
            let key_str = req.key.as_deref().ok_or("key is required for key")?;
            let key = PhoneKey::parse(key_str)
                .ok_or_else(|| format!("unsupported phone key: {key_str}"))?;
            match key {
                PhoneKey::Home => {
                    wda_post_json(port, "/wda/homescreen", &json!({}), HTTP_TIMEOUT)?;
                }
                PhoneKey::Lock | PhoneKey::Power | PhoneKey::Sleep => {
                    wda_session_post(port, udid, "/wda/lock", &json!({}), HTTP_TIMEOUT)?;
                }
                PhoneKey::Unlock | PhoneKey::Wake => {
                    wda_session_post(port, udid, "/wda/unlock", &json!({}), HTTP_TIMEOUT)?;
                }
                PhoneKey::VolumeUp | PhoneKey::VolumeDown => {
                    let name = key.wda_button().ok_or("no WDA button for this key")?;
                    wda_session_post(
                        port,
                        udid,
                        "/wda/pressButton",
                        &json!({ "name": name }),
                        HTTP_TIMEOUT,
                    )?;
                }
                PhoneKey::Enter => {
                    wda_session_post(
                        port,
                        udid,
                        "/wda/keys",
                        &json!({ "value": ["\n"] }),
                        HTTP_TIMEOUT,
                    )?;
                }
                PhoneKey::Backspace => {
                    wda_session_post(
                        port,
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
                        port,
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
                port,
                udid,
                "/wda/apps/launch",
                &json!({ "bundleId": app }),
                HTTP_TIMEOUT,
            )?;
        }
        ActionKind::OpenUrl => {
            let url = req.url.as_deref().ok_or("url is required")?;
            wda_session_post(port, udid, "/url", &json!({ "url": url }), HTTP_TIMEOUT)?;
        }
        ActionKind::ListApps => {
            if let Ok(resp) = wda_get_json(port, "/wda/activeAppInfo", HTTP_TIMEOUT)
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
    if !st.tunnels.contains_key(udid) && !st.mjpeg_tunnels.contains_key(udid) {
        return;
    }
    let tunnels = [st.tunnels.remove(udid), st.mjpeg_tunnels.remove(udid)];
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
/// 9100), spawning a dedicated `iproxy` tunnel if needed.
///
/// Mirrors Appium / go-ios / Sonic live-preview architecture: streaming
/// continuous JPEG frames over `multipart/x-mixed-replace` achieves 15–30 FPS
/// instead of HTTP `/screenshot` PNG polling.
pub fn resolve_mjpeg_port(udid: &str) -> Option<u16> {
    if shared_ports_allowed() {
        if let Ok(url) = std::env::var("AGENTSCREEN_WDA_MJPEG_URL")
            && let Some(port) = parse_local_port(&url)
        {
            return Some(port);
        }
        let addr = SocketAddr::from(([127, 0, 0, 1], DEFAULT_MJPEG_PORT));
        if TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok() {
            return Some(DEFAULT_MJPEG_PORT);
        }
    }
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tunnel) = st.mjpeg_tunnels.get_mut(udid) {
        if tunnel.child.try_wait().ok().flatten().is_none() {
            return Some(tunnel.port);
        }
        st.mjpeg_tunnels.remove(udid);
    }
    let iproxy = iproxy_path()?;
    let port = st.next_mjpeg_port;
    st.next_mjpeg_port = if port >= 9199 { 9101 } else { port + 1 };
    let child = Command::new(iproxy)
        .args([&format!("{port}:{DEFAULT_MJPEG_PORT}"), "-u", udid])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    st.mjpeg_tunnels
        .insert(udid.to_string(), Tunnel { port, child });
    save_ledger(&st);
    drop(st);
    std::thread::sleep(Duration::from_millis(80));
    Some(port)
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

fn wda_get_json(port: u16, path: &str, timeout: Duration) -> Result<Value, String> {
    http_request(port, "GET", path, None, timeout)
}

fn wda_post_json(port: u16, path: &str, body: &Value, timeout: Duration) -> Result<Value, String> {
    let payload = serde_json::to_string(body).map_err(|e| e.to_string())?;
    http_request(port, "POST", path, Some(payload.as_bytes()), timeout)
}

fn http_request(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<Value, String> {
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
                if start.elapsed() > timeout {
                    return Err("WDA response read timed out".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("WDA read error: {e}")),
        }
    }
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
    use std::net::TcpListener;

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

    fn seeded_state() -> WdaState {
        let mut st = WdaState::default();
        st.sessions.insert("A".into(), "sid".into());
        st.metrics.insert("A".into(), (390.0, 844.0, 3.0));
        st.probes.insert("A".into(), (Instant::now(), Some((1, 2))));
        st.tunnels.insert("A".into(), dummy_tunnel(8101));
        st.mjpeg_tunnels.insert("A".into(), dummy_tunnel(9101));
        st
    }

    fn kill_tunnels(st: &mut WdaState) {
        for t in st.tunnels.values_mut().chain(st.mjpeg_tunnels.values_mut()) {
            let _ = t.child.kill();
            let _ = t.child.wait();
        }
    }

    #[test]
    fn second_usb_device_clears_shared_caches_but_keeps_tunnels() {
        let mut st = seeded_state();
        st.set_connected_usb_count(1);
        assert!(allow_shared_wda_port(st.connected_usb_count));
        assert!(!st.sessions.is_empty());
        st.set_connected_usb_count(2);
        assert!(!allow_shared_wda_port(st.connected_usb_count));
        assert!(st.sessions.is_empty());
        assert!(st.metrics.is_empty());
        assert!(st.probes.is_empty());
        assert_eq!(st.tunnels.len(), 1);
        assert_eq!(st.mjpeg_tunnels.len(), 1);
        kill_tunnels(&mut st);
    }

    #[test]
    fn repeated_multi_device_ticks_keep_caches() {
        let mut st = WdaState::default();
        st.set_connected_usb_count(2);
        st.sessions.insert("A".into(), "sid".into());
        st.metrics.insert("A".into(), (390.0, 844.0, 3.0));
        st.probes.insert("A".into(), (Instant::now(), None));
        st.set_connected_usb_count(2);
        assert_eq!(st.sessions.len(), 1);
        assert_eq!(st.metrics.len(), 1);
        assert_eq!(st.probes.len(), 1);
    }

    #[test]
    fn dropping_back_to_one_device_keeps_caches() {
        let mut st = WdaState::default();
        st.set_connected_usb_count(2);
        st.sessions.insert("A".into(), "sid".into());
        st.set_connected_usb_count(1);
        assert_eq!(st.sessions.len(), 1);
        assert!(allow_shared_wda_port(st.connected_usb_count));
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
        state()
            .lock()
            .unwrap()
            .sessions
            .insert(udid.clone(), "old-sid".to_string());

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
            port,
            &udid,
            "/wda/tap",
            &json!({ "x": 100.0, "y": 200.0 }),
            Duration::from_secs(2),
        );
        assert!(
            tap_res.is_ok(),
            "stale session should auto-recover: {tap_res:?}"
        );

        let scale = scale_for(port, &udid, Some((2360, 1640)));
        assert_eq!(scale, 2.0);

        let _ = server.join();
        invalidate_session(&udid);
        state().lock().unwrap().metrics.remove(&udid);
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
