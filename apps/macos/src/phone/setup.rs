//! Data-driven setup screen plans rendered by `ui/viewer.rs` (ADR 0037).

#![allow(dead_code)] // Wired by Phase 2 Track S and Phase 3b.

use gpui::SharedString;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupTone {
    Neutral,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupAction {
    Retry,
    OpenMirroring,
    StartWda,
    RestartAdb,
    RemoveEndpoint,
    RetryEndpoint,
    OpenCameraSettings,
    AskTrust,
    RevealDeveloperMode,
}

#[derive(Clone, Debug)]
pub(crate) struct SetupButton {
    pub id: &'static str,
    pub label: SharedString,
    pub action: SetupAction,
    pub primary: bool,
    pub busy: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct SetupPlan {
    /// Stable screen identifier (also the `debugShow` `phone-setup-<code>` suffix).
    pub code: &'static str,
    pub title: SharedString,
    pub steps: Vec<SharedString>,
    pub note: Option<SharedString>,
    /// Raw technical error detail (never translated).
    pub detail: Option<(String, SetupTone)>,
    pub progress: Option<f32>,
    pub actions: Vec<SetupButton>,
}
