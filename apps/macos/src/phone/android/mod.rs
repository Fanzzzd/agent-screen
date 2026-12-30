//! Android phone backend via ADB (USB, wireless TCP/IP, and Android Emulators).
//!
//! `adb_path` finds the `adb` binary, `adb_exec` runs it, `devices` lists
//! phones, `capture` reads the screen and UI tree, `actions` turns a
//! `PhoneAction` into `adb shell` commands, and `driver` ties them together
//! behind `PhoneDriver`.

mod actions;
mod adb_daemon;
mod adb_exec;
mod adb_path;
mod adb_peer;
mod capture;
mod devices;
mod driver;

use super::WarnThrottle;
use std::sync::OnceLock;
use std::time::Duration;

pub(crate) use adb_daemon::{
    AdbDaemonLease, is_epoch_live as is_adb_epoch_live, lease_for_epoch as adb_daemon_lease,
    poll_anchor_liveness as poll_adb_daemon_liveness,
};
#[cfg(test)]
pub(crate) use adb_exec::run_adb_checked as adb;
pub(crate) use adb_exec::{
    connect_wireless, disconnect_wireless, restart_server,
    run_adb_transport_checked as adb_transport,
};
pub(crate) use adb_path::{adb_path, check_executable_file, is_executable_file};
pub(crate) use capture::capture_pixel_buffer;
pub(crate) use devices::discover;
#[cfg(test)]
pub(crate) use devices::probe_size;
pub(crate) use driver::{
    AndroidDriver, capture_at_generation, live_input_at_generation, perform_at_generation,
    ui_tree_at_generation,
};

/// What tells the device `serial`, reached over the connection `transport`,
/// from another one that later answers at that serial. Emulators share serials
/// and reuse ports, so theirs is the name of the virtual device. Some makers
/// ship every device with one serial; such a device is known by the ID Linux
/// makes at each start, until it restarts.
fn identity(serial: &str, transport: &str, adb_epoch: u64) -> Option<String> {
    if serial.starts_with("emulator-") {
        return ["ro.boot.qemu.avd_name", "ro.kernel.qemu.avd_name"]
            .into_iter()
            .filter_map(|name| property(transport, adb_epoch, name))
            .find(|name| is_plain(name))
            .map(|name| format!("avd:{name}"));
    }
    let value = property(transport, adb_epoch, "ro.serialno")?;
    if is_unique(&value) {
        return Some(value);
    }
    read(
        transport,
        adb_epoch,
        &["cat", "/proc/sys/kernel/random/boot_id"],
    )
    .filter(|id| is_unique(id))
    .map(|id| format!("boot:{id}"))
}

fn property(transport: &str, adb_epoch: u64, name: &str) -> Option<String> {
    read(transport, adb_epoch, &["getprop", name])
}

fn read(transport: &str, adb_epoch: u64, command: &[&str]) -> Option<String> {
    let args = [&["shell"], command].concat();
    let out = adb_exec::run_adb_transport(transport, adb_epoch, &args, Duration::from_secs(2))
        .ok()
        .filter(|out| out.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn is_plain(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Whether `value` can be one device's hardware serial.
fn is_unique(value: &str) -> bool {
    is_plain(value)
        && value.len() >= 4
        && !matches!(
            value.to_ascii_lowercase().as_str(),
            "unknown" | "none" | "null" | "0123456789abcdef" | "1234567890"
        )
        && !value.bytes().all(|b| b == b'0')
}

const CMD_TIMEOUT: Duration = Duration::from_secs(12);
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(10);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(8);
const ADB_ASCII_CHUNK_LEN: usize = 48;

fn warn_throttle() -> &'static WarnThrottle {
    static THROTTLE: OnceLock<WarnThrottle> = OnceLock::new();
    THROTTLE.get_or_init(|| WarnThrottle::new(Duration::from_secs(30)))
}
