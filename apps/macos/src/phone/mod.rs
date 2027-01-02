//! Connected phone control subsystem: discovers and drives Android (ADB),
//! iPhone USB (`CoreDevice`), macOS iPhone Mirroring, and iOS
//! Simulators through the [`hub`] route-dispatch facade.

mod attachment;
pub(crate) use attachment::{FirstShotError, RouteCheck, capture_for_attach};
pub(crate) mod android;
pub(crate) mod driver;
pub(crate) mod exec;
pub(crate) mod frame;
pub(crate) mod hub;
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
pub(crate) mod window;
pub(crate) mod xcode;

pub(crate) use exec::{run_cmd_with_env_and_timeout, run_cmd_with_timeout};
pub(crate) use hub::{
    caps, debug_state, disconnected, discover_all, mirroring_installed, open_iphone_mirroring,
    released, restart_adb, revoke_route_generation, route_generation, set_verified_transport,
    shutdown,
};
pub(crate) use hub::{media_busy, secure_overlay};
pub(crate) use hub::{on_surface_opened, run_setup, setup};
pub(crate) use ios_mirroring::WINDOW_CLOSED as MIRRORING_WINDOW_CLOSED;
pub(crate) use remote as endpoints;
pub(crate) use synthetic::is_test_phone;
pub(crate) use synthetic::{register_test_phone, remove_test_phone, test_phone_record};
pub(crate) use viewer_input::{
    cancel_pending_input as cancel_pending_viewer_input, enqueue_viewer_drag, enqueue_viewer_job,
    enqueue_viewer_scroll, enqueue_viewer_teardown, enqueue_viewer_type,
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

/// Capture a PNG screenshot from `info` only while its route remains at
/// `expected_gen`. Blocking: call off the main thread.
pub(crate) fn capture_at_generation(
    info: &PhoneInfo,
    expected_gen: u64,
) -> Result<PhoneShot, String> {
    hub::capture_at_generation(info, expected_gen).map_err(Into::into)
}

/// Read the UI accessibility hierarchy of `info` only while its route remains
/// at `expected_gen`. Blocking: call off the main thread.
pub(crate) fn ui_tree_at_generation(
    info: &PhoneInfo,
    expected_gen: u64,
) -> Result<PhoneTree, String> {
    hub::ui_tree_at_generation(info, expected_gen).map_err(Into::into)
}

/// Perform an action on `info` only while its route remains at `expected_gen`.
pub(crate) fn perform_at_generation(
    info: &PhoneInfo,
    action: &PhoneAction,
    expected_gen: u64,
) -> Result<ActionOutput, String> {
    hub::perform_at_generation(info, action, expected_gen).map_err(Into::into)
}

/// Forward a real-time pointer/scroll event to `info`'s live input seam only
/// while its route remains at `expected_gen`.
pub(crate) fn dispatch_direct_at_generation(
    info: &PhoneInfo,
    input: DirectInput,
    expected_gen: u64,
) -> Result<(), String> {
    hub::live_input_at_generation(info, input, expected_gen).map_err(Into::into)
}
