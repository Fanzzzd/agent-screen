//! Connected phone control subsystem: discovers and drives Android (ADB),
//! iPhone USB (WebDriverAgent / CoreDevice), macOS iPhone Mirroring, and iOS
//! Simulators through the [`hub`] route-dispatch facade.

pub mod android;
pub(crate) mod driver;
pub(crate) mod exec;
pub mod frame;
pub(crate) mod hub;
pub(crate) mod ios_capture;
pub(crate) mod ios_cd;
pub mod ios_mirroring;
pub mod ios_sim;
pub mod ios_usb;
pub mod remote;
pub(crate) mod runtime;
pub mod scrcpy;
pub(crate) mod setup;
pub mod stream;
pub(crate) mod synthetic;
pub(crate) mod viewer_input;
pub mod wda;
pub mod window_input;
pub(crate) mod xcode;

pub use exec::run_cmd_with_timeout;
pub use hub::{
    caps, debug_state, disconnected, discover_all, mirroring_installed, open_iphone_mirroring,
    reap_leftovers, released, restart_adb, shutdown,
};
pub(crate) use hub::{on_surface_opened, run_setup, setup};
pub use remote as endpoints;
pub(crate) use synthetic::is_test_phone;
pub use synthetic::{register_test_phone, remove_test_phone, test_phone_record};
pub use viewer_input::{
    enqueue_viewer_drag, enqueue_viewer_job, enqueue_viewer_scroll, enqueue_viewer_type,
    release_direct_press,
};

use agent_screen_model::phone::{PhoneInfo, ScrollDirection};
use agent_screen_model::phone_tree::PhoneTree;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Rate-limits repeated warning messages by logical key while logging every
/// first occurrence and every message change immediately.
pub(super) struct WarnThrottle {
    entries: Mutex<HashMap<String, (String, Instant)>>,
    interval: Duration,
}

impl WarnThrottle {
    pub(super) fn new(interval: Duration) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            interval,
        }
    }

    /// Returns `true` when `msg` should be emitted for `key` at `now`.
    fn should_emit_at(&self, key: &str, msg: &str, now: Instant) -> bool {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((prev_msg, last_at)) = guard.get(key)
            && prev_msg == msg
            && now.saturating_duration_since(*last_at) < self.interval
        {
            return false;
        }
        guard.insert(key.to_string(), (msg.to_string(), now));
        true
    }

    pub(super) fn warn(&self, key: &str, msg: &str) {
        if self.should_emit_at(key, msg, Instant::now()) {
            log::warn!("{msg}");
        }
    }

    pub(super) fn clear(&self, key: &str) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }
}

#[derive(Clone, Debug)]
pub struct PhoneShot {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    Tap,
    DoubleTap,
    LongPress,
    Swipe,
    Scroll,
    Type,
    Key,
    LaunchApp,
    OpenUrl,
    ListApps,
}

#[derive(Clone, Debug)]
pub struct ActionRequest {
    pub kind: ActionKind,
    pub coordinate: Option<(f64, f64)>,
    pub start_coordinate: Option<(f64, f64)>,
    pub duration_ms: Option<u64>,
    pub scroll_direction: Option<ScrollDirection>,
    pub scroll_amount: Option<u32>,
    pub text: Option<String>,
    pub key: Option<String>,
    pub app: Option<String>,
    pub url: Option<String>,
    pub screenshot: bool,
}

#[derive(Clone, Debug)]
pub struct ActionOutput {
    pub note: Option<String>,
    pub apps: Option<Vec<String>>,
    pub shot: Option<PhoneShot>,
}

/// Real-time direct pointer/scroll event forwarded from the Phone Viewer to
/// drivers that support live pointer or wheel streaming ([`takes_direct`]).
#[derive(Clone, Copy, Debug)]
pub enum DirectInput {
    PointerDown {
        x: f64,
        y: f64,
        click_count: i64,
    },
    PointerDrag {
        x: f64,
        y: f64,
    },
    PointerUp {
        x: f64,
        y: f64,
        click_count: i64,
    },
    Scroll {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        phase: window_input::ScrollPhase,
    },
}

/// Capture a PNG screenshot from `info`. Blocking: call off the main thread.
pub fn capture(info: &PhoneInfo) -> Result<PhoneShot, String> {
    hub::capture(info).map_err(Into::into)
}

/// Read the UI accessibility hierarchy of `info`. Blocking: call off the main thread.
pub fn ui_tree(info: &PhoneInfo) -> Result<PhoneTree, String> {
    hub::ui_tree(info).map_err(Into::into)
}

/// Perform an action on `info`. Blocking: call off the main thread.
pub fn perform(info: &PhoneInfo, req: &ActionRequest) -> Result<ActionOutput, String> {
    hub::perform(info, req).map_err(Into::into)
}

/// Forward a real-time pointer/scroll event to `info`'s live input seam.
pub fn dispatch_direct(info: &PhoneInfo, input: DirectInput) -> Result<(), String> {
    hub::live_input(info, input).map_err(Into::into)
}

/// Whether Peek, the Viewer or the Help Card shows phone `id`, which
/// keeps its stream and connections alive after its Agent Session ends.
/// Main thread only.
pub fn shown(id: &str, cx: &gpui::App) -> bool {
    stream::global().is_some_and(|s| s.read(cx).wanted(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warn_throttle_emits_first_change_and_after_interval_and_resets_on_clear() {
        let throttle = WarnThrottle::new(Duration::from_secs(30));
        let t0 = Instant::now();
        assert!(throttle.should_emit_at("k", "err A", t0));
        assert!(!throttle.should_emit_at("k", "err A", t0 + Duration::from_secs(10)));
        // Message change emits immediately.
        assert!(throttle.should_emit_at("k", "err B", t0 + Duration::from_secs(11)));
        assert!(!throttle.should_emit_at("k", "err B", t0 + Duration::from_secs(40)));
        // Interval elapsed emits again.
        assert!(throttle.should_emit_at("k", "err B", t0 + Duration::from_secs(41)));
        // Clearing resets suppression immediately.
        throttle.clear("k");
        assert!(throttle.should_emit_at("k", "err B", t0 + Duration::from_secs(42)));
    }
}
