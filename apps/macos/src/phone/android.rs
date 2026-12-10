//! Android phone backend via ADB (USB, wireless TCP/IP, and Android Emulators).

use super::driver::{Changed, PhoneDriver, PhoneError};
use super::scrcpy::PerformOutcome;
use super::setup::{SetupAction, SetupPlan, plan_for_android};
use super::{ActionKind, ActionOutput, ActionRequest, DirectInput, PhoneShot, WarnThrottle, frame};
use agent_screen_model::phone::{
    AdbSource, AndroidLaunch, PhoneId, PhoneInfo, PhoneKey, PhonePlatform, adb_ascii_chunks,
    adb_resolution_warning, adb_server_version_mismatch_line, android_id, android_launch_target,
    is_adb_transport_error, is_app_bundle_exe_path, scroll_to_swipe, select_adb_candidate,
    sh_single_quote,
};
use agent_screen_model::phone_caps::{
    PhoneCaps, PointerMode, WheelMode, android_keycode, base_caps,
};
use agent_screen_model::phone_tree::{PhoneTree, parse_android_xml};
use base64::Engine;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const CMD_TIMEOUT: Duration = Duration::from_secs(12);
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(10);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(8);
const ADB_ASCII_CHUNK_LEN: usize = 48;

fn warn_throttle() -> &'static WarnThrottle {
    static THROTTLE: OnceLock<WarnThrottle> = OnceLock::new();
    THROTTLE.get_or_init(|| WarnThrottle::new(Duration::from_secs(30)))
}

fn check_executable_file(path: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "not found".to_string(),
        _ => e.to_string(),
    })?;
    if !meta.is_file() {
        return Err("not a regular file".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        if mode & 0o111 == 0 {
            return Err(format!("not executable (mode {mode:#o})"));
        }
    }
    Ok(())
}

fn is_executable_file(path: &Path) -> bool {
    check_executable_file(path).is_ok()
}

enum BundledAdbProbe {
    Found(PathBuf),
    MissingInBundle { expected: PathBuf, reason: String },
    NotInBundle,
}

fn probe_bundled_adb() -> BundledAdbProbe {
    let mut bundle_candidate: Option<PathBuf> = None;
    if let Some(exe) = objc2_foundation::NSBundle::mainBundle().executablePath() {
        let exe_str = exe.to_string();
        let candidate = PathBuf::from(&exe_str).with_file_name("adb");
        if is_executable_file(&candidate) {
            return BundledAdbProbe::Found(candidate);
        }
        if is_app_bundle_exe_path(&exe_str) {
            bundle_candidate = Some(candidate);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let candidate = exe.with_file_name("adb");
        if is_executable_file(&candidate) {
            return BundledAdbProbe::Found(candidate);
        }
        if bundle_candidate.is_none() && is_app_bundle_exe_path(&exe.to_string_lossy()) {
            bundle_candidate = Some(candidate);
        }
    }
    if let Some(expected) = bundle_candidate {
        let reason = check_executable_file(&expected)
            .err()
            .unwrap_or_else(|| "not executable".to_string());
        BundledAdbProbe::MissingInBundle { expected, reason }
    } else {
        BundledAdbProbe::NotInBundle
    }
}

/// Locate the `adb` binary and report where it came from.
///
/// Prefers explicit `ADB`, then an existing system/SDK install (so we share
/// Android Studio's or Homebrew's running port-5037 daemon without a version
/// mismatch), and falls back to the `adb` bundled inside `Agent Screen.app`
/// (`Contents/MacOS/adb`) or `target/` for bare `cargo run`.
///
/// Logs a deduplicated warning if an explicit `ADB` override or a macOS `.app`
/// bundle's `Contents/MacOS/adb` is missing or not executable.
pub fn adb_resolved() -> Option<(AdbSource, PathBuf)> {
    let mut env_error: Option<(String, String)> = None;
    let env_bin = match std::env::var_os("ADB").filter(|s| !s.is_empty()) {
        Some(raw) => {
            let p = PathBuf::from(raw);
            match check_executable_file(&p) {
                Ok(()) => Some(p),
                Err(reason) => {
                    env_error = Some((p.display().to_string(), reason));
                    None
                }
            }
        }
        None => None,
    };

    let system_bin = find_system_adb();
    let mut bundled_error: Option<(String, String)> = None;
    let bundled_bin = match probe_bundled_adb() {
        BundledAdbProbe::Found(p) => Some(p),
        BundledAdbProbe::MissingInBundle { expected, reason } => {
            bundled_error = Some((expected.display().to_string(), reason));
            None
        }
        BundledAdbProbe::NotInBundle => None,
    };
    let dev_bin = {
        let p = PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../target/adb-r37.0.0/adb"
        ));
        is_executable_file(&p).then_some(p)
    };

    let candidates = [
        (AdbSource::Env, env_bin),
        (AdbSource::System, system_bin),
        (AdbSource::Bundled, bundled_bin),
        (AdbSource::DevTarget, dev_bin),
    ];
    let resolved = select_adb_candidate(&candidates).map(|(src, path)| (src, path.clone()));

    let selected_str = resolved
        .as_ref()
        .map(|(src, p)| (*src, p.display().to_string()));
    if let Some(msg) = adb_resolution_warning(
        env_error.as_ref().map(|(p, r)| (p.as_str(), r.as_str())),
        bundled_error
            .as_ref()
            .map(|(p, r)| (p.as_str(), r.as_str())),
        selected_str.as_ref().map(|(s, p)| (*s, p.as_str())),
    ) {
        warn_throttle().warn("adb-resolve", &msg);
    } else {
        warn_throttle().clear("adb-resolve");
    }

    if let Some((src, ref path)) = resolved {
        static LAST_SELECTED: OnceLock<Mutex<Option<(AdbSource, PathBuf)>>> = OnceLock::new();
        let mut last = LAST_SELECTED
            .get_or_init(|| Mutex::new(None))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if last.as_ref() != Some(&(src, path.clone())) {
            log::info!("adb: using {} adb at {}", src.as_str(), path.display());
            *last = Some((src, path.clone()));
        }
    }

    resolved
}

fn find_system_adb_in(
    path_var: Option<&OsStr>,
    android_home: Option<&OsStr>,
    android_sdk_root: Option<&OsStr>,
    home: Option<&OsStr>,
    extra_dirs: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(path_var) = path_var {
        for dir in std::env::split_paths(path_var) {
            let candidate = dir.join("adb");
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    let mut candidates = Vec::new();
    for sdk in [android_home, android_sdk_root].into_iter().flatten() {
        if !sdk.is_empty() {
            candidates.push(PathBuf::from(sdk).join("platform-tools/adb"));
        }
    }
    if let Some(home) = home
        && !home.is_empty()
    {
        candidates.push(PathBuf::from(home).join("Library/Android/sdk/platform-tools/adb"));
    }
    candidates.extend(extra_dirs.iter().map(|d| d.join("adb")));
    candidates.into_iter().find(|p| is_executable_file(p))
}

fn find_system_adb() -> Option<PathBuf> {
    if agent_screen_mcp::endpoint::instance().as_deref() == Some("e2e")
        && std::env::var("AGENTSCREEN_NO_XCODE").ok().as_deref() == Some("1")
    {
        return None;
    }
    let path_var = std::env::var_os("PATH");
    let android_home = std::env::var_os("ANDROID_HOME");
    let android_sdk_root = std::env::var_os("ANDROID_SDK_ROOT");
    let home = std::env::var_os("HOME");
    let standard = [
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    find_system_adb_in(
        path_var.as_deref(),
        android_home.as_deref(),
        android_sdk_root.as_deref(),
        home.as_deref(),
        &standard,
    )
}

/// Locate the `adb` binary (system install or bundled helper).
pub fn adb_path() -> Option<PathBuf> {
    adb_resolved().map(|(_, p)| p)
}

/// Restart the local ADB daemon (`kill-server` followed by `start-server`) so
/// an offline or stuck USB phone can re-authorize cleanly.
pub fn restart_server() -> Result<(), String> {
    match run_adb(&["kill-server"], Duration::from_secs(5)) {
        Ok(out) if !out.status.success() => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            log::warn!(
                "adb: kill-server exited {} before restart{}",
                out.status,
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                }
            );
        }
        Ok(_) => {}
        Err(err) => {
            log::warn!("adb: kill-server failed before restart: {err}");
        }
    }
    let out = run_adb(&["start-server"], Duration::from_secs(8))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("adb start-server failed ({})", out.status)
        } else {
            stderr
        });
    }
    Ok(())
}

fn validate_wireless_arg<'a>(label: &str, raw: &'a str) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("wireless {label} cannot be empty"));
    }
    if trimmed.starts_with('-') {
        return Err(format!(
            "invalid wireless {label} {trimmed:?}: must not start with '-'"
        ));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!(
            "invalid wireless {label} {trimmed:?}: contains whitespace or control characters"
        ));
    }
    Ok(trimmed)
}

/// Classify `adb connect <addr>` output.
///
/// `adb connect` exits `0` even on `"unable to connect"`, `"failed to connect"`,
/// and `"failed to resolve host"`, so require a positive `"connected to "` or
/// `"already connected to "` line.
fn classify_adb_connect_output(
    success: bool,
    stdout: &[u8],
    stderr: &[u8],
) -> Result<String, String> {
    let out = String::from_utf8_lossy(stdout).trim().to_string();
    let err = String::from_utf8_lossy(stderr).trim().to_string();
    if success {
        let connected = out.lines().any(|line| {
            let lower = line.trim().to_ascii_lowercase();
            lower.starts_with("connected to ") || lower.starts_with("already connected to ")
        });
        if connected {
            return Ok(out);
        }
    }
    Err(if !err.is_empty() {
        err
    } else if !out.is_empty() {
        out
    } else {
        "adb connect failed".to_string()
    })
}

/// Connect to a wireless Android device (`adb connect host:port`).
pub fn connect_wireless(addr: &str) -> Result<String, String> {
    let addr = validate_wireless_arg("address", addr)?;
    let out = run_adb(&["connect", addr], Duration::from_secs(10))?;
    classify_adb_connect_output(out.status.success(), &out.stdout, &out.stderr)
}

/// Disconnect a wireless Android device (`adb disconnect host:port`).
pub fn disconnect_wireless(addr: &str) -> Result<String, String> {
    let addr = validate_wireless_arg("address", addr)?;
    let out = run_adb(&["disconnect", addr], Duration::from_secs(5))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() || stdout.to_ascii_lowercase().starts_with("error:") {
        return Err(if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("adb disconnect failed ({})", out.status)
        });
    }
    Ok(stdout)
}

/// Run an `adb` command with a hard wall-clock timeout and concurrent pipe
/// draining so a hung daemon or large screenshot never wedges Agent Screen.
fn run_adb(args: &[&str], timeout: Duration) -> Result<Output, String> {
    let (src, bin) = adb_resolved().ok_or_else(|| {
        "adb not found; reinstall Agent Screen or run apps/macos/scripts/adb.sh".to_string()
    })?;
    let out = super::run_cmd_with_timeout(&bin, args, timeout).map_err(|err| {
        warn_throttle().warn(
            "adb-exec",
            &format!(
                "adb: {} ({}) execution failed: {err}",
                bin.display(),
                src.as_str()
            ),
        );
        err
    })?;
    let stdout_lossy = String::from_utf8_lossy(&out.stdout);
    let stderr_lossy = String::from_utf8_lossy(&out.stderr);
    if let Some(line) = adb_server_version_mismatch_line(&stdout_lossy, &stderr_lossy) {
        warn_throttle().warn(
            "adb-version-mismatch",
            &format!(
                "adb: port-5037 server version conflict using {} ({}): {line}",
                bin.display(),
                src.as_str()
            ),
        );
    }
    Ok(out)
}

fn run_adb_checked(serial: &str, args: &[&str], timeout: Duration) -> Result<Vec<u8>, String> {
    let mut full = Vec::with_capacity(args.len() + 2);
    full.push("-s");
    full.push(serial);
    full.extend_from_slice(args);
    let out = run_adb(&full, timeout)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        return Err(if msg.is_empty() {
            format!("adb failed with status {}", out.status)
        } else {
            msg
        });
    }
    Ok(out.stdout)
}

/// Run `adb -s <serial> <args>`, failing on a non-zero exit.
pub(super) fn adb(serial: &str, args: &[&str], timeout: Duration) -> Result<Vec<u8>, String> {
    run_adb_checked(serial, args, timeout)
}

/// Quote an agent-supplied argument for the phone's `sh` (see `sh_single_quote`).
fn shell_arg(arg: &str) -> Result<String, String> {
    sh_single_quote(arg).ok_or_else(|| {
        "argument has NUL or control characters the phone's shell cannot take".to_string()
    })
}

/// Structured transport state parsed from `adb devices -l`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum AdbDeviceState {
    Device,
    Unauthorized,
    Offline,
    Connecting,
    Recovery,
    Sideload,
    Bootloader,
    NoPermissions,
    Other(String),
}

/// One parsed entry from `adb devices -l`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct AdbDevice {
    serial: String,
    state: AdbDeviceState,
    model: Option<String>,
    device: Option<String>,
}

fn parse_adb_device_line(line: &str) -> Option<AdbDevice> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('*') {
        return None;
    }
    let lower_head = trimmed.to_ascii_lowercase();
    if lower_head.starts_with("adb server")
        || lower_head.starts_with("adb:")
        || lower_head.starts_with("daemon ")
    {
        return None;
    }

    // Parse backwards across known trailing `key:val` tokens so serials with
    // spaces (Bonjour mDNS wireless debugging serials like
    // `adb-... (2)._adb-tls-connect._tcp`) stay intact.
    let mut head = trimmed;
    let mut model = None;
    let mut device = None;
    while let Some(token) = head.split_whitespace().next_back() {
        let prefix = head[..head.len() - token.len()].trim_end();
        if !prefix.contains(char::is_whitespace) {
            break;
        }
        let Some((key, val)) = token.split_once(':') else {
            break;
        };
        if !matches!(key, "usb" | "product" | "model" | "device" | "transport_id") {
            break;
        }
        if key == "model" && !val.is_empty() && model.is_none() {
            model = Some(val.replace('_', " "));
        } else if key == "device" && !val.is_empty() && device.is_none() {
            device = Some(val.to_string());
        }
        head = prefix;
    }

    // Two-word `no permissions` state (optionally followed by `(reason)` / `; see [...]`).
    if let Some(pos) = head.rfind("no permissions") {
        let before_ok = pos > 0 && head[..pos].ends_with(char::is_whitespace);
        let after = &head[pos + "no permissions".len()..];
        let after_ok = after.is_empty()
            || after.starts_with(char::is_whitespace)
            || after.starts_with('(')
            || after.starts_with(';');
        if before_ok && after_ok {
            let serial = head[..pos].trim_end();
            if !serial.is_empty() {
                return Some(AdbDevice {
                    serial: serial.to_string(),
                    state: AdbDeviceState::NoPermissions,
                    model,
                    device,
                });
            }
        }
    }

    let state_tok = head.split_whitespace().next_back()?;
    let serial = head[..head.len() - state_tok.len()].trim_end();
    if serial.is_empty() {
        return None;
    }
    let state = match state_tok {
        "device" => AdbDeviceState::Device,
        "unauthorized" | "authorizing" => AdbDeviceState::Unauthorized,
        "offline" => AdbDeviceState::Offline,
        "connecting" => AdbDeviceState::Connecting,
        "recovery" | "rescue" => AdbDeviceState::Recovery,
        "sideload" => AdbDeviceState::Sideload,
        "bootloader" => AdbDeviceState::Bootloader,
        "host" | "detached" | "unknown" => AdbDeviceState::Other(state_tok.to_string()),
        _ => return None,
    };
    Some(AdbDevice {
        serial: serial.to_string(),
        state,
        model,
        device,
    })
}

/// Parse `adb devices -l` stdout strictly: require the `List of devices attached`
/// header, ignore daemon notices and server-version mismatch lines, preserve
/// spaces in mDNS serials, and classify ADB states cleanly.
fn parse_adb_devices(text: &str) -> Vec<AdbDevice> {
    let mut seen_header = false;
    let mut devices = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !seen_header {
            if trimmed.starts_with("List of devices attached") {
                seen_header = true;
            }
            continue;
        }
        if let Some(dev) = parse_adb_device_line(trimmed) {
            devices.push(dev);
        }
    }
    devices
}

fn status_note_for_state(state: &AdbDeviceState) -> Option<String> {
    match state {
        AdbDeviceState::Device => None,
        AdbDeviceState::Unauthorized => {
            Some("Unlock the Android device and accept the USB debugging prompt.".to_string())
        }
        AdbDeviceState::Offline => {
            Some("Android device is offline; reconnect USB or restart adb.".into())
        }
        AdbDeviceState::Connecting => {
            Some("Android device is connecting; wait a moment or reconnect.".into())
        }
        AdbDeviceState::Recovery => {
            Some("Android device is in recovery mode; reboot into Android to control it.".into())
        }
        AdbDeviceState::Sideload => Some(
            "Android device is in ADB sideload mode; reboot into Android to control it.".into(),
        ),
        AdbDeviceState::Bootloader => {
            Some("Android device is in bootloader mode; reboot into Android to control it.".into())
        }
        AdbDeviceState::NoPermissions => {
            Some("Insufficient permissions to access the Android device over USB.".into())
        }
        AdbDeviceState::Other(other) => Some(format!("Android device state: {other}")),
    }
}

/// Discover all connected Android devices and running emulators.
pub fn discover() -> Vec<PhoneInfo> {
    let out = match run_adb(&["devices", "-l"], DISCOVER_TIMEOUT) {
        Ok(out) => out,
        Err(err) => {
            warn_throttle().warn(
                "adb-discover",
                &format!("android: adb devices -l failed: {err}"),
            );
            return Vec::new();
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        warn_throttle().warn(
            "adb-discover",
            &format!(
                "android: adb devices -l exited {}{}",
                out.status,
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                }
            ),
        );
        return Vec::new();
    }
    warn_throttle().clear("adb-discover");
    let text = String::from_utf8_lossy(&out.stdout);
    if !text.trim().is_empty() && !text.contains("List of devices attached") {
        warn_throttle().warn(
            "adb-discover-header",
            &format!(
                "android: adb devices -l succeeded without expected header: {:?}",
                text.trim()
            ),
        );
    } else {
        warn_throttle().clear("adb-discover-header");
    }
    let mut phones = Vec::new();
    for dev in parse_adb_devices(&text) {
        let is_physical = !dev.serial.starts_with("emulator-");
        let available = dev.state == AdbDeviceState::Device;
        let status_note = status_note_for_state(&dev.state);
        let name = dev.model.or(dev.device).unwrap_or_else(|| {
            if is_physical {
                format!("Android ({})", dev.serial)
            } else {
                format!("Android Emulator ({})", dev.serial)
            }
        });
        // Leave unknown dimensions as `(0, 0)` so `Phones::sync` preserves any
        // previously known resolution instead of clobbering 1440p/tablets.
        let (screen_size, os_version) = if available {
            (
                probe_size(&dev.serial).unwrap_or((0, 0)),
                probe_version(&dev.serial),
            )
        } else {
            ((0, 0), None)
        };
        phones.push(PhoneInfo {
            id: android_id(&dev.serial),
            platform: PhonePlatform::Android,
            route: agent_screen_model::phone::PhoneRoute::Adb,
            name,
            serial: dev.serial,
            os_version,
            screen_size,
            available,
            status_note,
            is_physical,
        });
    }
    phones
}

pub(super) fn probe_size(serial: &str) -> Option<(u32, u32)> {
    let key = format!("probe-size:{serial}");
    let bytes = match run_adb_checked(serial, &["shell", "wm", "size"], Duration::from_secs(3)) {
        Ok(b) => b,
        Err(err) => {
            warn_throttle().warn(
                &key,
                &format!("android {serial}: shell wm size failed: {err}"),
            );
            return None;
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    // Prefer "Override size: WxH" if present, else "Physical size: WxH".
    let mut found = None;
    for line in text.lines() {
        if let Some((_, rhs)) = line.split_once(':')
            && let Some((w, h)) = rhs.trim().split_once('x')
            && let (Ok(w), Ok(h)) = (w.trim().parse::<u32>(), h.trim().parse::<u32>())
            && w > 0
            && h > 0
        {
            found = Some((w, h));
        }
    }
    if found.is_none() {
        warn_throttle().warn(
            &key,
            &format!(
                "android {serial}: could not parse screen size from wm size output: {:?}",
                text.trim()
            ),
        );
    } else {
        warn_throttle().clear(&key);
    }
    found
}

fn probe_version(serial: &str) -> Option<String> {
    let key = format!("probe-version:{serial}");
    let bytes = match run_adb_checked(
        serial,
        &["shell", "getprop", "ro.build.version.release"],
        Duration::from_secs(2),
    ) {
        Ok(b) => {
            warn_throttle().clear(&key);
            b
        }
        Err(err) => {
            warn_throttle().warn(
                &key,
                &format!("android {serial}: getprop ro.build.version.release failed: {err}"),
            );
            return None;
        }
    };
    let ver = String::from_utf8_lossy(&bytes).trim().to_string();
    (!ver.is_empty()).then(|| format!("Android {ver}"))
}

/// Capture a PNG screenshot directly from the device (`exec-out screencap -p`).
pub fn capture(serial: &str) -> Result<PhoneShot, String> {
    let png = run_adb_checked(serial, &["exec-out", "screencap", "-p"], CAPTURE_TIMEOUT)?;
    let (width, height) = frame::png_dimensions(&png)
        .ok_or_else(|| "android screencap did not return a valid PNG".to_string())?;
    Ok(PhoneShot { png, width, height })
}

/// Live-preview frame capture for Android: uses `screencap -p` (measured ~236 ms
/// for 555 KB PNG vs ~525 ms for 10.4 MB raw RGBA on 1080x2400 screens), falling
/// back to raw uncompressed `screencap` if PNG encoding fails on older ROMs.
pub fn capture_pixel_buffer(
    serial: &str,
    max_dim: Option<usize>,
) -> Result<(core_video::pixel_buffer::CVPixelBuffer, u32, u32), String> {
    let fallback_key = format!("screencap-fallback:{serial}");
    let png_err = match capture(serial) {
        Ok(shot) => match frame::decode_to_pixel_buffer(&shot.png, max_dim) {
            Ok(decoded) => {
                warn_throttle().clear(&fallback_key);
                return Ok(decoded);
            }
            Err(err) => format!("PNG decode failed: {err}"),
        },
        Err(err) => {
            if is_adb_transport_error(&err) {
                return Err(err);
            }
            err
        }
    };
    warn_throttle().warn(
        &fallback_key,
        &format!(
            "android {serial}: screencap -p failed ({png_err}); falling back to raw screencap"
        ),
    );
    let raw = run_adb_checked(serial, &["exec-out", "screencap"], CAPTURE_TIMEOUT).map_err(
        |raw_err| format!("screencap -p failed ({png_err}); raw screencap failed ({raw_err})"),
    )?;
    frame::decode_android_raw_screencap(&raw, max_dim).map_err(|raw_err| {
        format!("screencap -p failed ({png_err}); raw screencap decode failed ({raw_err})")
    })
}

/// Dump and parse the live Android UI accessibility hierarchy.
pub fn ui_tree(serial: &str) -> Result<PhoneTree, String> {
    let mut idle_state_hit = false;
    let mut last_fast_err: Option<String> = None;

    // Fast paths: dump straight to /dev/tty (no temp file on device).
    // Try normal dump first, then `--compressed` which reduces tree size and
    // often succeeds on screens with busy layouts or animations.
    for args in [
        &["exec-out", "uiautomator", "dump", "/dev/tty"][..],
        &[
            "exec-out",
            "uiautomator",
            "dump",
            "--compressed",
            "/dev/tty",
        ][..],
    ] {
        match run_adb_checked(serial, args, CMD_TIMEOUT) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                if text.contains("<hierarchy") {
                    return parse_android_xml(&text);
                }
                if text.to_ascii_lowercase().contains("idle state") {
                    idle_state_hit = true;
                }
                let snippet = text.trim();
                last_fast_err = Some(if snippet.is_empty() {
                    "empty output".to_string()
                } else {
                    snippet.chars().take(160).collect()
                });
            }
            Err(e) => {
                if is_adb_transport_error(&e) {
                    return Err(e);
                }
                if e.to_ascii_lowercase().contains("idle state") {
                    idle_state_hit = true;
                }
                last_fast_err = Some(e);
            }
        }
    }

    // Fallback: dump to /data/local/tmp, read back, and clean up.
    let remote = "/data/local/tmp/agent-screen-ui.xml";
    log::warn!(
        "android {serial}: uiautomator /dev/tty dump failed ({}); falling back to {remote}",
        last_fast_err.as_deref().unwrap_or("unknown error")
    );
    let dump_res = match run_adb_checked(
        serial,
        &["shell", "uiautomator", "dump", "--compressed", remote],
        CMD_TIMEOUT,
    ) {
        Ok(out) => Ok(out),
        Err(e) => {
            if is_adb_transport_error(&e) {
                Err(e)
            } else {
                if e.to_ascii_lowercase().contains("idle state") {
                    idle_state_hit = true;
                }
                log::warn!(
                    "android {serial}: uiautomator --compressed dump to {remote} failed ({e}); retrying uncompressed"
                );
                run_adb_checked(
                    serial,
                    &["shell", "uiautomator", "dump", remote],
                    CMD_TIMEOUT,
                )
            }
        }
    };
    if let Err(e) = dump_res {
        if let Err(rm_err) = run_adb_checked(
            serial,
            &["shell", "rm", "-f", remote],
            Duration::from_secs(2),
        ) {
            log::debug!("android {serial}: cleanup rm -f {remote} after dump failure: {rm_err}");
        }
        if idle_state_hit || e.to_ascii_lowercase().contains("idle state") {
            return Err(format!(
                "Android uiautomator could not reach idle state (active animation or spinner on screen): {e}. Use computer with screenshot and coordinates instead."
            ));
        }
        return Err(e);
    }
    let bytes = run_adb_checked(serial, &["exec-out", "cat", remote], CMD_TIMEOUT);
    if let Err(rm_err) = run_adb_checked(
        serial,
        &["shell", "rm", "-f", remote],
        Duration::from_secs(2),
    ) {
        log::warn!("android {serial}: failed to remove temporary UI dump {remote}: {rm_err}");
    }
    let text = String::from_utf8_lossy(&bytes?).into_owned();
    parse_android_xml(&text)
}

/// Execute an action on an Android device without taking the post-action
/// screenshot (owned by `hub::perform`).
fn perform_action(info: &PhoneInfo, req: &ActionRequest) -> Result<ActionOutput, String> {
    let serial = &info.serial;
    let mut note = None;
    let mut apps = None;

    // A live scrcpy session (the Viewer, Peek or the card shows the phone)
    // injects in milliseconds; `adb shell input` stays the fallback.
    settle(super::scrcpy::perform(info, req), serial, || {
        perform_adb(info, req, &mut note, &mut apps)
    })?;

    Ok(ActionOutput {
        note,
        apps,
        shot: None,
    })
}

pub(crate) struct AndroidDriver;

impl PhoneDriver for AndroidDriver {
    fn discover(&self) -> Vec<PhoneInfo> {
        let mut devs = discover();
        super::remote::merge_remote_android(&mut devs);
        devs
    }

    fn caps(&self, info: &PhoneInfo) -> PhoneCaps {
        let mut caps = base_caps(info.route);
        if super::scrcpy::is_live(&info.serial) {
            caps.pointer = PointerMode::Live;
            caps.wheel = WheelMode::Live;
        }
        caps
    }

    fn setup(&self, info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
        plan_for_android(info, retrying)
    }

    fn run_setup(
        &self,
        info: &PhoneInfo,
        action: SetupAction,
        changed: Changed,
    ) -> Result<(), PhoneError> {
        match action {
            SetupAction::RestartAdb => {
                if let Err(err) = std::thread::Builder::new()
                    .name("phone-restart-adb".into())
                    .spawn(move || {
                        if let Err(err) = restart_server() {
                            log::warn!("android: restart adb failed: {err}");
                        }
                        changed();
                    })
                {
                    return Err(PhoneError::failed(format!(
                        "failed to start adb restart task: {err}"
                    )));
                }
                Ok(())
            }
            SetupAction::Retry | SetupAction::RetryEndpoint => {
                super::remote::retry_endpoint(&info.id);
                changed();
                Ok(())
            }
            _ => Err(PhoneError::unsupported(
                "setup action does not apply to Android",
            )),
        }
    }

    fn capture(&self, info: &PhoneInfo) -> Result<PhoneShot, PhoneError> {
        capture(&info.serial).map_err(PhoneError::failed)
    }

    fn ui_tree(&self, info: &PhoneInfo) -> Result<PhoneTree, PhoneError> {
        ui_tree(&info.serial).map_err(PhoneError::failed)
    }

    fn perform(&self, info: &PhoneInfo, req: &ActionRequest) -> Result<ActionOutput, PhoneError> {
        perform_action(info, req).map_err(PhoneError::failed)
    }

    fn live_input(&self, info: &PhoneInfo, input: DirectInput) -> Result<(), PhoneError> {
        super::scrcpy::dispatch_direct(info, input).map_err(PhoneError::failed)
    }

    fn release(&self, _id: &PhoneId) {}

    fn disconnect(&self, _id: &PhoneId) {}

    fn debug(&self) -> serde_json::Value {
        serde_json::json!({
            "adbSource": adb_resolved().map(|(src, _)| src.as_str()),
        })
    }
}

/// Finish an action the live session was asked for first. `adb` runs it only
/// when the phone got none of it: after a part got through, running it again
/// would repeat that part (a second scroll, the same text twice).
fn settle(
    outcome: PerformOutcome,
    serial: &str,
    adb: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    match outcome {
        PerformOutcome::Done => Ok(()),
        PerformOutcome::Unavailable => adb(),
        PerformOutcome::FailedBeforeSend(e) => {
            log::warn!("scrcpy input on {serial} failed before it sent anything, using adb: {e}");
            adb()
        }
        PerformOutcome::Invalid(e) => Err(e),
        PerformOutcome::PartialFailure(e) => {
            log::warn!("scrcpy input on {serial} stopped partway, not repeating it over adb: {e}");
            Err(format!(
                "scrcpy input stopped partway through the action ({e}); check the phone screen before retrying"
            ))
        }
    }
}

/// `req` through `adb shell` commands, one process per input event.
fn perform_adb(
    info: &PhoneInfo,
    req: &ActionRequest,
    note: &mut Option<String>,
    apps: &mut Option<Vec<String>>,
) -> Result<(), String> {
    let serial = &info.serial;
    match req.kind {
        ActionKind::Tap => {
            let (x, y) = req.coordinate.ok_or("coordinate is required for tap")?;
            let (xs, ys) = (x.round().to_string(), y.round().to_string());
            run_adb_checked(serial, &["shell", "input", "tap", &xs, &ys], CMD_TIMEOUT)?;
        }
        ActionKind::DoubleTap => {
            let (x, y) = req
                .coordinate
                .ok_or("coordinate is required for double_tap")?;
            let (xs, ys) = (x.round().to_string(), y.round().to_string());
            run_adb_checked(serial, &["shell", "input", "tap", &xs, &ys], CMD_TIMEOUT)?;
            std::thread::sleep(Duration::from_millis(60));
            run_adb_checked(serial, &["shell", "input", "tap", &xs, &ys], CMD_TIMEOUT)?;
        }
        ActionKind::LongPress => {
            let (x, y) = req
                .coordinate
                .ok_or("coordinate is required for long_press")?;
            let dur = req.duration_ms.unwrap_or(700).clamp(300, 5000).to_string();
            let (xs, ys) = (x.round().to_string(), y.round().to_string());
            run_adb_checked(
                serial,
                &["shell", "input", "swipe", &xs, &ys, &xs, &ys, &dur],
                CMD_TIMEOUT,
            )?;
        }
        ActionKind::Swipe => {
            let (x1, y1) = req
                .start_coordinate
                .ok_or("start_coordinate is required for swipe")?;
            let (x2, y2) = req.coordinate.ok_or("coordinate is required for swipe")?;
            let dur = req.duration_ms.unwrap_or(300).clamp(50, 5000).to_string();
            let (x1s, y1s) = (x1.round().to_string(), y1.round().to_string());
            let (x2s, y2s) = (x2.round().to_string(), y2.round().to_string());
            run_adb_checked(
                serial,
                &["shell", "input", "swipe", &x1s, &y1s, &x2s, &y2s, &dur],
                CMD_TIMEOUT,
            )?;
        }
        ActionKind::Scroll => {
            let dir = req
                .scroll_direction
                .ok_or("scroll_direction is required for scroll")?;
            let amount = req.scroll_amount.unwrap_or(5);
            let screen = if info.screen_size.0 > 0 && info.screen_size.1 > 0 {
                info.screen_size
            } else {
                match probe_size(serial) {
                    Some(size) => size,
                    None => {
                        log::warn!(
                            "android {serial}: screen size unknown and wm size probe failed; falling back to 1080x2400 for scroll"
                        );
                        (1080, 2400)
                    }
                }
            };
            let ((x1, y1), (x2, y2), dur) = scroll_to_swipe(req.coordinate, dir, amount, screen);
            let (x1s, y1s) = (x1.round().to_string(), y1.round().to_string());
            let (x2s, y2s) = (x2.round().to_string(), y2.round().to_string());
            let durs = dur.to_string();
            run_adb_checked(
                serial,
                &["shell", "input", "swipe", &x1s, &y1s, &x2s, &y2s, &durs],
                CMD_TIMEOUT,
            )?;
        }
        ActionKind::Type => {
            let text = req.text.as_deref().ok_or("text is required for type")?;
            *note = type_text(serial, text)?;
        }
        ActionKind::Key => {
            let key_str = req.key.as_deref().ok_or("key is required for key")?;
            let key = PhoneKey::parse(key_str)
                .ok_or_else(|| format!("unsupported phone key: {key_str}"))?;
            let code = android_keycode(key)
                .ok_or_else(|| format!("key {key_str} has no Android keycode"))?
                .to_string();
            run_adb_checked(serial, &["shell", "input", "keyevent", &code], CMD_TIMEOUT)?;
        }
        ActionKind::LaunchApp => {
            let app = req.app.as_deref().ok_or("app is required for launch_app")?;
            // `adb shell` hands its joined arguments to the phone's `sh`, so the
            // target is validated and quoted before it gets there.
            match android_launch_target(app)? {
                AndroidLaunch::Component(component) => {
                    let quoted = shell_arg(&component)?;
                    run_adb_checked(
                        serial,
                        &["shell", "am", "start", "-n", &quoted],
                        CMD_TIMEOUT,
                    )?;
                }
                AndroidLaunch::Package(package) => {
                    let quoted = shell_arg(&package)?;
                    run_adb_checked(
                        serial,
                        &[
                            "shell",
                            "monkey",
                            "-p",
                            &quoted,
                            "-c",
                            "android.intent.category.LAUNCHER",
                            "1",
                        ],
                        CMD_TIMEOUT,
                    )?;
                }
            }
        }
        ActionKind::OpenUrl => {
            let url = req.url.as_deref().ok_or("url is required for open_url")?;
            let quoted = shell_arg(url)?;
            run_adb_checked(
                serial,
                &[
                    "shell",
                    "am",
                    "start",
                    "-a",
                    "android.intent.action.VIEW",
                    "-d",
                    &quoted,
                ],
                CMD_TIMEOUT,
            )?;
        }
        ActionKind::ListApps => {
            let out = run_adb_checked(
                serial,
                &["shell", "pm", "list", "packages", "-3"],
                CMD_TIMEOUT,
            )?;
            let mut list: Vec<String> = String::from_utf8_lossy(&out)
                .lines()
                .filter_map(|l| l.trim().strip_prefix("package:").map(String::from))
                .collect();
            list.sort();
            *apps = Some(list);
        }
    }
    Ok(())
}

/// Check whether `cmd clipboard set` actually updated the clipboard.
///
/// Stock AOSP `ClipboardService` lacks `onShellCommand()`, so `cmd clipboard set`
/// writes `"No shell command implementation."` to stderr and still exits `0`.
/// Reject any error output across both stdout and stderr so we never fire
/// `KEYCODE_PASTE` against whatever stale secret/OTP was already on the clipboard.
fn clipboard_set_succeeded(success: bool, stdout: &[u8], stderr: &[u8]) -> bool {
    if !success {
        return false;
    }
    for stream in [stdout, stderr] {
        let lower = String::from_utf8_lossy(stream).to_ascii_lowercase();
        if lower.contains("no shell command implementation")
            || lower.contains("unknown command")
            || lower.contains("error")
            || lower.contains("exception")
            || lower.contains("can't find service")
            || lower.contains("cannot find service")
            || lower.contains("inaccessible or not found")
        {
            return false;
        }
    }
    true
}

fn type_text(serial: &str, text: &str) -> Result<Option<String>, String> {
    if let Some(chunks) = adb_ascii_chunks(text, ADB_ASCII_CHUNK_LEN) {
        // Send bounded bursts to avoid character drops on long `adb shell input text`
        // calls (midscene #2056).
        for (i, chunk) in chunks.iter().enumerate() {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(30));
            }
            run_adb_checked(serial, &["shell", "input", "text", chunk], CMD_TIMEOUT)?;
        }
        return Ok(None);
    }
    // Non-ASCII (e.g. Chinese), `%`, or multiline: check if ADBKeyboard is ALREADY
    // the active IME before broadcasting (never switch the user's IME, avoiding
    // Open-AutoGLM #429 where an interrupted session leaves the phone without a keyboard).
    match run_adb_checked(
        serial,
        &["shell", "settings", "get", "secure", "default_input_method"],
        Duration::from_secs(2),
    ) {
        Ok(ime)
            if String::from_utf8_lossy(&ime)
                .to_ascii_lowercase()
                .contains("adbkeyboard") =>
        {
            let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
            match run_adb_checked(
                serial,
                &[
                    "shell",
                    "am",
                    "broadcast",
                    "-a",
                    "ADB_INPUT_B64",
                    "--es",
                    "msg",
                    &encoded,
                ],
                CMD_TIMEOUT,
            ) {
                Ok(out) => {
                    let s = String::from_utf8_lossy(&out);
                    if s.contains("result=0") || s.contains("Broadcast completed") {
                        return Ok(None);
                    }
                    log::warn!(
                        "android {serial}: ADBKeyboard broadcast did not confirm completion ({:?}); falling back to cmd clipboard",
                        s.trim()
                    );
                }
                Err(err) => {
                    log::warn!(
                        "android {serial}: ADBKeyboard broadcast failed ({err}); falling back to cmd clipboard"
                    );
                }
            }
        }
        Ok(_) => {}
        Err(err) => {
            log::warn!(
                "android {serial}: failed to query active IME before non-ASCII type ({err}); falling back to cmd clipboard"
            );
        }
    }
    // Fallback: set clipboard via `cmd clipboard` (Android 13+) and send KEYCODE_PASTE (279).
    // Newlines and tabs stay literal inside single quotes; other control
    // characters (NUL, escape) are refused before they reach the phone's shell.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err("text has control characters the phone's shell cannot take".into());
    }
    let cmd = format!("cmd clipboard set '{}'", text.replace('\'', "'\\''"));
    match run_adb(&["-s", serial, "shell", &cmd], CMD_TIMEOUT) {
        Ok(out) if clipboard_set_succeeded(out.status.success(), &out.stdout, &out.stderr) => {
            log::warn!(
                "android {serial}: scrcpy unavailable for non-ASCII text; pasting via Android cmd clipboard"
            );
            run_adb_checked(serial, &["shell", "input", "keyevent", "279"], CMD_TIMEOUT)?;
            Ok(Some("Typed text via Android clipboard paste.".to_string()))
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let detail = if !stderr.is_empty() {
                stderr
            } else if !stdout.is_empty() {
                stdout
            } else {
                format!("exit {}", out.status)
            };
            log::warn!("android {serial}: cmd clipboard set failed ({detail})");
            Err(format!(
                "Android `input text` only supports ASCII without '%', and `cmd clipboard set` failed ({detail}); keep the Viewer open for scrcpy clipboard paste, install ADBKeyboard, or use Android 13+ clipboard support."
            ))
        }
        Err(err) => {
            log::warn!("android {serial}: cmd clipboard set failed to run: {err}");
            Err(format!(
                "Android `input text` only supports ASCII without '%', and `cmd clipboard set` failed ({err})."
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `settle`'s result, and whether it ran `adb`.
    fn settled(outcome: PerformOutcome) -> (Result<(), String>, bool) {
        let mut ran = false;
        let result = settle(outcome, "test-serial", || {
            ran = true;
            Ok(())
        });
        (result, ran)
    }

    #[test]
    fn adb_runs_an_action_the_phone_got_none_of() {
        assert_eq!(settled(PerformOutcome::Unavailable), (Ok(()), true));
        assert_eq!(
            settled(PerformOutcome::FailedBeforeSend("session ended".into())),
            (Ok(()), true)
        );
    }

    #[test]
    fn adb_failure_is_the_result_after_a_fallback() {
        let result = settle(
            PerformOutcome::FailedBeforeSend("session ended".into()),
            "test-serial",
            || Err("device offline".into()),
        );
        assert_eq!(result, Err("device offline".to_string()));
    }

    #[test]
    fn a_finished_action_skips_adb() {
        assert_eq!(settled(PerformOutcome::Done), (Ok(()), false));
    }

    #[test]
    fn adb_does_not_repeat_an_action_that_stopped_partway() {
        let (result, ran) = settled(PerformOutcome::PartialFailure("broken pipe".into()));
        assert!(!ran, "adb would repeat the part the phone already got");
        let message = result.expect_err("the caller must hear the action stopped");
        assert_eq!(
            message,
            "scrcpy input stopped partway through the action (broken pipe); check the phone screen before retrying"
        );
    }

    #[test]
    fn an_invalid_request_fails_without_adb() {
        assert_eq!(
            settled(PerformOutcome::Invalid(
                "coordinate is required for tap".into()
            )),
            (Err("coordinate is required for tap".to_string()), false)
        );
    }

    #[test]
    fn clipboard_cmd_rejects_unimplemented_stderr() {
        assert!(clipboard_set_succeeded(true, b"", b""));
        assert!(!clipboard_set_succeeded(false, b"", b""));
        assert!(!clipboard_set_succeeded(
            true,
            b"",
            b"No shell command implementation.\n"
        ));
        assert!(!clipboard_set_succeeded(
            true,
            b"No shell command implementation.\n",
            b""
        ));
        assert!(!clipboard_set_succeeded(
            true,
            b"",
            b"Unknown command: set\n"
        ));
        assert!(!clipboard_set_succeeded(
            true,
            b"Error: permission denied\n",
            b""
        ));
        assert!(!clipboard_set_succeeded(
            true,
            b"",
            b"cmd: Can't find service: clipboard\n"
        ));
    }

    #[test]
    fn parse_adb_devices_daemon_start_mixed() {
        // Without the `List of devices attached` header, daemon/mismatch lines must not parse.
        let no_header = "\
* daemon not running; starting now at tcp:5037
adb server version (40) doesn't match this client (41); killing...
* daemon started successfully
";
        assert!(parse_adb_devices(no_header).is_empty());

        let mixed = "\
* daemon not running; starting now at tcp:5037
* daemon started successfully
List of devices attached
* daemon notice after header
adb server version (40) doesn't match this client (41); killing...
0123456789abcdef       device usb:2-1 product:MyProduct model:Pixel_9_Pro device:caiman transport_id:1
192.168.1.2:5555       offline transport_id:2
";
        assert_eq!(
            parse_adb_devices(mixed),
            vec![
                AdbDevice {
                    serial: "0123456789abcdef".into(),
                    state: AdbDeviceState::Device,
                    model: Some("Pixel 9 Pro".into()),
                    device: Some("caiman".into()),
                },
                AdbDevice {
                    serial: "192.168.1.2:5555".into(),
                    state: AdbDeviceState::Offline,
                    model: None,
                    device: None,
                },
            ]
        );
    }

    #[test]
    fn parse_adb_devices_serial_with_spaces() {
        let out = "\
List of devices attached
adb-0123456789abcdef-123456 (2)._adb-tls-connect._tcp device product:dm1q model:SM_S911U1 device:dm1q transport_id:4
adb-0123456789abcdef-123456 (3)._adb-tls-connect._tcp unauthorized
";
        assert_eq!(
            parse_adb_devices(out),
            vec![
                AdbDevice {
                    serial: "adb-0123456789abcdef-123456 (2)._adb-tls-connect._tcp".into(),
                    state: AdbDeviceState::Device,
                    model: Some("SM S911U1".into()),
                    device: Some("dm1q".into()),
                },
                AdbDevice {
                    serial: "adb-0123456789abcdef-123456 (3)._adb-tls-connect._tcp".into(),
                    state: AdbDeviceState::Unauthorized,
                    model: None,
                    device: None,
                },
            ]
        );
    }

    #[test]
    fn parse_adb_devices_authorizing_and_recovery() {
        use agent_screen_model::phone::{AndroidSetupKind, classify_android_setup};

        let out = "\
List of devices attached
SER1       authorizing usb:1-1 transport_id:1
SER2       recovery usb:1-2 product:p model:Pixel_8 device:shiba transport_id:2
SER3       sideload usb:1-3 transport_id:3
SER4       bootloader usb:1-4 transport_id:4
SER5       no permissions (missing udev rules) usb:1-5 transport_id:5
";
        let parsed = parse_adb_devices(out);
        assert_eq!(parsed.len(), 5);
        assert_eq!(parsed[0].state, AdbDeviceState::Unauthorized);
        assert_eq!(
            classify_android_setup(status_note_for_state(&parsed[0].state).as_deref()),
            AndroidSetupKind::Unauthorized
        );
        assert_eq!(parsed[1].state, AdbDeviceState::Recovery);
        assert_eq!(parsed[1].model.as_deref(), Some("Pixel 8"));
        assert_eq!(parsed[2].state, AdbDeviceState::Sideload);
        assert_eq!(parsed[3].state, AdbDeviceState::Bootloader);
        assert_eq!(parsed[4].state, AdbDeviceState::NoPermissions);
    }

    #[test]
    fn classify_adb_connect_output() {
        // Positive matches succeed (including after daemon startup notices).
        assert!(
            super::classify_adb_connect_output(true, b"connected to 10.0.0.2:5555\n", b"").is_ok()
        );
        assert!(
            super::classify_adb_connect_output(true, b"already connected to 10.0.0.2:5555\n", b"")
                .is_ok()
        );
        assert!(
            super::classify_adb_connect_output(
                true,
                b"* daemon started successfully\nconnected to 10.0.0.2:5555\n",
                b""
            )
            .is_ok()
        );

        // Exit-0 failure strings must return Err.
        let bad_cases: &[&[u8]] = &[
            b"unable to connect to 10.0.0.2:5555: Connection refused\n",
            b"failed to connect to '10.0.0.2:5555': Operation timed out\n",
            b"failed to resolve host 'bad.host': nodename nor servname provided\n",
            b"cannot connect to 10.0.0.2:5555: Connection refused\n",
            b"",
        ];
        for bad in bad_cases {
            assert!(
                super::classify_adb_connect_output(true, bad, b"").is_err(),
                "expected error for {:?}",
                String::from_utf8_lossy(bad)
            );
        }

        // Leading '-' flag injection and empty/whitespace args are rejected.
        assert!(validate_wireless_arg("address", "-H").is_err());
        assert!(validate_wireless_arg("address", " --help").is_err());
        assert!(validate_wireless_arg("address", "").is_err());
        assert!(validate_wireless_arg("address", "10.0.0.2:5555 extra").is_err());
        assert_eq!(
            validate_wireless_arg("address", " 10.0.0.2:5555 ").unwrap(),
            "10.0.0.2:5555"
        );
    }

    #[cfg(unix)]
    #[test]
    fn adb_candidate_skips_non_executable_and_checks_android_home() {
        use std::os::unix::fs::PermissionsExt;

        let root =
            std::env::temp_dir().join(format!("agent-screen-adb-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let path_dir = root.join("bin");
        let sdk_home = root.join("sdk-home");
        let sdk_root = root.join("sdk-root");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(sdk_home.join("platform-tools")).unwrap();
        std::fs::create_dir_all(sdk_root.join("platform-tools")).unwrap();

        let non_exec = path_dir.join("adb");
        std::fs::write(&non_exec, b"not executable").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();

        let home_adb = sdk_home.join("platform-tools/adb");
        std::fs::write(&home_adb, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&home_adb, std::fs::Permissions::from_mode(0o755)).unwrap();

        let root_adb = sdk_root.join("platform-tools/adb");
        std::fs::write(&root_adb, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&root_adb, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Skips non-executable PATH entry and resolves ANDROID_HOME.
        let found = find_system_adb_in(
            Some(path_dir.as_os_str()),
            Some(sdk_home.as_os_str()),
            Some(sdk_root.as_os_str()),
            None,
            &[],
        );
        assert_eq!(found, Some(home_adb));

        // Falls back to ANDROID_SDK_ROOT when ANDROID_HOME is absent.
        let found_root = find_system_adb_in(
            Some(path_dir.as_os_str()),
            None,
            Some(sdk_root.as_os_str()),
            None,
            &[],
        );
        assert_eq!(found_root, Some(root_adb));

        // When no system candidate is executable, select_adb_candidate falls back to Bundled.
        let none_system = find_system_adb_in(Some(path_dir.as_os_str()), None, None, None, &[]);
        assert_eq!(none_system, None);
        let bundled = PathBuf::from("/Applications/Agent Screen.app/Contents/MacOS/adb");
        let candidates = [
            (AdbSource::Env, None),
            (AdbSource::System, none_system),
            (AdbSource::Bundled, Some(bundled.clone())),
        ];
        assert_eq!(
            select_adb_candidate(&candidates),
            Some((AdbSource::Bundled, &bundled))
        );

        // check_executable_file reports specific failure reasons for diagnostics.
        assert_eq!(
            check_executable_file(&root.join("missing-adb")).unwrap_err(),
            "not found"
        );
        assert!(
            check_executable_file(&non_exec)
                .unwrap_err()
                .contains("not executable")
        );
        assert_eq!(
            check_executable_file(&path_dir).unwrap_err(),
            "not a regular file"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
