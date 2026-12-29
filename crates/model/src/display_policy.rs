//! Exhaustive display-kind capability and admission policy (ADR 0032).
//!
//! Virtual Agent Displays, physical User Displays and connected Phone
//! Screens (ADR 0033) share a single control socket and MCP tool surface.
//! Concentrating their capability matrix here keeps `DisplayKind` from
//! leaking into scattered `if is_user_display` branches across control
//! handlers and UI views.

use crate::control_method::ControlMethod;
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

/// Admission check executed at the single control-dispatch seam before any
/// display-scoped handler runs.
pub fn admit(kind: DisplayKind, method: ControlMethod) -> Result<(), &'static str> {
    match kind {
        DisplayKind::Virtual => Ok(()),
        DisplayKind::User => match method {
            ControlMethod::EndDisplay
            | ControlMethod::Settle
            | ControlMethod::Screenshot
            | ControlMethod::CursorPosition
            | ControlMethod::Click
            | ControlMethod::Drag
            | ControlMethod::Move
            | ControlMethod::Scroll
            | ControlMethod::Type
            | ControlMethod::Key
            | ControlMethod::HoldKey
            | ControlMethod::ListWindows
            | ControlMethod::WindowState
            | ControlMethod::ElementAction
            | ControlMethod::WaitForChange
            | ControlMethod::RequestHelp
            | ControlMethod::WithdrawHelp
            | ControlMethod::AnswerHelp
            | ControlMethod::WaitForControl
            | ControlMethod::InputQueue => Ok(()),
            ControlMethod::MouseDown | ControlMethod::MouseUp => Err(
                "left_mouse_down and left_mouse_up are not supported on a User Display; use left_click_drag to drag in one call",
            ),
            ControlMethod::LaunchApp => Err(
                "launch_app is not supported on a User Display; open apps on the user's screen with `open -a` from the shell, or use create_display for an isolated Agent Display",
            ),
            ControlMethod::PlaceWindow => Err(
                "place_window is not supported on a User Display; use create_display for an isolated Agent Display",
            ),
            ControlMethod::FinishDisplay => {
                Err("finish is not supported on a User Display; call end_display to detach from it")
            }
            ControlMethod::SetDisposition => Err(
                "set_disposition is not supported on a User Display; end_display detaches without closing or moving any window",
            ),
            ControlMethod::RequestControl | ControlMethod::WithdrawControlRequest => Err(
                "request_control is not supported on a User Display; Takeover applies only to virtual Agent Displays",
            ),
            ControlMethod::WindowAccess => Err(
                "window_access is not supported on a User Display; Handover applies only to virtual Agent Displays",
            ),
            ControlMethod::RecordStart | ControlMethod::RecordStop => {
                Err("record_display is not supported on a User Display")
            }
            ControlMethod::GetDiagnostics
            | ControlMethod::CreateDisplay
            | ControlMethod::UseDisplay
            | ControlMethod::CancelWaitForChange
            | ControlMethod::CancelWaitForControl
            | ControlMethod::ReportContext
            | ControlMethod::FileReport
            | ControlMethod::ResetPermissions
            | ControlMethod::AgentReady
            | ControlMethod::AppNotesGet
            | ControlMethod::AppNotesSet
            | ControlMethod::AppNotesDelete => Ok(()),
        },
        DisplayKind::Phone => match method {
            ControlMethod::EndDisplay
            | ControlMethod::Settle
            | ControlMethod::Screenshot
            | ControlMethod::Click
            | ControlMethod::Drag
            | ControlMethod::Scroll
            | ControlMethod::Type
            | ControlMethod::Key
            | ControlMethod::ListWindows
            | ControlMethod::WindowState
            | ControlMethod::ElementAction
            | ControlMethod::LaunchApp
            | ControlMethod::RequestHelp
            | ControlMethod::WithdrawHelp
            | ControlMethod::AnswerHelp
            | ControlMethod::RequestControl
            | ControlMethod::WaitForControl => Ok(()),
            ControlMethod::Move | ControlMethod::CursorPosition => {
                Err("a phone has no pointer; tap with left_click or swipe with left_click_drag")
            }
            ControlMethod::MouseDown | ControlMethod::MouseUp => Err(
                "left_mouse_down and left_mouse_up are not supported on a phone; swipe with left_click_drag, long-press with right_click",
            ),
            ControlMethod::HoldKey => Err("hold_key is not supported on a phone; use key"),
            ControlMethod::WaitForChange => {
                Err("wait_for_change is not supported on a phone; take a screenshot with computer")
            }
            ControlMethod::FinishDisplay => {
                Err("finish is not supported on a phone; call end_display when done")
            }
            ControlMethod::PlaceWindow
            | ControlMethod::SetDisposition
            | ControlMethod::WindowAccess => Err(
                "a phone has no Mac windows; place_window, set_disposition and window_access apply to Agent Displays",
            ),
            ControlMethod::WithdrawControlRequest => Err(
                "a Control Request on a phone can't be withdrawn; wait_for_control waits for the hand-back",
            ),
            ControlMethod::InputQueue => {
                Err("a phone takes input directly, never through the Input Queue")
            }
            ControlMethod::RecordStart | ControlMethod::RecordStop => {
                Err("record_display is not supported on a phone")
            }
            ControlMethod::GetDiagnostics
            | ControlMethod::CreateDisplay
            | ControlMethod::UseDisplay
            | ControlMethod::CancelWaitForChange
            | ControlMethod::CancelWaitForControl
            | ControlMethod::ReportContext
            | ControlMethod::FileReport
            | ControlMethod::ResetPermissions
            | ControlMethod::AgentReady
            | ControlMethod::AppNotesGet
            | ControlMethod::AppNotesSet
            | ControlMethod::AppNotesDelete => Ok(()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use strum::IntoEnumIterator as _;

    #[test]
    fn virtual_display_admits_every_operation() {
        for op in ControlMethod::iter() {
            assert_eq!(admit(DisplayKind::Virtual, op), Ok(()));
        }
    }

    #[test]
    fn user_display_refuses_virtual_only_and_recording_operations() {
        let refused = [
            (ControlMethod::MouseDown, "left_mouse_down"),
            (ControlMethod::MouseUp, "left_mouse_up"),
            (ControlMethod::LaunchApp, "open -a"),
            (ControlMethod::PlaceWindow, "place_window"),
            (ControlMethod::SetDisposition, "set_disposition"),
            (ControlMethod::FinishDisplay, "end_display"),
            (ControlMethod::RequestControl, "request_control"),
            (ControlMethod::WithdrawControlRequest, "request_control"),
            (ControlMethod::WindowAccess, "window_access"),
            (ControlMethod::RecordStart, "record_display"),
            (ControlMethod::RecordStop, "record_display"),
        ];
        for (op, expected_substr) in refused {
            let err = admit(DisplayKind::User, op).expect_err("must be refused on User Display");
            assert!(err.contains(expected_substr), "{op:?}: {err}");
        }
        for op in ControlMethod::iter() {
            let is_refused = refused.iter().any(|(r, _)| *r == op);
            assert_eq!(admit(DisplayKind::User, op).is_err(), is_refused, "{op:?}");
        }
    }

    #[test]
    fn phone_admits_touch_keys_tree_apps_and_help_only() {
        let admitted = [
            ControlMethod::EndDisplay,
            ControlMethod::Settle,
            ControlMethod::Screenshot,
            ControlMethod::Click,
            ControlMethod::Drag,
            ControlMethod::Scroll,
            ControlMethod::Type,
            ControlMethod::Key,
            ControlMethod::ListWindows,
            ControlMethod::WindowState,
            ControlMethod::ElementAction,
            ControlMethod::LaunchApp,
            ControlMethod::RequestHelp,
            ControlMethod::WithdrawHelp,
            ControlMethod::AnswerHelp,
            ControlMethod::RequestControl,
            ControlMethod::WaitForControl,
            // Not addressed to a display.
            ControlMethod::GetDiagnostics,
            ControlMethod::CreateDisplay,
            ControlMethod::UseDisplay,
            ControlMethod::CancelWaitForChange,
            ControlMethod::CancelWaitForControl,
            ControlMethod::ReportContext,
            ControlMethod::FileReport,
            ControlMethod::ResetPermissions,
            ControlMethod::AgentReady,
            ControlMethod::AppNotesGet,
            ControlMethod::AppNotesSet,
            ControlMethod::AppNotesDelete,
        ];
        for op in ControlMethod::iter() {
            let result = admit(DisplayKind::Phone, op);
            assert_eq!(result.is_ok(), admitted.contains(&op), "{op:?}: {result:?}");
        }
        let refused = admit(DisplayKind::Phone, ControlMethod::MouseDown).unwrap_err();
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
