//! Connected phone control subsystem: discovers and drives Android (ADB),
//! iPhone USB (WebDriverAgent / `CoreDevice`), macOS iPhone Mirroring, and iOS
//! Simulators through the [`hub`] route-dispatch facade.

mod attachment;
pub(crate) use attachment::{FirstShotError, RouteCheck, capture_for_attach};
pub(crate) mod android;
pub(crate) mod driver;
pub(crate) mod exec;
pub(crate) mod frame;
pub(crate) mod hub;
pub(crate) mod ios_capture;
pub(crate) mod ios_cd;
pub(crate) mod ios_mirroring;
pub(crate) mod ios_sim;
pub(crate) mod ios_usb;
pub(crate) mod remote;
pub(crate) mod runtime;
pub(crate) mod scrcpy;
pub(crate) mod setup;
pub(crate) mod stream;
pub(crate) mod synthetic;
pub(crate) mod viewer_input;
mod warn;
pub(crate) mod wda;
pub(crate) mod window;
pub(crate) mod xcode;

pub(crate) use exec::run_cmd_with_timeout;
pub(crate) use hub::{
    caps, debug_state, disconnected, discover_all, mirroring_installed, open_iphone_mirroring,
    reap_leftovers, released, restart_adb, shutdown,
};
pub(crate) use hub::{media_busy, secure_overlay};
pub(crate) use hub::{on_surface_opened, run_setup, setup};
pub(crate) use ios_mirroring::WINDOW_CLOSED as MIRRORING_WINDOW_CLOSED;
pub(crate) use remote as endpoints;
pub(crate) use synthetic::is_test_phone;
pub(crate) use synthetic::{register_test_phone, remove_test_phone, test_phone_record};
pub(crate) use viewer_input::{
    enqueue_viewer_drag, enqueue_viewer_job, enqueue_viewer_scroll, enqueue_viewer_type,
};
pub(crate) use warn::WarnThrottle;
pub(crate) use window::{as_user, release_direct_press};

use agent_screen_model::phone::PhoneInfo;
pub(crate) use agent_screen_model::phone_action::{PhoneAction, Scroll};
use agent_screen_model::phone_tree::PhoneTree;

#[derive(Clone, Debug)]
pub(crate) struct PhoneShot {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct ActionOutput {
    pub note: Option<String>,
    pub apps: Option<Vec<String>>,
    pub shot: Option<PhoneShot>,
}

/// Real-time direct pointer/scroll event forwarded from the Phone Viewer to
/// drivers that support live pointer or wheel streaming ([`takes_direct`]).
#[derive(Clone, Copy, Debug)]
pub(crate) enum DirectInput {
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
        phase: ScrollPhase,
    },
}

/// Phase of a continuous trackpad scroll gesture, matching `AppKit` /
/// `CoreGraphics` `CGScrollPhase`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScrollPhase {
    None = 0,
    Began = 1,
    Changed = 2,
    Ended = 4,
}

/// Capture a PNG screenshot from `info`. Blocking: call off the main thread.
pub(crate) fn capture(info: &PhoneInfo) -> Result<PhoneShot, String> {
    hub::capture(info).map_err(Into::into)
}

/// Read the UI accessibility hierarchy of `info`. Blocking: call off the main thread.
pub(crate) fn ui_tree(info: &PhoneInfo) -> Result<PhoneTree, String> {
    hub::ui_tree(info).map_err(Into::into)
}

/// Perform an action on `info`. Blocking: call off the main thread.
pub(crate) fn perform(
    info: &PhoneInfo,
    action: &PhoneAction,
    screenshot: bool,
) -> Result<ActionOutput, String> {
    hub::perform(info, action, screenshot).map_err(Into::into)
}

/// Forward a real-time pointer/scroll event to `info`'s live input seam.
pub(crate) fn dispatch_direct(info: &PhoneInfo, input: DirectInput) -> Result<(), String> {
    hub::live_input(info, input).map_err(Into::into)
}

/// Whether Peek, the Viewer or the Help Card shows phone `id`, which
/// keeps its stream and connections alive after its Agent Session ends.
/// Main thread only.
pub(crate) fn shown(id: &str, cx: &gpui::App) -> bool {
    stream::global().is_some_and(|s| s.read(cx).wanted(id))
}
