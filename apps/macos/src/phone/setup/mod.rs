//! Data-driven setup screen plans rendered by `ui/viewer/`.
//!
//! All user-facing copy lives here via `t("EN", "ZH")` / `tf!(…)` while
//! `ui/viewer` renders any [`SetupPlan`] without backend-specific logic.

mod android;
mod coredevice;
mod ios_wda;
#[cfg(test)]
mod tests;
mod window;

pub(crate) use android::plan_for_android;
pub(crate) use coredevice::{plan_for_coredevice_stage, preview_plan};
pub(crate) use ios_wda::plan_for_ios_wda;
pub(crate) use window::{plan_for_mirroring, plan_for_simulator};

use crate::i18n::t;
use agent_screen_model::ios_coredevice::CdStage;
use agent_screen_model::phone::{PhoneInfo, PhoneRoute};
use gpui::SharedString;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupTone {
    Neutral,
    Secondary,
    Warning,
    #[expect(
        dead_code,
        reason = "the Viewer paints it, but no setup plan uses it yet"
    )]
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
    #[expect(
        dead_code,
        reason = "the Viewer handles it, but no setup plan offers it yet"
    )]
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

impl SetupPlan {
    /// An empty plan with just a code and title; callers fill in the rest.
    fn new(code: &'static str, title: impl Into<SharedString>) -> Self {
        Self {
            code,
            title: title.into(),
            steps: Vec::new(),
            note: None,
            detail: None,
            progress: None,
            actions: Vec::new(),
        }
    }
}

/// Retry and Remove for a remote endpoint (`IosWdaEndpoint`, `AdbEndpoint`).
fn remote_actions(retrying: bool) -> Vec<SetupButton> {
    vec![
        SetupButton {
            id: "setup-retry-remote",
            label: retry_label(retrying),
            action: SetupAction::RetryEndpoint,
            primary: true,
            busy: retrying,
        },
        SetupButton {
            id: "setup-remove-remote",
            label: t("Remove", "移除").into(),
            action: SetupAction::RemoveEndpoint,
            primary: false,
            busy: false,
        },
    ]
}

/// The secondary Reconnect button the local iOS routes offer.
fn reconnect_button(retrying: bool) -> SetupButton {
    SetupButton {
        id: "setup-reconnect",
        label: reconnect_label(retrying),
        action: SetupAction::Retry,
        primary: false,
        busy: retrying,
    }
}

fn retry_label(retrying: bool) -> SharedString {
    if retrying {
        t("Checking…", "正在检测…").into()
    } else {
        t("Retry Connection", "重试连接").into()
    }
}

fn reconnect_label(retrying: bool) -> SharedString {
    if retrying {
        t("Checking…", "正在检测…").into()
    } else {
        t("Reconnect", "重新连接").into()
    }
}

fn remote_detail(
    target_addr: String,
    status_note: Option<&str>,
    retrying: bool,
) -> (String, SetupTone) {
    if retrying {
        return (
            tf!("Checking {target_addr}…", "正在检测 {target_addr}…"),
            SetupTone::Neutral,
        );
    }
    if let Some(note) = status_note.map(str::trim).filter(|s| !s.is_empty()) {
        let text = if note.contains(&target_addr) {
            note.to_string()
        } else {
            format!("{target_addr}\n{note}")
        };
        (text, SetupTone::Warning)
    } else {
        (target_addr, SetupTone::Secondary)
    }
}

fn try_again_label(retrying: bool) -> SharedString {
    if retrying {
        t("Checking…", "正在检测…").into()
    } else {
        t("Try Again", "重试").into()
    }
}

fn mirroring_button(label: &str, primary: bool) -> SetupButton {
    SetupButton {
        id: "setup-open-mirroring",
        label: label.to_string().into(),
        action: SetupAction::OpenMirroring,
        primary,
        busy: false,
    }
}

fn try_again_button(retrying: bool) -> SetupButton {
    SetupButton {
        id: "setup-reconnect",
        label: try_again_label(retrying),
        action: SetupAction::Retry,
        primary: true,
        busy: retrying,
    }
}

fn non_empty(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Build a setup plan for a synthetic phone simulating `simulated_route`.
pub(crate) fn plan_for_route(
    simulated_route: PhoneRoute,
    info: &PhoneInfo,
    retrying: bool,
) -> Option<SetupPlan> {
    if info.available {
        return None;
    }
    let mut routed = info.clone();
    routed.route = simulated_route;
    match simulated_route {
        PhoneRoute::Adb | PhoneRoute::AdbEndpoint => plan_for_android(&routed, retrying),
        PhoneRoute::IosWda | PhoneRoute::IosWdaEndpoint => plan_for_ios_wda(&routed, retrying),
        PhoneRoute::IphoneMirroring => plan_for_mirroring(&routed, retrying),
        PhoneRoute::IosSimulator => plan_for_simulator(&routed, retrying),
        PhoneRoute::IosCoreDevice => plan_for_coredevice_stage(&CdStage::Checking, false, retrying),
        PhoneRoute::IosUsbPending => {
            plan_for_coredevice_stage(&CdStage::TrustNeeded { denied: false }, false, retrying)
        }
        PhoneRoute::Synthetic => None,
    }
}
