//! Shared ADR 0005 control-socket protocol methods and typed request payloads.
//!
//! Both the MCP host (`crates/mcp`) and the menu bar app (`apps/macos`) route
//! and serialize through these definitions so method names and wire keys stay
//! locked at compile time.

pub mod requests;

pub use requests::*;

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

#[cfg(test)]
mod tests;
