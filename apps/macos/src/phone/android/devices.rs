//! Listing phones from `adb devices -l` and probing their screen size and version.

use super::adb_daemon::{self, AdbDaemonLease};
#[cfg(test)]
use super::adb_exec::run_adb_checked;
use super::adb_exec::{run_adb, run_adb_transport_checked, run_adb_with_lease};
use super::{DISCOVER_TIMEOUT, warn_throttle};
use agent_screen_model::phone::{PhoneInfo, PhonePlatform, android_id};
use std::collections::BTreeMap;
use std::time::Duration;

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
    transport_id: Option<String>,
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
    let mut transport_id = None;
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
        } else if key == "transport_id" && transport_id.is_none() {
            transport_id = Some(val.to_string());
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
                    transport_id,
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
        transport_id,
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

/// The devices `adb` can tell apart. It takes commands by serial, and some
/// makers ship every device with the same one.
fn distinct(devices: Vec<AdbDevice>) -> Vec<AdbDevice> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for dev in &devices {
        *seen.entry(dev.serial.clone()).or_default() += 1;
    }
    for (serial, count) in seen.iter().filter(|(_, count)| **count > 1) {
        warn_throttle().warn(
            &format!("adb-same-serial:{serial}"),
            &format!("android: {count} devices share the serial {serial}; none is offered"),
        );
    }
    devices
        .into_iter()
        .filter(|dev| seen[&dev.serial] == 1)
        .collect()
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

fn attach_or_start_daemon() -> Result<AdbDaemonLease, String> {
    if let Some(lease) = adb_daemon::try_reuse_live()? {
        return Ok(lease);
    }
    let lifecycle = adb_daemon::lock_daemon_lifecycle();
    if let Ok(lease) = adb_daemon::acquire_or_attach_locked(&lifecycle) {
        return Ok(lease);
    }
    let start = run_adb(&["start-server"], DISCOVER_TIMEOUT)?;
    if !start.status.success() {
        let stderr = String::from_utf8_lossy(&start.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&start.stdout).trim().to_owned();
        let detail = if stderr.is_empty() { stdout } else { stderr };
        return Err(if detail.is_empty() {
            format!("adb start-server exited {}", start.status)
        } else {
            format!("adb start-server failed: {detail}")
        });
    }
    adb_daemon::acquire_or_attach_locked(&lifecycle)
}

fn list_adb_devices(lease: &AdbDaemonLease) -> Option<String> {
    let out = match run_adb_with_lease(lease, &["devices", "-l"], DISCOVER_TIMEOUT) {
        Ok(out) => out,
        Err(err) => {
            warn_throttle().warn(
                "adb-discover",
                &format!("android: adb devices -l failed: {err}"),
            );
            return None;
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if stderr.is_empty() { stdout } else { stderr };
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
        return None;
    }
    warn_throttle().clear("adb-discover");
    if !lease.is_valid() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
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
    Some(text)
}

fn inspect_device(
    dev: AdbDevice,
    lease: &AdbDaemonLease,
    scanned_identities: &mut BTreeMap<String, String>,
    scanned_transports: &mut BTreeMap<String, (String, u64)>,
) -> PhoneInfo {
    let adb_epoch = lease.adb_epoch();
    let is_physical = !dev.serial.starts_with("emulator-");
    let available = dev.state == AdbDeviceState::Device;
    let status_note = status_note_for_state(&dev.state);
    let verified_transport = dev
        .transport_id
        .as_deref()
        .filter(|_| available)
        .and_then(|id| super::identity(&dev.serial, id, adb_epoch).map(|key| (id, key)));
    if let Some((tid, key)) = verified_transport
        && lease.is_valid()
    {
        scanned_identities.insert(dev.serial.clone(), key);
        scanned_transports.insert(dev.serial.clone(), (tid.to_owned(), adb_epoch));
    }
    let name = dev.model.or(dev.device).unwrap_or_else(|| {
        if is_physical {
            format!("Android ({})", dev.serial)
        } else {
            format!("Android Emulator ({})", dev.serial)
        }
    });
    // Leave unknown dimensions as `(0, 0)` so `Phones::sync` preserves any
    // previously known resolution instead of clobbering 1440p/tablets.
    let (screen_size, os_version) = if let Some(tid) = dev
        .transport_id
        .as_deref()
        .filter(|_| available && scanned_identities.contains_key(&dev.serial))
    {
        (
            probe_size_transport(tid, adb_epoch, &dev.serial).unwrap_or((0, 0)),
            probe_version_transport(tid, adb_epoch, &dev.serial),
        )
    } else {
        ((0, 0), None)
    };
    PhoneInfo {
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
    }
}

/// Discover all connected Android devices and running emulators. `identities`
/// gets what tells each one from others, by serial, and `transports` gets the
/// verified ADB `transport_id` that answered that identity query: a transport
/// ID ends with its connection, while serials are reused.
pub(crate) fn discover(
    scan: &crate::phone::hub::Scan,
    identities: &mut BTreeMap<String, String>,
    transports: &mut BTreeMap<String, (String, u64)>,
) -> Vec<PhoneInfo> {
    let lease = match attach_or_start_daemon() {
        Ok(lease) => lease,
        Err(err) => {
            warn_throttle().warn("adb-discover", &format!("android: {err}"));
            identities.clear();
            transports.clear();
            return Vec::new();
        }
    };
    let Some(text) = list_adb_devices(&lease) else {
        if !lease.is_valid() {
            identities.clear();
            transports.clear();
        }
        return Vec::new();
    };
    let adb_epoch = lease.adb_epoch();
    let mut phones = Vec::new();
    let mut scanned_identities = BTreeMap::new();
    let mut scanned_transports = BTreeMap::new();
    let mut seen_serials = Vec::new();
    for dev in distinct(parse_adb_devices(&text)) {
        if !scan.android(&android_id(&dev.serial)) {
            continue;
        }
        if !lease.is_valid() {
            identities.clear();
            transports.clear();
            return Vec::new();
        }
        seen_serials.push(dev.serial.clone());
        phones.push(inspect_device(
            dev,
            &lease,
            &mut scanned_identities,
            &mut scanned_transports,
        ));
    }
    if !lease.is_valid() {
        identities.clear();
        transports.clear();
        return Vec::new();
    }
    transports.retain(|_, (_, epoch)| *epoch == adb_epoch);
    identities.retain(|serial, _| transports.contains_key(serial));
    for serial in &seen_serials {
        identities.remove(serial);
        transports.remove(serial);
    }
    identities.extend(scanned_identities);
    transports.extend(scanned_transports);
    phones
}

pub(super) fn parse_wm_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let text = String::from_utf8_lossy(bytes);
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
    found
}

fn probe_size_transport(transport_id: &str, adb_epoch: u64, serial: &str) -> Option<(u32, u32)> {
    let key = format!("probe-size:{serial}");
    let bytes = match run_adb_transport_checked(
        transport_id,
        adb_epoch,
        &["shell", "wm", "size"],
        Duration::from_secs(3),
    ) {
        Ok(b) => b,
        Err(err) => {
            warn_throttle().warn(
                &key,
                &format!("android {serial}: shell wm size failed: {err}"),
            );
            return None;
        }
    };
    let found = parse_wm_size(&bytes);
    if found.is_none() {
        warn_throttle().warn(
            &key,
            &format!(
                "android {serial}: could not parse screen size from wm size output: {:?}",
                String::from_utf8_lossy(&bytes).trim()
            ),
        );
    } else {
        warn_throttle().clear(&key);
    }
    found
}

#[cfg(test)]
pub(crate) fn probe_size(serial: &str) -> Option<(u32, u32)> {
    let bytes = run_adb_checked(serial, &["shell", "wm", "size"], Duration::from_secs(3)).ok()?;
    parse_wm_size(&bytes)
}

fn probe_version_transport(transport_id: &str, adb_epoch: u64, serial: &str) -> Option<String> {
    let key = format!("probe-version:{serial}");
    let bytes = match run_adb_transport_checked(
        transport_id,
        adb_epoch,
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

#[cfg(test)]
mod tests {
    use super::*;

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
                    transport_id: Some("1".into()),
                },
                AdbDevice {
                    serial: "192.168.1.2:5555".into(),
                    state: AdbDeviceState::Offline,
                    model: None,
                    device: None,
                    transport_id: Some("2".into()),
                },
            ]
        );
    }

    #[test]
    fn devices_with_one_serial_are_not_offered() {
        let listed = parse_adb_devices(
            "List of devices attached
0123456789ABCDEF device usb:1-1 model:First transport_id:1
SER2 device usb:1-2 model:Other transport_id:2
0123456789ABCDEF device usb:1-3 model:Second transport_id:3
",
        );
        assert_eq!(listed.len(), 3);
        let serials: Vec<_> = distinct(listed).into_iter().map(|d| d.serial).collect();
        assert_eq!(serials, ["SER2"]);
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
                    transport_id: Some("4".into()),
                },
                AdbDevice {
                    serial: "adb-0123456789abcdef-123456 (3)._adb-tls-connect._tcp".into(),
                    state: AdbDeviceState::Unauthorized,
                    model: None,
                    device: None,
                    transport_id: None,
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
}
