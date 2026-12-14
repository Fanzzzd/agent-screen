//! Shared ADR 0005 control-socket protocol methods and typed request payloads.
//!
//! Both the MCP host (`crates/mcp`) and the menu bar app (`apps/macos`) route
//! and serialize through these definitions so method names and wire keys stay
//! locked at compile time.

use serde::{Deserialize, Serialize};
use strum::{AsRefStr, EnumIter, EnumString, IntoStaticStr};

/// Every production NDJSON method spoken over the local control socket (ADR 0005).
/// Test-only `debug*` methods are handled outside this enum (`debug_gate`).
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, AsRefStr, EnumString, EnumIter, IntoStaticStr,
)]
#[strum(serialize_all = "camelCase")]
pub enum ControlMethod {
    GetDiagnostics,
    CreateDisplay,
    UseDisplay,
    EndDisplay,
    RecordStart,
    RecordStop,
    Settle,
    Screenshot,
    Click,
    MouseDown,
    MouseUp,
    Move,
    Drag,
    Scroll,
    Type,
    Key,
    HoldKey,
    CursorPosition,
    InputQueue,
    ListWindows,
    PlaceWindow,
    SetDisposition,
    WindowAccess,
    WindowState,
    ElementAction,
    WaitForChange,
    CancelWaitForChange,
    LaunchApp,
    ReportContext,
    FileReport,
    ResetPermissions,
    AgentReady,
    RequestHelp,
    WithdrawHelp,
    AnswerHelp,
    RequestControl,
    WithdrawControlRequest,
    WaitForControl,
    AppNotesGet,
    AppNotesSet,
    AppNotesDelete,
}

impl ControlMethod {
    /// Parse a wire method name into a known production control method.
    pub fn parse(method: &str) -> Option<Self> {
        method.parse().ok()
    }

    /// Privacy-safe static label for structured logs: known wire name, `"debug"`
    /// for test-only `debug*` methods, or `"unknown"` so arbitrary caller strings
    /// never enter logs.
    pub fn log_label(method: &str) -> &'static str {
        if let Some(known) = Self::parse(method) {
            known.into()
        } else if method.starts_with("debug") {
            "debug"
        } else {
            "unknown"
        }
    }

    /// True when this method drives an Agent Display so new windows opened right
    /// afterward count as the agent's (ADR 0007).
    pub const fn is_acting(self) -> bool {
        matches!(
            self,
            Self::Click
                | Self::MouseDown
                | Self::MouseUp
                | Self::Move
                | Self::Drag
                | Self::Scroll
                | Self::Type
                | Self::Key
                | Self::HoldKey
                | Self::ElementAction
                | Self::LaunchApp
        )
    }

    /// True when repeating the same call after `input_pending` rejoins its
    /// queued front request rather than sending duplicate input (ADR 0013).
    pub const fn rejoins_front_queue(self) -> bool {
        matches!(
            self,
            Self::ElementAction | Self::Click | Self::Key | Self::Type
        )
    }

    /// True when starting this action replaces any earlier queued front request
    /// on the same display (click, type, and key replace as they enqueue).
    pub const fn replaces_front_queue_on_start(self) -> bool {
        matches!(
            self,
            Self::MouseDown
                | Self::MouseUp
                | Self::Drag
                | Self::Scroll
                | Self::HoldKey
                | Self::ElementAction
        )
    }

    /// True when moving or launching a window invalidates a queued targetless
    /// key or type front request on the display.
    pub const fn replaces_front_queue_on_window_move(self) -> bool {
        matches!(self, Self::LaunchApp | Self::PlaceWindow)
    }

    /// True for App Notes CRUD methods (ADR 0037).
    pub const fn is_app_notes(self) -> bool {
        matches!(
            self,
            Self::AppNotesGet | Self::AppNotesSet | Self::AppNotesDelete
        )
    }

    /// True for methods that create or attach a display rather than targeting an
    /// existing `displayId`.
    pub const fn is_display_creation(self) -> bool {
        matches!(self, Self::CreateDisplay | Self::UseDisplay)
    }
}

/// Request carrying only `displayId` (`endDisplay`, `recordStart`, `recordStop`, `cursorPosition`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayOnlyRequest {
    pub display_id: i64,
}

/// Request for `listWindows`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListWindowsRequest {
    pub display_id: i64,
    #[serde(default)]
    pub strays: bool,
}

/// Request for `cancelWaitForChange`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelWaitForChangeRequest {
    pub wait_id: u64,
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

#[cfg(test)]
mod tests {
    use super::*;
    use strum::IntoEnumIterator;

    #[test]
    fn control_method_catalog_snapshot_matches() {
        let catalog: Vec<String> = ControlMethod::iter()
            .map(|m| {
                let wire = m.as_ref();
                assert_eq!(ControlMethod::parse(wire), Some(m));
                assert_eq!(ControlMethod::log_label(wire), wire);
                format!(
                    "{wire} | acting={} rejoin={} replace={} move_replace={} notes={}",
                    m.is_acting(),
                    m.rejoins_front_queue(),
                    m.replaces_front_queue_on_start(),
                    m.replaces_front_queue_on_window_move(),
                    m.is_app_notes(),
                )
            })
            .collect();
        assert_eq!(ControlMethod::log_label("debugShow"), "debug");
        assert_eq!(ControlMethod::log_label("secret_arbitrary_text"), "unknown");
        insta::assert_json_snapshot!(catalog, @r###"
        [
          "getDiagnostics | acting=false rejoin=false replace=false move_replace=false notes=false",
          "createDisplay | acting=false rejoin=false replace=false move_replace=false notes=false",
          "useDisplay | acting=false rejoin=false replace=false move_replace=false notes=false",
          "endDisplay | acting=false rejoin=false replace=false move_replace=false notes=false",
          "recordStart | acting=false rejoin=false replace=false move_replace=false notes=false",
          "recordStop | acting=false rejoin=false replace=false move_replace=false notes=false",
          "settle | acting=false rejoin=false replace=false move_replace=false notes=false",
          "screenshot | acting=false rejoin=false replace=false move_replace=false notes=false",
          "click | acting=true rejoin=true replace=false move_replace=false notes=false",
          "mouseDown | acting=true rejoin=false replace=true move_replace=false notes=false",
          "mouseUp | acting=true rejoin=false replace=true move_replace=false notes=false",
          "move | acting=true rejoin=false replace=false move_replace=false notes=false",
          "drag | acting=true rejoin=false replace=true move_replace=false notes=false",
          "scroll | acting=true rejoin=false replace=true move_replace=false notes=false",
          "type | acting=true rejoin=true replace=false move_replace=false notes=false",
          "key | acting=true rejoin=true replace=false move_replace=false notes=false",
          "holdKey | acting=true rejoin=false replace=true move_replace=false notes=false",
          "cursorPosition | acting=false rejoin=false replace=false move_replace=false notes=false",
          "inputQueue | acting=false rejoin=false replace=false move_replace=false notes=false",
          "listWindows | acting=false rejoin=false replace=false move_replace=false notes=false",
          "placeWindow | acting=false rejoin=false replace=false move_replace=true notes=false",
          "setDisposition | acting=false rejoin=false replace=false move_replace=false notes=false",
          "windowAccess | acting=false rejoin=false replace=false move_replace=false notes=false",
          "windowState | acting=false rejoin=false replace=false move_replace=false notes=false",
          "elementAction | acting=true rejoin=true replace=true move_replace=false notes=false",
          "waitForChange | acting=false rejoin=false replace=false move_replace=false notes=false",
          "cancelWaitForChange | acting=false rejoin=false replace=false move_replace=false notes=false",
          "launchApp | acting=true rejoin=false replace=false move_replace=true notes=false",
          "reportContext | acting=false rejoin=false replace=false move_replace=false notes=false",
          "fileReport | acting=false rejoin=false replace=false move_replace=false notes=false",
          "resetPermissions | acting=false rejoin=false replace=false move_replace=false notes=false",
          "agentReady | acting=false rejoin=false replace=false move_replace=false notes=false",
          "requestHelp | acting=false rejoin=false replace=false move_replace=false notes=false",
          "withdrawHelp | acting=false rejoin=false replace=false move_replace=false notes=false",
          "answerHelp | acting=false rejoin=false replace=false move_replace=false notes=false",
          "requestControl | acting=false rejoin=false replace=false move_replace=false notes=false",
          "withdrawControlRequest | acting=false rejoin=false replace=false move_replace=false notes=false",
          "waitForControl | acting=false rejoin=false replace=false move_replace=false notes=false",
          "appNotesGet | acting=false rejoin=false replace=false move_replace=false notes=true",
          "appNotesSet | acting=false rejoin=false replace=false move_replace=false notes=true",
          "appNotesDelete | acting=false rejoin=false replace=false move_replace=false notes=true"
        ]
        "###);
    }

    #[test]
    fn typed_control_requests_serialize_to_expected_wire_json() {
        let sample = serde_json::json!({
            "displayOnly": DisplayOnlyRequest { display_id: 7 },
            "listWindows": ListWindowsRequest { display_id: 7, strays: false },
            "listStrays": ListWindowsRequest { display_id: 7, strays: true },
            "cancelWait": CancelWaitForChangeRequest { wait_id: 42 },
            "windowState": WindowStateRequest {
                display_id: 7,
                window_id: 12,
                root: Some(3),
                max_depth: None,
                image: Some(false),
            },
            "setDisposition": SetDispositionRequest {
                display_id: 7,
                window_id: Some(12),
                disposition: Some("keep".into()),
                turn: Some("free".into()),
                purpose: Some("check inbox".into()),
                in_seconds: Some(30),
                at_step_end: Some(true),
            },
        });
        insta::with_settings!({ sort_maps => true }, {
            insta::assert_json_snapshot!(sample, @r###"
            {
              "cancelWait": {
                "waitId": 42
              },
              "displayOnly": {
                "displayId": 7
              },
              "listStrays": {
                "displayId": 7,
                "strays": true
              },
              "listWindows": {
                "displayId": 7,
                "strays": false
              },
              "setDisposition": {
                "atStepEnd": true,
                "displayId": 7,
                "disposition": "keep",
                "inSeconds": 30,
                "purpose": "check inbox",
                "turn": "free",
                "windowId": 12
              },
              "windowState": {
                "displayId": 7,
                "image": false,
                "maxDepth": null,
                "root": 3,
                "windowId": 12
              }
            }
            "###);
        });
    }
}
