//! Shared ADR 0005 control-socket protocol methods and typed request payloads.
//!
//! The MCP host (`crates/mcp`) serializes every production request through these
//! typed definitions, and the menu bar app (`apps/macos`) parses and routes
//! production methods through [`ControlMethod`] and its predicates, backed by
//! cross-side wire tests pinning app-side parameter reads against serialized
//! request structs.

pub mod requests;

pub use requests::*;

use agent_screen_model::display_policy::ControlOp;
use agent_screen_model::input_queue::FrontMethod;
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
    CancelWaitForControl,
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

    /// True when the action may focus the agent's window in a shared app so key
    /// focus is returned to the user's window afterward.
    pub const fn focuses_target_window(self) -> bool {
        matches!(
            self,
            Self::Click
                | Self::Drag
                | Self::MouseUp
                | Self::Scroll
                | Self::ElementAction
                | Self::LaunchApp
        )
    }

    /// True when the call's reply covers every window on the display rather than
    /// a single named `windowId` (ADR 0030).
    pub const fn is_display_wide(self) -> bool {
        matches!(
            self,
            Self::Click
                | Self::MouseDown
                | Self::MouseUp
                | Self::Move
                | Self::Drag
                | Self::Scroll
                | Self::Key
                | Self::HoldKey
                | Self::Type
                | Self::Screenshot
                | Self::Settle
                | Self::ListWindows
        )
    }

    /// True when a display recording includes this action in its timeline.
    pub const fn is_recorded_action(self) -> bool {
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
                | Self::PlaceWindow
                | Self::RequestHelp
                | Self::WithdrawHelp
                | Self::RequestControl
                | Self::WithdrawControlRequest
                | Self::WindowAccess
        )
    }

    /// True for methods that see or drive the display and therefore require
    /// Screen Recording / Accessibility permissions.
    pub const fn needs_permissions(self) -> bool {
        !matches!(
            self,
            Self::EndDisplay
                | Self::RequestHelp
                | Self::RequestControl
                | Self::WithdrawControlRequest
                | Self::WaitForControl
                | Self::CancelWaitForControl
                | Self::SetDisposition
                | Self::WindowAccess
                | Self::ListWindows
                | Self::AgentReady
                | Self::ReportContext
                | Self::FileReport
                | Self::InputQueue
                | Self::CancelWaitForChange
                | Self::ResetPermissions
        )
    }

    /// True when the call refreshes the display's tracked open menus afterward.
    pub const fn updates_menus(self) -> bool {
        matches!(
            self,
            Self::Screenshot
                | Self::WindowState
                | Self::ListWindows
                | Self::Click
                | Self::MouseDown
                | Self::MouseUp
                | Self::Move
                | Self::Drag
                | Self::Scroll
                | Self::Key
                | Self::HoldKey
                | Self::Type
                | Self::ElementAction
        )
    }

    /// True when the call may choose an item from an open menu so menu fade-out
    /// is tracked (#276).
    pub const fn chooses_menu_item(self) -> bool {
        matches!(
            self,
            Self::Click
                | Self::MouseUp
                | Self::Drag
                | Self::Key
                | Self::HoldKey
                | Self::Type
                | Self::ElementAction
        )
    }

    /// True when a successful call invalidates cached pop-up menu snapshots.
    pub const fn clears_shown_popups_on_ok(self) -> bool {
        self.updates_menus()
            && !matches!(
                self,
                Self::Screenshot | Self::WindowState | Self::ListWindows | Self::Move
            )
    }

    /// True when the call waits for a recently closed menu to finish fading out
    /// before sending input.
    pub const fn waits_for_menu_close(self) -> bool {
        matches!(self, Self::Click | Self::MouseDown | Self::Key | Self::Type)
    }

    /// True when the press point is checked against previously seen transient
    /// pop-ups before sending input (#348).
    pub const fn checks_aimed_popup(self) -> bool {
        matches!(self, Self::Click | Self::MouseDown | Self::Drag)
    }

    /// Human-readable verb shown in an Input Queue front-wait reason.
    pub const fn front_queue_verb(self) -> &'static str {
        match self {
            Self::Click => "Click",
            Self::Key => "Keys",
            _ => "Typing",
        }
    }

    /// Action noun used in a closed-menu refusal message.
    pub const fn menu_closed_action(self) -> &'static str {
        match self {
            Self::Type => "typing",
            Self::Key => "key",
            _ => "click",
        }
    }

    /// True when the owning session may still call this method after its
    /// display has ended (#326).
    pub const fn allowed_on_ended_display(self) -> bool {
        matches!(self, Self::EndDisplay | Self::WaitForControl)
    }

    /// Exhaustive mapping from every production control method to its
    /// display-scoped [`ControlOp`], or `None` for non-display-scoped methods.
    pub const fn display_op(self) -> Option<ControlOp> {
        match self {
            Self::EndDisplay => Some(ControlOp::EndDisplay),
            Self::Settle => Some(ControlOp::Settle),
            Self::RecordStart => Some(ControlOp::RecordStart),
            Self::RecordStop => Some(ControlOp::RecordStop),
            Self::Screenshot => Some(ControlOp::Screenshot),
            Self::CursorPosition => Some(ControlOp::CursorPosition),
            Self::Click => Some(ControlOp::Click),
            Self::Drag => Some(ControlOp::Drag),
            Self::Move => Some(ControlOp::Move),
            Self::Scroll => Some(ControlOp::Scroll),
            Self::Type => Some(ControlOp::Type),
            Self::Key => Some(ControlOp::Key),
            Self::HoldKey => Some(ControlOp::HoldKey),
            Self::MouseDown => Some(ControlOp::MouseDown),
            Self::MouseUp => Some(ControlOp::MouseUp),
            Self::ListWindows => Some(ControlOp::ListWindows),
            Self::WindowState => Some(ControlOp::WindowState),
            Self::ElementAction => Some(ControlOp::ElementAction),
            Self::WaitForChange => Some(ControlOp::WaitForChange),
            Self::PlaceWindow => Some(ControlOp::PlaceWindow),
            Self::LaunchApp => Some(ControlOp::LaunchApp),
            Self::SetDisposition => Some(ControlOp::SetDisposition),
            Self::RequestHelp => Some(ControlOp::RequestHelp),
            Self::WithdrawHelp => Some(ControlOp::WithdrawHelp),
            Self::AnswerHelp => Some(ControlOp::AnswerHelp),
            Self::RequestControl => Some(ControlOp::RequestControl),
            Self::WithdrawControlRequest => Some(ControlOp::WithdrawControlRequest),
            Self::WaitForControl => Some(ControlOp::WaitForControl),
            Self::WindowAccess => Some(ControlOp::WindowAccess),
            Self::InputQueue => Some(ControlOp::InputQueue),
            Self::GetDiagnostics
            | Self::CreateDisplay
            | Self::UseDisplay
            | Self::CancelWaitForChange
            | Self::CancelWaitForControl
            | Self::ReportContext
            | Self::FileReport
            | Self::ResetPermissions
            | Self::AgentReady
            | Self::AppNotesGet
            | Self::AppNotesSet
            | Self::AppNotesDelete => None,
        }
    }

    /// Narrow to a front-queueable action (`click`, `type`, `key`).
    pub const fn front_method(self) -> Option<FrontMethod> {
        match self {
            Self::Click => Some(FrontMethod::Click),
            Self::Type => Some(FrontMethod::Type),
            Self::Key => Some(FrontMethod::Key),
            _ => None,
        }
    }

    /// Map a queued [`FrontMethod`] back to its [`ControlMethod`].
    pub const fn from_front_method(method: FrontMethod) -> Self {
        match method {
            FrontMethod::Click => Self::Click,
            FrontMethod::Type => Self::Type,
            FrontMethod::Key => Self::Key,
        }
    }
}

#[cfg(test)]
mod tests;
