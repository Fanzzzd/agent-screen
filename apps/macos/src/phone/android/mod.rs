//! Android phone backend via ADB (USB, wireless TCP/IP, and Android Emulators).
//!
//! `adb_path` finds the `adb` binary, `adb_exec` runs it, `devices` lists
//! phones, `capture` reads the screen and UI tree, `actions` turns a
//! `PhoneAction` into `adb shell` commands, and `driver` ties them together
//! behind `PhoneDriver`.

mod actions;
mod adb_exec;
mod adb_path;
mod capture;
mod devices;
mod driver;

use super::WarnThrottle;
use std::sync::OnceLock;
use std::time::Duration;

pub(crate) use adb_exec::{
    connect_wireless, disconnect_wireless, restart_server, run_adb_checked as adb,
};
pub(crate) use adb_path::{adb_path, check_executable_file, is_executable_file};
pub(crate) use capture::capture_pixel_buffer;
pub(crate) use devices::discover;
#[cfg(test)]
pub(crate) use devices::probe_size;
pub(crate) use driver::AndroidDriver;

/// What tells the device `serial`, reached over the connection `transport`,
/// from another one that later answers at that serial. Emulators share serials and reuse ports, so theirs is the
/// name of the virtual device.
fn identity(serial: &str, transport: &str) -> Option<String> {
    if serial.starts_with("emulator-") {
        return property(transport, "ro.boot.qemu.avd_name")
            .or_else(|| property(transport, "ro.kernel.qemu.avd_name"))
            .map(|name| format!("avd:{name}"));
    }
    hardware_serial(transport)
}

fn property(transport: &str, name: &str) -> Option<String> {
    let out = adb_exec::run_adb(
        &["-t", transport, "shell", "getprop", name],
        Duration::from_secs(2),
    )
    .ok()
    .filter(|out| out.status.success())?;
    let value = std::str::from_utf8(&out.stdout).ok()?.trim();
    (!value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')))
    .then(|| value.to_owned())
}

fn hardware_serial(transport: &str) -> Option<String> {
    let value = property(transport, "ro.serialno")?;
    (value.len() >= 4
        && !matches!(
            value.to_ascii_lowercase().as_str(),
            "unknown" | "none" | "null" | "0123456789abcdef" | "1234567890"
        )
        && !value.bytes().all(|b| b == b'0'))
    .then_some(value)
}

const CMD_TIMEOUT: Duration = Duration::from_secs(12);
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(10);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(8);
const ADB_ASCII_CHUNK_LEN: usize = 48;

fn warn_throttle() -> &'static WarnThrottle {
    static THROTTLE: OnceLock<WarnThrottle> = OnceLock::new();
    THROTTLE.get_or_init(|| WarnThrottle::new(Duration::from_secs(30)))
}
