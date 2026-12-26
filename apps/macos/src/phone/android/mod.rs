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

const CMD_TIMEOUT: Duration = Duration::from_secs(12);
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(10);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(8);
const ADB_ASCII_CHUNK_LEN: usize = 48;

fn warn_throttle() -> &'static WarnThrottle {
    static THROTTLE: OnceLock<WarnThrottle> = OnceLock::new();
    THROTTLE.get_or_init(|| WarnThrottle::new(Duration::from_secs(30)))
}
