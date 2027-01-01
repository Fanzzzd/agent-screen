//! Typed ADR 0005 control-socket request payloads.
//!
//! Every request `crates/mcp` sends over the control socket serializes from
//! one of these structs so wire keys and optional-field omission stay locked
//! at compile time and verified by snapshot tests.

use crate::ledger::SavedTurn;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Request carrying only `displayId` (`endDisplay`, `recordStart`, `recordStop`,
/// `cursorPosition`, `withdrawHelp`, `withdrawControlRequest`, `settle`, `screenshot`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayOnlyRequest {
    pub display_id: i64,
}

/// Request for `finishDisplay`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FinishDisplayRequest {
    pub display_id: i64,
    pub disposition: String,
}

/// Request for `agentReady` greeting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentReadyRequest {
    #[serde(default)]
    pub client: String,
}

/// Request for `reportContext`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportContextRequest {
    pub session_key: String,
}

/// Request for `fileReport`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileReportRequest {
    pub session_key: String,
    pub agent: String,
    pub title: String,
    pub fingerprint: String,
    pub url: String,
    pub body: String,
    pub via: String,
}

/// Orphaned app PIDs grouped by the previous display they lived on (ADR 0016).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdoptGroup {
    pub display: u64,
    pub pids: Vec<i64>,
}

/// Request for `createDisplay`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateDisplayRequest {
    pub session_key: String,
    #[serde(default = "agent")]
    pub client: String,
    #[serde(default)]
    pub title: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    #[serde(default)]
    pub new: bool,
    pub adopt_groups: Option<Vec<AdoptGroup>>,
    pub turns: Option<Vec<SavedTurn>>,
}

/// Request for `useDisplay` targeting a physical Mac screen (ADR 0032).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UseScreenDisplayRequest {
    pub session_key: String,
    pub client: String,
    pub title: String,
    pub screen: Option<String>,
    pub screen_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_seconds: Option<u64>,
}

/// Request for `useDisplay` targeting a connected phone (ADR 0033).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsePhoneDisplayRequest {
    pub session_key: String,
    pub client: String,
    pub title: String,
    pub phone: Option<String>,
    pub user_instruction: Option<String>,
    pub reason: Option<String>,
    pub timeout_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_seconds: Option<u64>,
}

/// Request for `screenshot` with a zoom `region`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoomScreenshotRequest {
    pub display_id: i64,
    pub region: [f64; 4],
}

/// Request for a `screenshot` or `settle` that waits for the display first:
/// with `news` after an action, without it after a launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowUpRequest {
    pub display_id: i64,
    #[serde(default)]
    pub settle: bool,
    #[serde(default)]
    pub news: bool,
}

/// Request for `click`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClickRequest {
    pub display_id: i64,
    pub x: f64,
    pub y: f64,
    #[serde(default = "left")]
    pub button: String,
    #[serde(default = "once")]
    pub count: u8,
    #[serde(default)]
    pub modifiers: Vec<String>,
    #[serde(default)]
    pub real_input: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_seconds: Option<u64>,
}

/// A pointer request meant for one window, as a step of `operate` is: the app
/// brings `window_id` in front of other apps' windows on the display first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InWindow<T> {
    #[serde(flatten)]
    pub request: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_id: Option<i64>,
}

/// Request for `move`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveRequest {
    pub display_id: i64,
    pub x: f64,
    pub y: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modifiers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_seconds: Option<u64>,
}

/// Request for `drag`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DragRequest {
    pub display_id: i64,
    pub from_x: f64,
    pub from_y: f64,
    pub to_x: f64,
    pub to_y: f64,
    #[serde(default)]
    pub modifiers: Vec<String>,
    #[serde(default)]
    pub real_input: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_seconds: Option<u64>,
}

/// Request for `mouseDown` and `mouseUp`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MouseButtonRequest {
    pub display_id: i64,
    #[serde(default)]
    pub modifiers: Vec<String>,
    #[serde(default)]
    pub real_input: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_seconds: Option<u64>,
}

/// Request for `scroll`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScrollRequest {
    pub display_id: i64,
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub delta_x: f64,
    #[serde(default)]
    pub delta_y: f64,
    #[serde(default)]
    pub modifiers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_seconds: Option<u64>,
}

/// Request for `holdKey`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HoldKeyRequest {
    pub display_id: i64,
    pub keys: String,
    #[serde(default = "one_second")]
    pub seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_seconds: Option<u64>,
}

/// Request for `type`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeRequest {
    pub display_id: i64,
    /// The window the keys are for; without it, the one clicked last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_id: Option<i64>,
    pub text: String,
    #[serde(default)]
    pub via_input_method: bool,
    pub input_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_seconds: Option<u64>,
}

/// Request for `key`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyRequest {
    pub display_id: i64,
    /// The window the keys are for; without it, the one clicked last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_id: Option<i64>,
    pub keys: String,
    #[serde(default)]
    pub via_input_method: bool,
    pub input_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_seconds: Option<u64>,
}

/// Request for `listWindows`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListWindowsRequest {
    pub display_id: i64,
    #[serde(default)]
    pub strays: bool,
}

/// Request for `placeWindow`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaceWindowRequest {
    pub display_id: i64,
    pub window_id: Option<i64>,
    pub app: Option<String>,
    pub timeout_seconds: Option<f64>,
    pub user_instruction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_seconds: Option<u64>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub width: Option<f64>,
    pub height: Option<f64>,
}

/// Request for `launchApp`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchAppRequest {
    pub display_id: i64,
    pub app: Option<String>,
    pub open: Option<String>,
    pub arguments: Option<Vec<String>>,
    pub environment: Option<BTreeMap<String, String>>,
}

/// Request for `listWindows` that asks for one window the session already has
/// on any of its displays: `own_window_of`'s front one, or `own_window`. The
/// reply has `displayId`, `windowId` and `frontWindowId`, or nothing when
/// there is none. It counts as no use of a display.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnWindowRequest {
    pub session_key: String,
    /// The app, as `launchApp` takes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_window_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_window: Option<i64>,
    /// The display to look on before the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_display: Option<i64>,
}

impl OwnWindowRequest {
    pub fn is(args: &serde_json::Map<String, serde_json::Value>) -> bool {
        args.contains_key("ownWindowOf") || args.contains_key("ownWindow")
    }
}

/// Request for `windowAccess`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowAccessRequest {
    pub display_id: i64,
    pub action: String,
    pub all: bool,
    pub apps: Option<Vec<String>>,
    pub window_id: Option<i64>,
    pub user_instruction: Option<String>,
}

/// Request for `setDisposition` (both explicit calls and `with_turn` follow-ups).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetDispositionRequest {
    pub display_id: i64,
    pub window_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disposition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at_step_end: Option<bool>,
}

/// Request for `windowState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowStateRequest {
    pub display_id: i64,
    pub window_id: i64,
    pub root: Option<usize>,
    pub max_depth: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<bool>,
}

/// Request for `windowState` that asks for one element's number instead of
/// the tree. A host that can't look names up refuses it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindElementRequest {
    pub display_id: i64,
    pub window_id: i64,
    /// The element's whole name.
    pub find: String,
    /// The number of the row it is in, where it is in one.
    pub row: bool,
}

impl FindElementRequest {
    pub const UNSUPPORTED: &str = "names don't work on this display. Use element";

    pub fn is(args: &serde_json::Map<String, serde_json::Value>) -> bool {
        args.contains_key("find")
    }
}

/// Request for `elementAction`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElementActionRequest {
    pub display_id: i64,
    pub window_id: i64,
    pub element: i64,
    pub action: String,
    pub value: Option<String>,
    pub real_input: Option<bool>,
    pub root: Option<usize>,
    pub max_depth: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_seconds: Option<u64>,
}

/// Element predicate inside [`WaitConditionsRequest`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitElementMatchRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Typed watch conditions for `waitForChange`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitConditionsRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub appears: Option<WaitElementMatchRequest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disappears: Option<WaitElementMatchRequest>,
}

/// Request for `waitForChange`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitForChangeRequest {
    pub display_id: i64,
    pub window_id: i64,
    pub root: Option<usize>,
    pub max_depth: Option<usize>,
    #[serde(default)]
    pub conditions: WaitConditionsRequest,
    #[serde(default = "thirty_seconds")]
    pub timeout_seconds: f64,
    pub baseline: Option<String>,
    #[serde(default)]
    pub baseline_truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub baseline_truncation_reasons: Vec<String>,
    #[serde(default)]
    pub wait_id: u64,
}

/// Request for `cancelWaitForChange`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelWaitForChangeRequest {
    pub wait_id: u64,
}

/// Request for `inputQueue`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputQueueRequest {
    pub display_id: i64,
    pub action: String,
    pub request_id: Option<i64>,
    pub operation: Option<String>,
    pub reason: Option<String>,
    pub timeout: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_seconds: Option<u64>,
}

/// Request for `answerHelp`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerHelpRequest {
    pub display_id: i64,
    pub user_instruction: String,
}

/// Request for `requestHelp`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestHelpRequest {
    pub display_id: i64,
    pub reason: String,
    pub steps: Option<Vec<String>>,
    #[serde(default)]
    pub answers: bool,
}

/// Request for `requestControl` (chat relay, user ask, or Done Signal resume).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestControlRequest {
    pub display_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_instruction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal_id: Option<i64>,
}

/// Request for `waitForControl`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitForControlRequest {
    pub display_id: i64,
    pub timeout_seconds: Option<f64>,
    #[serde(default)]
    pub done_signals: bool,
    #[serde(default)]
    pub wait_id: u64,
}

/// Request for `cancelWaitForControl`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelWaitForControlRequest {
    pub wait_id: u64,
}

/// Request for `appNotesGet` (omit `bundleId` to list all notes).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppNotesGetRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
}

/// Request for `appNotesSet`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppNotesSetRequest {
    pub bundle_id: String,
    pub note: String,
    #[serde(default)]
    pub append: bool,
}

/// Request for `appNotesDelete`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppNotesDeleteRequest {
    pub bundle_id: String,
    #[serde(default)]
    pub reset_defaults: bool,
}

fn agent() -> String {
    "agent".into()
}

fn left() -> String {
    "left".into()
}

const fn once() -> u8 {
    1
}

const fn one_second() -> f64 {
    1.0
}

const fn thirty_seconds() -> f64 {
    30.0
}
