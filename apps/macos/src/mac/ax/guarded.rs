//! The one guarded write into another app: App Turn, then the guard, then the AX call.

use super::actions::Action;
use super::ffi::pid_of;
use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{CFString, CFType};

/// How a guarded write ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// The app accepted the write.
    Done,
    /// The element lacks or refuses the attribute or action: nothing ran.
    NotTaken(AXError),
    /// The guard said no after the App Turn was taken: nothing was sent.
    Aborted,
    /// The process's App Turn could not be had: nothing was sent.
    Busy,
    /// The app reported an error, as Failure or `CannotComplete`, or answered
    /// late: the write may have applied or not.
    Unsure(AXError),
}

impl Outcome {
    fn from_answer(error: AXError) -> Self {
        match error {
            AXError::Success => Self::Done,
            AXError::ActionUnsupported
            | AXError::AttributeUnsupported
            | AXError::IllegalArgument
            | AXError::InvalidUIElement
            | AXError::NoValue => Self::NotTaken(error),
            error => Self::Unsure(error),
        }
    }

    /// The app's raw answer, `CannotComplete` for a missed App Turn, and
    /// `None` when the guard aborted the write.
    pub(super) fn answer(self) -> Option<AXError> {
        match self {
            Self::Done => Some(AXError::Success),
            Self::NotTaken(error) | Self::Unsure(error) => Some(error),
            Self::Busy => Some(AXError::CannotComplete),
            Self::Aborted => None,
        }
    }

    /// What the app answered; `None` when nothing was sent.
    pub(super) fn action(self) -> Option<Action> {
        match self {
            Self::Done => Some(Action::Done),
            Self::NotTaken(_) => Some(Action::NotTaken),
            Self::Unsure(error) => Some(Action::Unsure(error)),
            Self::Aborted | Self::Busy => None,
        }
    }

    /// Whether the app succeeded; `None` when nothing was sent.
    pub(super) fn succeeded(self) -> Option<bool> {
        self.action().map(|action| action == Action::Done)
    }
}

/// Take the process's App Turn (ADR 0030), then let `attempt` check its guard
/// and make the AX call, returning `None` to abort before anything is sent.
/// From a display's input thread this takes the turn; from elsewhere it waits
/// out a real-input loan.
pub(super) fn guarded(element: &AXUIElement, attempt: impl FnOnce() -> Option<AXError>) -> Outcome {
    let Some(pid) = pid_of(element) else {
        return Outcome::NotTaken(AXError::InvalidUIElement);
    };
    if !crate::mac::app_turn::take(pid, agent_screen_model::app_turn::What::Pointer) {
        log::debug!("App Turn of {pid} not taken: guarded write skipped");
        return Outcome::Busy;
    }
    attempt().map_or(Outcome::Aborted, Outcome::from_answer)
}

/// `guarded`, with a plain guard re-checked after the App Turn.
pub(super) fn guarded_if(
    element: &AXUIElement,
    allowed: impl FnOnce() -> bool,
    write: impl FnOnce() -> AXError,
) -> Outcome {
    guarded(element, || allowed().then(write))
}

/// Set an attribute in the process's App Turn when `allowed` still holds.
pub(super) fn write_attribute(
    element: &AXUIElement,
    name: &str,
    value: &CFType,
    allowed: impl FnOnce() -> bool,
) -> Outcome {
    let name = CFString::from_str(name);
    // SAFETY: `name` and `value` are live CF objects and the element is live; a busy or gone app
    // only makes the request return an error.
    guarded_if(element, allowed, || unsafe {
        element.set_attribute_value(&name, value)
    })
}

/// Perform an action in the process's App Turn when `allowed` still holds.
pub(super) fn write_action(
    element: &AXUIElement,
    action: &str,
    allowed: impl FnOnce() -> bool,
) -> Outcome {
    let action = CFString::from_str(action);
    // SAFETY: the action name is a live CFString and the element is live; a busy or gone app only
    // makes the request return an error.
    guarded_if(element, allowed, || unsafe {
        element.perform_action(&action)
    })
}
