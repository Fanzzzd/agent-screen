//! Internal seam shared by every phone backend adapter (ADR 0037).

use super::setup::{SetupAction, SetupPlan};
use super::{ActionOutput, ActionRequest, DirectInput, PhoneShot};
use agent_screen_model::phone::{PhoneId, PhoneInfo};
use agent_screen_model::phone_caps::PhoneCaps;
use agent_screen_model::phone_tree::PhoneTree;
use std::fmt;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PhoneErrorKind {
    Unsupported,
    NeedsSetup,
    Refused,
    Gone,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PhoneError {
    pub kind: PhoneErrorKind,
    pub message: String,
}

impl PhoneError {
    pub(crate) fn new(kind: PhoneErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub(crate) fn unsupported(message: impl Into<String>) -> Self {
        Self::new(PhoneErrorKind::Unsupported, message)
    }

    pub(crate) fn needs_setup(message: impl Into<String>) -> Self {
        Self::new(PhoneErrorKind::NeedsSetup, message)
    }

    pub(crate) fn refused(message: impl Into<String>) -> Self {
        Self::new(PhoneErrorKind::Refused, message)
    }

    #[allow(dead_code)]
    pub(crate) fn gone(message: impl Into<String>) -> Self {
        Self::new(PhoneErrorKind::Gone, message)
    }

    pub(crate) fn failed(message: impl Into<String>) -> Self {
        Self::new(PhoneErrorKind::Failed, message)
    }
}

impl fmt::Display for PhoneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<String> for PhoneError {
    fn from(message: String) -> Self {
        Self::failed(message)
    }
}

impl From<&str> for PhoneError {
    fn from(message: &str) -> Self {
        Self::failed(message)
    }
}

impl From<PhoneError> for String {
    fn from(err: PhoneError) -> Self {
        err.message
    }
}

pub(crate) type Changed = Arc<dyn Fn() + Send + Sync>;

pub(crate) trait PhoneDriver: Send + Sync + 'static {
    /// Blocking, off the main thread. Reads only: never pairs, mounts, or starts a helper.
    fn discover(&self) -> Vec<PhoneInfo>;
    /// No I/O; main thread. What this connection can do now.
    fn caps(&self, info: &PhoneInfo) -> PhoneCaps;
    /// No I/O; main thread. `None` means the phone is live.
    fn setup(&self, info: &PhoneInfo, retrying: bool) -> Option<SetupPlan>;
    /// Returns at once; work runs in the background and calls `changed` on every state change.
    fn run_setup(
        &self,
        info: &PhoneInfo,
        action: SetupAction,
        changed: Changed,
    ) -> Result<(), PhoneError>;
    /// Blocking screenshot capture.
    fn capture(&self, info: &PhoneInfo) -> Result<PhoneShot, PhoneError>;
    /// Blocking accessibility tree capture.
    fn ui_tree(&self, info: &PhoneInfo) -> Result<PhoneTree, PhoneError>;
    /// Blocking agent/viewer action execution. Post-action screenshots are taken once in `hub::perform`.
    fn perform(&self, info: &PhoneInfo, req: &ActionRequest) -> Result<ActionOutput, PhoneError>;
    /// Viewer pointer and wheel events. Never blocks on the device for `Live` routes.
    fn live_input(&self, info: &PhoneInfo, input: DirectInput) -> Result<(), PhoneError>;
    /// The agent detached or the Viewer closed: lift presses, drop leases.
    fn release(&self, id: &PhoneId);
    /// The phone is gone: stop helpers, end worker threads.
    fn disconnect(&self, id: &PhoneId);
    /// This driver's contribution to `debugPhones`.
    fn debug(&self) -> serde_json::Value;
}
