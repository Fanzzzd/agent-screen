//! Live Android streams through scrcpy-server, as the official client
//! runs it (`app/src/server.c`): the server, pushed to the phone, streams
//! H.264 over an `adb forward` tunnel and takes touches, keys, scrolls and
//! text on a second socket. VideoToolbox decodes the stream on the GPU into
//! the same IOSurface-backed 420f buffers `SCStream` gives, at up to 60 FPS,
//! and input lands in a few milliseconds instead of an `adb shell input`
//! process per event.

//!
//! `control` owns the input socket and the `Wire` the gestures write on,
//! `gesture` turns a `PhoneAction` or Viewer input into control messages,
//! `session` starts and stops the server, and `video` decodes its stream.

mod control;
mod gesture;
mod session;
#[cfg(test)]
mod tests;
mod video;

use crate::phone::WarnThrottle;
use agent_screen_model::phone::is_app_bundle_exe_path;
use agent_screen_model::scrcpy as proto;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

pub(crate) use control::is_live;
pub(crate) use gesture::{PerformOutcome, dispatch_direct, perform};
pub(crate) use session::Session;

/// Where the server lives on the phone while a session runs.
const DEVICE_JAR: &str = "/data/local/tmp/agent-screen-scrcpy-server.jar";
/// The stream's longest side, as the polling path's frames had it.
const MAX_SIZE: u32 = 1080;
const BIT_RATE: u32 = 8_000_000;
/// How long `app_process` may take to boot and listen (including high-latency links).
const CONNECT_DEADLINE: Duration = Duration::from_secs(10);
/// A packet larger than this is a broken stream, not a frame.
const MAX_PACKET: u32 = 16 * 1024 * 1024;
/// Touch moves of a swipe, one per 60 Hz frame.
const SWIPE_STEP_MS: u64 = 16;
/// Bound every control socket write so a wedged peer never hangs input or teardown.
const CONTROL_WRITE_TIMEOUT: Duration = Duration::from_millis(500);
/// Wait ceiling for `ACK_CLIPBOARD` after sending `SET_CLIPBOARD(paste = true)`.
const CLIPBOARD_ACK_TIMEOUT: Duration = Duration::from_secs(2);
/// Inter-chunk settle delay after `ACK_CLIPBOARD` so Android's async
/// `KEYCODE_PASTE` finishes before the next chunk overwrites the clipboard.
const CLIPBOARD_CHUNK_SETTLE: Duration = Duration::from_millis(80);
/// Distinct finger pointer IDs so concurrent direct Viewer touches and sleeping
/// agent gestures never collide in `scrcpy-server`'s `PointersState`.
const POINTER_ID_AGENT_FINGER: u64 = proto::POINTER_ID_GENERIC_FINGER;
const POINTER_ID_DIRECT_FINGER: u64 = proto::POINTER_ID_VIRTUAL_FINGER;
/// Consecutive H.264 setup/decode failures before ending the session so the
/// supervisor falls back to screenshot polling and retries cleanly.
const MAX_DECODE_ERRORS: u32 = 15;

fn warn_throttle() -> &'static WarnThrottle {
    static THROTTLE: OnceLock<WarnThrottle> = OnceLock::new();
    THROTTLE.get_or_init(|| WarnThrottle::new(Duration::from_secs(30)))
}

/// The server file, from `AGENTSCREEN_SCRCPY_SERVER`, the app bundle's
/// resources, or the workspace's `target/` for bare `cargo run`.
fn server_path() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("AGENTSCREEN_SCRCPY_SERVER").filter(|s| !s.is_empty()) {
        let p = PathBuf::from(raw);
        if p.is_file() {
            warn_throttle().clear("scrcpy-env-path");
            return Some(p);
        }
        warn_throttle().warn(
            "scrcpy-env-path",
            &format!(
                "scrcpy: AGENTSCREEN_SCRCPY_SERVER={} does not exist; falling back to bundled server",
                p.display()
            ),
        );
    }
    let in_bundle = objc2_foundation::NSBundle::mainBundle()
        .executablePath()
        .is_some_and(|e| is_app_bundle_exe_path(&e.to_string()));
    if let Some(dir) = objc2_foundation::NSBundle::mainBundle().resourcePath() {
        let p = PathBuf::from(dir.to_string()).join("scrcpy-server");
        if p.is_file() {
            warn_throttle().clear("scrcpy-bundled-path");
            return Some(p);
        }
        if in_bundle {
            warn_throttle().warn(
                "scrcpy-bundled-path",
                &format!(
                    "scrcpy: bundled scrcpy-server missing at {}; falling back to dev target",
                    p.display()
                ),
            );
        }
    }
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../target/scrcpy-v{}/scrcpy-server",
        proto::SERVER_VERSION
    ));
    dev.is_file().then_some(dev)
}
