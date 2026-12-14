//! Exhaustive display-kind capability and admission policy (ADR 0032).
//!
//! Virtual Agent Displays, physical User Displays and connected Phone
//! Screens (ADR 0033) share a single control socket and MCP tool surface.
//! Concentrating their capability matrix here keeps `DisplayKind` from
//! leaking into scattered `if is_user_display` branches across control
//! handlers and UI views.

use crate::model::DisplayKind;

/// Lifecycle and UI capabilities derived from [`DisplayKind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one independent capability per flag, read on its own"
)]
pub struct Capabilities {
    /// Owns and adopts windows via Placement/Handover/Launch records.
    pub tracks_windows: bool,
    /// Enters Review Display state when ended with windows remaining.
    pub enters_review: bool,
    /// Participates in virtual display parking, spares, and arrangement shifts.
    pub participates_in_parking: bool,
    /// Supports Viewer Takeover and hand-back control requests.
    pub allows_takeover: bool,
    /// Appears as a live thumbnail tile in Peek and opens in the Viewer.
    pub shows_in_peek: bool,
    /// Help Card offers Take Over on this display.
    pub help_card_takeover: bool,
    /// Help Card offers Give a Window on this display.
    pub help_card_give_window: bool,
}

impl DisplayKind {
    pub const fn capabilities(self) -> Capabilities {
        match self {
            Self::Virtual => Capabilities {
                tracks_windows: true,
                enters_review: true,
                participates_in_parking: true,
                allows_takeover: true,
                shows_in_peek: true,
                help_card_takeover: true,
                help_card_give_window: true,
            },
            Self::User => Capabilities {
                tracks_windows: false,
                enters_review: false,
                participates_in_parking: false,
                allows_takeover: false,
                shows_in_peek: false,
                help_card_takeover: false,
                help_card_give_window: false,
            },
            // A phone has its own registry, tile and Viewer (ADR 0033):
            // the user takes it over there, and nothing on it is a window.
            Self::Phone => Capabilities {
                tracks_windows: false,
                enters_review: false,
                participates_in_parking: false,
                allows_takeover: true,
                shows_in_peek: true,
                help_card_takeover: false,
                help_card_give_window: false,
            },
        }
    }
}

/// Every display-scoped control operation the app can receive over the
/// control socket. Adding a new operation forces an explicit policy decision
/// for both virtual Agent Displays and physical User Displays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ControlOp {
    EndDisplay,
    Settle,
    RecordStart,
    RecordStop,
    Screenshot,
    CursorPosition,
    Click,
    Drag,
    Move,
    Scroll,
    Type,
    Key,
    HoldKey,
    MouseDown,
    MouseUp,
    ListWindows,
    WindowState,
    ElementAction,
    WaitForChange,
    PlaceWindow,
    LaunchApp,
    SetDisposition,
    RequestHelp,
    WithdrawHelp,
    AnswerHelp,
    RequestControl,
    WithdrawControlRequest,
    WaitForControl,
    WindowAccess,
    InputQueue,
}

impl ControlOp {
    pub const ALL: [Self; 30] = [
        Self::EndDisplay,
        Self::Settle,
        Self::RecordStart,
        Self::RecordStop,
        Self::Screenshot,
        Self::CursorPosition,
        Self::Click,
        Self::Drag,
        Self::Move,
        Self::Scroll,
        Self::Type,
        Self::Key,
        Self::HoldKey,
        Self::MouseDown,
        Self::MouseUp,
        Self::ListWindows,
        Self::WindowState,
        Self::ElementAction,
        Self::WaitForChange,
        Self::PlaceWindow,
        Self::LaunchApp,
        Self::SetDisposition,
        Self::RequestHelp,
        Self::WithdrawHelp,
        Self::AnswerHelp,
        Self::RequestControl,
        Self::WithdrawControlRequest,
        Self::WaitForControl,
        Self::WindowAccess,
        Self::InputQueue,
    ];

    /// Map a control socket method name to its display-scoped [`ControlOp`].
    /// Returns `None` for non-display-scoped methods (`createDisplay`,
    /// `useDisplay`, `diagnostics`, `debug*`, etc.).
    pub fn from_method(method: &str) -> Option<Self> {
        match method {
            "endDisplay" => Some(Self::EndDisplay),
            "settle" => Some(Self::Settle),
            "recordStart" => Some(Self::RecordStart),
            "recordStop" => Some(Self::RecordStop),
            "screenshot" => Some(Self::Screenshot),
            "cursorPosition" => Some(Self::CursorPosition),
            "click" => Some(Self::Click),
            "drag" => Some(Self::Drag),
            "move" => Some(Self::Move),
            "scroll" => Some(Self::Scroll),
            "type" => Some(Self::Type),
            "key" => Some(Self::Key),
            "holdKey" => Some(Self::HoldKey),
            "mouseDown" => Some(Self::MouseDown),
            "mouseUp" => Some(Self::MouseUp),
            "listWindows" => Some(Self::ListWindows),
            "windowState" => Some(Self::WindowState),
            "elementAction" => Some(Self::ElementAction),
            "waitForChange" => Some(Self::WaitForChange),
            "placeWindow" => Some(Self::PlaceWindow),
            "launchApp" => Some(Self::LaunchApp),
            "setDisposition" => Some(Self::SetDisposition),
            "requestHelp" => Some(Self::RequestHelp),
            "withdrawHelp" => Some(Self::WithdrawHelp),
            "answerHelp" => Some(Self::AnswerHelp),
            "requestControl" => Some(Self::RequestControl),
            "withdrawControlRequest" => Some(Self::WithdrawControlRequest),
            "waitForControl" => Some(Self::WaitForControl),
            "windowAccess" => Some(Self::WindowAccess),
            "inputQueue" => Some(Self::InputQueue),
            _ => None,
        }
    }

    pub const fn method_name(self) -> &'static str {
        match self {
            Self::EndDisplay => "endDisplay",
            Self::Settle => "settle",
            Self::RecordStart => "recordStart",
            Self::RecordStop => "recordStop",
            Self::Screenshot => "screenshot",
            Self::CursorPosition => "cursorPosition",
            Self::Click => "click",
            Self::Drag => "drag",
            Self::Move => "move",
            Self::Scroll => "scroll",
            Self::Type => "type",
            Self::Key => "key",
            Self::HoldKey => "holdKey",
            Self::MouseDown => "mouseDown",
            Self::MouseUp => "mouseUp",
            Self::ListWindows => "listWindows",
            Self::WindowState => "windowState",
            Self::ElementAction => "elementAction",
            Self::WaitForChange => "waitForChange",
            Self::PlaceWindow => "placeWindow",
            Self::LaunchApp => "launchApp",
            Self::SetDisposition => "setDisposition",
            Self::RequestHelp => "requestHelp",
            Self::WithdrawHelp => "withdrawHelp",
            Self::AnswerHelp => "answerHelp",
            Self::RequestControl => "requestControl",
            Self::WithdrawControlRequest => "withdrawControlRequest",
            Self::WaitForControl => "waitForControl",
            Self::WindowAccess => "windowAccess",
            Self::InputQueue => "inputQueue",
        }
    }
}

/// Admission check executed at the single control-dispatch seam before any
/// display-scoped handler runs.
pub fn admit(kind: DisplayKind, op: ControlOp) -> Result<(), &'static str> {
    match kind {
        DisplayKind::Virtual => Ok(()),
        DisplayKind::User => match op {
            ControlOp::EndDisplay
            | ControlOp::Settle
            | ControlOp::Screenshot
            | ControlOp::CursorPosition
            | ControlOp::Click
            | ControlOp::Drag
            | ControlOp::Move
            | ControlOp::Scroll
            | ControlOp::Type
            | ControlOp::Key
            | ControlOp::HoldKey
            | ControlOp::ListWindows
            | ControlOp::WindowState
            | ControlOp::ElementAction
            | ControlOp::WaitForChange
            | ControlOp::RequestHelp
            | ControlOp::WithdrawHelp
            | ControlOp::AnswerHelp
            | ControlOp::WaitForControl
            | ControlOp::InputQueue => Ok(()),
            ControlOp::MouseDown | ControlOp::MouseUp => Err(
                "left_mouse_down and left_mouse_up are not supported on a User Display; use left_click_drag to drag in one call",
            ),
            ControlOp::LaunchApp => Err(
                "launch_app is not supported on a User Display; open apps on the user's screen with `open -a` from the shell, or use create_display for an isolated Agent Display",
            ),
            ControlOp::PlaceWindow => Err(
                "place_window is not supported on a User Display; use create_display for an isolated Agent Display",
            ),
            ControlOp::SetDisposition => Err(
                "set_disposition is not supported on a User Display; end_display detaches without closing or moving any window",
            ),
            ControlOp::RequestControl | ControlOp::WithdrawControlRequest => Err(
                "request_control is not supported on a User Display; Takeover applies only to virtual Agent Displays",
            ),
            ControlOp::WindowAccess => Err(
                "window_access is not supported on a User Display; Handover applies only to virtual Agent Displays",
            ),
            ControlOp::RecordStart | ControlOp::RecordStop => {
                Err("record_display is not supported on a User Display")
            }
        },
        DisplayKind::Phone => match op {
            ControlOp::EndDisplay
            | ControlOp::Settle
            | ControlOp::Screenshot
            | ControlOp::Click
            | ControlOp::Drag
            | ControlOp::Scroll
            | ControlOp::Type
            | ControlOp::Key
            | ControlOp::ListWindows
            | ControlOp::WindowState
            | ControlOp::ElementAction
            | ControlOp::LaunchApp
            | ControlOp::RequestHelp
            | ControlOp::WithdrawHelp
            | ControlOp::AnswerHelp
            | ControlOp::RequestControl
            | ControlOp::WaitForControl => Ok(()),
            ControlOp::Move | ControlOp::CursorPosition => {
                Err("a phone has no pointer; tap with left_click or swipe with left_click_drag")
            }
            ControlOp::MouseDown | ControlOp::MouseUp => Err(
                "left_mouse_down and left_mouse_up are not supported on a phone; swipe with left_click_drag, long-press with right_click",
            ),
            ControlOp::HoldKey => Err("hold_key is not supported on a phone; use key"),
            ControlOp::WaitForChange => {
                Err("wait_for_change is not supported on a phone; take a screenshot with computer")
            }
            ControlOp::PlaceWindow | ControlOp::SetDisposition | ControlOp::WindowAccess => Err(
                "a phone has no Mac windows; place_window, set_disposition and window_access apply to Agent Displays",
            ),
            ControlOp::WithdrawControlRequest => Err(
                "a Control Request on a phone can't be withdrawn; wait_for_control waits for the hand-back",
            ),
            ControlOp::InputQueue => {
                Err("a phone takes input directly, never through the Input Queue")
            }
            ControlOp::RecordStart | ControlOp::RecordStop => {
                Err("record_display is not supported on a phone")
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_control_op_round_trips_method_name() {
        for op in ControlOp::ALL {
            assert_eq!(ControlOp::from_method(op.method_name()), Some(op));
        }
        assert_eq!(ControlOp::from_method("createDisplay"), None);
        assert_eq!(ControlOp::from_method("useDisplay"), None);
    }

    #[test]
    fn virtual_display_admits_every_operation() {
        for op in ControlOp::ALL {
            assert_eq!(admit(DisplayKind::Virtual, op), Ok(()));
        }
    }

    #[test]
    fn user_display_refuses_virtual_only_and_recording_operations() {
        let refused = [
            (ControlOp::MouseDown, "left_mouse_down"),
            (ControlOp::MouseUp, "left_mouse_up"),
            (ControlOp::LaunchApp, "open -a"),
            (ControlOp::PlaceWindow, "place_window"),
            (ControlOp::SetDisposition, "set_disposition"),
            (ControlOp::RequestControl, "request_control"),
            (ControlOp::WithdrawControlRequest, "request_control"),
            (ControlOp::WindowAccess, "window_access"),
            (ControlOp::RecordStart, "record_display"),
            (ControlOp::RecordStop, "record_display"),
        ];
        for (op, expected_substr) in refused {
            let err = admit(DisplayKind::User, op).expect_err("must be refused on User Display");
            assert!(err.contains(expected_substr), "{op:?}: {err}");
        }
        for op in ControlOp::ALL {
            let is_refused = refused.iter().any(|(r, _)| *r == op);
            assert_eq!(admit(DisplayKind::User, op).is_err(), is_refused, "{op:?}");
        }
    }

    #[test]
    fn phone_admits_touch_keys_tree_apps_and_help_only() {
        let admitted = [
            ControlOp::EndDisplay,
            ControlOp::Settle,
            ControlOp::Screenshot,
            ControlOp::Click,
            ControlOp::Drag,
            ControlOp::Scroll,
            ControlOp::Type,
            ControlOp::Key,
            ControlOp::ListWindows,
            ControlOp::WindowState,
            ControlOp::ElementAction,
            ControlOp::LaunchApp,
            ControlOp::RequestHelp,
            ControlOp::WithdrawHelp,
            ControlOp::AnswerHelp,
            ControlOp::RequestControl,
            ControlOp::WaitForControl,
        ];
        for op in ControlOp::ALL {
            let result = admit(DisplayKind::Phone, op);
            assert_eq!(result.is_ok(), admitted.contains(&op), "{op:?}: {result:?}");
        }
        let refused = admit(DisplayKind::Phone, ControlOp::MouseDown).unwrap_err();
        assert!(refused.contains("left_click_drag"), "{refused}");
    }

    #[test]
    fn phone_capabilities_allow_takeover_but_track_no_windows() {
        let p = DisplayKind::Phone.capabilities();
        assert!(p.allows_takeover && p.shows_in_peek);
        assert!(!p.tracks_windows && !p.enters_review && !p.participates_in_parking);
        assert!(!p.help_card_takeover && !p.help_card_give_window);
    }

    #[test]
    fn capabilities_separate_virtual_and_user_displays() {
        let v = DisplayKind::Virtual.capabilities();
        let u = DisplayKind::User.capabilities();
        assert!(v.tracks_windows && v.enters_review && v.allows_takeover && v.shows_in_peek);
        assert!(v.help_card_takeover && v.help_card_give_window);
        assert!(!u.tracks_windows && !u.enters_review && !u.allows_takeover && !u.shows_in_peek);
        assert!(!u.help_card_takeover && !u.help_card_give_window);
    }
}
