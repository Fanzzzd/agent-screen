//! Downward-registered hooks so production `control` modules notify `ui` and
//! `ui::stream` without depending upward on `crate::ui` (`ARCHITECTURE.md`).

use crate::control::server::ControlError;
use crate::mac::capture::Latest;
use crate::mac::permissions::Permission;
use crate::model::{DisplayId, GivenBack, WindowTarget};
use agent_screen_model::report::{Filed, Filing, Via};
use gpui::{AsyncApp, Task};
use std::sync::{Arc, OnceLock};

/// Default display name for an agent client that did not identify itself.
pub(crate) const UNNAMED_CLIENT: &str = "An agent";

/// Bug-report configuration snapshot owned by the UI shell.
#[derive(Clone, Copy)]
pub(crate) struct ReportContextSnapshot {
    pub(crate) automatic: bool,
    pub(crate) consent: bool,
    pub(crate) aerospace: bool,
}

pub(crate) type SendHomeBridge = fn(
    WindowTarget,
    DisplayId,
    Option<GivenBack>,
    &mut AsyncApp,
) -> Result<Task<bool>, ControlError>;

/// Callbacks owned by `ui` that production `control` handlers invoke.
#[derive(Clone, Copy)]
pub(crate) struct UiBridge {
    pub(crate) agent_resumed: fn(DisplayId, String, &mut AsyncApp),
    pub(crate) send_home: SendHomeBridge,
    pub(crate) ui_available: fn() -> bool,
    pub(crate) sync_glow: fn(&mut AsyncApp) -> bool,
    pub(crate) capture_works: fn(&mut AsyncApp),
    pub(crate) setup_for_agent: fn((Vec<Permission>, bool), &mut AsyncApp),
    pub(crate) report_context: fn(&mut AsyncApp) -> Result<ReportContextSnapshot, ControlError>,
    pub(crate) file_report: fn(Filing, Via, &mut AsyncApp) -> Result<Filed, ControlError>,
    pub(crate) ask_reset_in_settings: fn(&mut AsyncApp),
    pub(crate) agent_ready: fn(String, &mut AsyncApp),
    pub(crate) stream_available: fn() -> bool,
    pub(crate) stream_want: fn(DisplayId, &'static str, i32, (u32, u32), &mut AsyncApp) -> bool,
    pub(crate) stream_latest: fn(DisplayId, &AsyncApp) -> Option<Arc<Latest>>,
}

static BRIDGE: OnceLock<UiBridge> = OnceLock::new();

pub(crate) fn set_ui_bridge(bridge: UiBridge) {
    BRIDGE.get_or_init(|| bridge);
}

pub(crate) fn ui_available() -> bool {
    BRIDGE.get().is_some_and(|b| (b.ui_available)())
}

pub(crate) fn agent_resumed(id: DisplayId, why: String, cx: &mut AsyncApp) {
    if let Some(b) = BRIDGE.get() {
        (b.agent_resumed)(id, why, cx);
    }
}

pub(crate) fn send_home(
    target: WindowTarget,
    id: DisplayId,
    given: Option<GivenBack>,
    cx: &mut AsyncApp,
) -> Result<Task<bool>, ControlError> {
    let bridge = BRIDGE.get().ok_or_else(|| ControlError::failed("no UI"))?;
    (bridge.send_home)(target, id, given, cx)
}

pub(crate) fn sync_glow(cx: &mut AsyncApp) -> bool {
    BRIDGE.get().is_some_and(|b| (b.sync_glow)(cx))
}

pub(crate) fn capture_works(cx: &mut AsyncApp) {
    if let Some(b) = BRIDGE.get() {
        (b.capture_works)(cx);
    }
}

pub(crate) fn setup_for_agent(state: (Vec<Permission>, bool), cx: &mut AsyncApp) {
    if let Some(b) = BRIDGE.get() {
        (b.setup_for_agent)(state, cx);
    }
}

pub(crate) fn report_context(cx: &mut AsyncApp) -> Result<ReportContextSnapshot, ControlError> {
    let bridge = BRIDGE.get().ok_or_else(|| ControlError::failed("no UI"))?;
    (bridge.report_context)(cx)
}

pub(crate) fn file_report(
    filing: Filing,
    via: Via,
    cx: &mut AsyncApp,
) -> Result<Filed, ControlError> {
    let bridge = BRIDGE.get().ok_or_else(|| ControlError::failed("no UI"))?;
    (bridge.file_report)(filing, via, cx)
}

pub(crate) fn ask_reset_in_settings(cx: &mut AsyncApp) {
    if let Some(b) = BRIDGE.get() {
        (b.ask_reset_in_settings)(cx);
    }
}

pub(crate) fn agent_ready(client: String, cx: &mut AsyncApp) {
    if let Some(b) = BRIDGE.get() {
        (b.agent_ready)(client, cx);
    }
}

pub(crate) fn stream_available() -> bool {
    BRIDGE.get().is_some_and(|b| (b.stream_available)())
}

pub(crate) fn stream_want(
    id: DisplayId,
    who: &'static str,
    fps: i32,
    px: (u32, u32),
    cx: &mut AsyncApp,
) -> bool {
    BRIDGE
        .get()
        .is_some_and(|b| (b.stream_want)(id, who, fps, px, cx))
}

pub(crate) fn stream_latest(id: DisplayId, cx: &AsyncApp) -> Option<Arc<Latest>> {
    BRIDGE.get().and_then(|b| (b.stream_latest)(id, cx))
}
