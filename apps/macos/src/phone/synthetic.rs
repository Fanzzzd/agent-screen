//! Synthetic test-phone adapter for isolated debug/e2e testing (ADR 0037).
//!
//! Eliminates `is_test_phone` branches from `phone/mod.rs` by serving
//! `PhoneRoute::Synthetic` through the same [`PhoneDriver`] seam as real
//! device backends.

use super::driver::{Changed, PhoneDriver, PhoneError};
use super::setup::{SetupAction, SetupPlan, plan_for_route};
use super::{ActionOutput, DirectInput, PhoneAction, PhoneShot, frame, window};
use agent_screen_model::phone::{PhoneId, PhoneInfo, PhoneRoute};
use agent_screen_model::phone_caps::{PhoneCaps, base_caps};
use agent_screen_model::phone_tree::{PhoneNode, PhoneTree};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

#[derive(Default)]
struct TestPhones {
    devices: HashMap<PhoneId, PhoneInfo>,
    last_actions: HashMap<PhoneId, Vec<String>>,
    /// Keys each synthetic phone pressed, by canonical name, in order.
    last_keys: HashMap<PhoneId, Vec<String>>,
    /// Direct pointer and scroll events each synthetic phone received.
    last_direct: HashMap<PhoneId, Vec<String>>,
    /// Optional stand-in window target checked by `window::guard`.
    windows: HashMap<PhoneId, crate::model::WindowTarget>,
    /// Optional forced failure reason returned by every action/direct input.
    failures: HashMap<PhoneId, String>,
}

fn test_phones() -> &'static Mutex<TestPhones> {
    static TEST: OnceLock<Mutex<TestPhones>> = OnceLock::new();
    TEST.get_or_init(|| Mutex::new(TestPhones::default()))
}

/// Register a synthetic connected phone for isolated debug/e2e testing.
pub(crate) fn register_test_phone(
    mut info: PhoneInfo,
    window: Option<crate::model::WindowTarget>,
    fail: Option<String>,
) {
    info.route = PhoneRoute::Synthetic;
    let mut g = test_phones()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let id = info.id.clone();
    g.devices.insert(id.clone(), info);
    match window {
        Some(window) => g.windows.insert(id.clone(), window),
        None => g.windows.remove(&id),
    };
    match fail {
        Some(fail) => g.failures.insert(id, fail),
        None => g.failures.remove(&id),
    };
}

pub(crate) fn remove_test_phone(id: &str) {
    let mut g = test_phones()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    g.devices.remove(id);
    g.last_actions.remove(id);
    g.last_keys.remove(id);
    g.last_direct.remove(id);
    g.windows.remove(id);
    g.failures.remove(id);
}

/// What a synthetic phone received: its actions, the keys among them, and its
/// Viewer direct pointer and scroll input.
pub(crate) fn test_phone_record(id: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
    let g = test_phones()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let list = |m: &HashMap<PhoneId, Vec<String>>| m.get(id).cloned().unwrap_or_default();
    (
        list(&g.last_actions),
        list(&g.last_keys),
        list(&g.last_direct),
    )
}

fn test_phone_setup(id: &str) -> (Option<crate::model::WindowTarget>, Option<String>) {
    let g = test_phones()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (g.windows.get(id).copied(), g.failures.get(id).cloned())
}

pub(crate) fn is_test_phone(id: &str) -> bool {
    test_phones()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .devices
        .contains_key(id)
}

fn simulated_route(info: &PhoneInfo) -> PhoneRoute {
    PhoneRoute::default_for(info.platform, &info.serial)
}

pub(crate) struct SyntheticDriver;

impl PhoneDriver for SyntheticDriver {
    fn discover(&self) -> Vec<PhoneInfo> {
        test_phones()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .devices
            .values()
            .cloned()
            .collect()
    }

    fn caps(&self, info: &PhoneInfo) -> PhoneCaps {
        base_caps(simulated_route(info))
    }

    fn setup(&self, info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
        plan_for_route(simulated_route(info), info, retrying)
    }

    fn run_setup(
        &self,
        _info: &PhoneInfo,
        action: SetupAction,
        changed: Changed,
    ) -> Result<(), PhoneError> {
        match action {
            SetupAction::Retry | SetupAction::RetryEndpoint => {
                changed();
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn capture(&self, info: &PhoneInfo) -> Result<PhoneShot, PhoneError> {
        let (w, h) = info.screen_size;
        let png = frame::solid_test_png(w, h).map_err(PhoneError::failed)?;
        Ok(PhoneShot {
            png,
            width: w,
            height: h,
        })
    }

    fn ui_tree(&self, info: &PhoneInfo) -> Result<PhoneTree, PhoneError> {
        let (w, h) = (
            i32::try_from(info.screen_size.0).unwrap_or(i32::MAX),
            i32::try_from(info.screen_size.1).unwrap_or(i32::MAX),
        );
        Ok(PhoneTree {
            roots: vec![
                PhoneNode {
                    number: Some(1),
                    role: "button".into(),
                    label: Some("Continue".into()),
                    value: None,
                    resource_id: Some("btn_continue".into()),
                    bounds: [w / 4, h / 2 - 40, (w * 3) / 4, h / 2 + 40],
                    clickable: true,
                    scrollable: false,
                    editable: false,
                    password: false,
                    checked: None,
                    focused: false,
                    enabled: true,
                    children: Vec::new(),
                },
                PhoneNode {
                    number: Some(2),
                    role: "text_field".into(),
                    label: Some("Search".into()),
                    value: None,
                    resource_id: Some("search_input".into()),
                    bounds: [40, 140, w - 40, 220],
                    clickable: true,
                    scrollable: false,
                    editable: true,
                    password: false,
                    checked: None,
                    focused: false,
                    enabled: true,
                    children: Vec::new(),
                },
            ],
            total_numbered: 2,
        })
    }

    fn perform(&self, info: &PhoneInfo, action: &PhoneAction) -> Result<ActionOutput, PhoneError> {
        let (window, fail) = test_phone_setup(&info.id);
        if let Some(window) = window {
            window::guard(window).map_err(PhoneError::refused)?;
        }
        if let Some(fail) = fail {
            return Err(PhoneError::refused(fail));
        }
        {
            let mut g = test_phones()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g.last_actions
                .entry(info.id.clone())
                .or_default()
                .push(format!("{:?}", action.kind()));
            if let PhoneAction::Key(key) = action {
                g.last_keys
                    .entry(info.id.clone())
                    .or_default()
                    .push(key.as_str().into());
            }
        }
        Ok(ActionOutput {
            note: Some("executed on synthetic test phone".into()),
            apps: (*action == PhoneAction::ListApps).then(|| vec!["com.example.demo".into()]),
            shot: None,
        })
    }

    fn live_input(&self, info: &PhoneInfo, input: DirectInput) -> Result<(), PhoneError> {
        let (window, fail) = test_phone_setup(&info.id);
        if let Some(window) = window
            && matches!(input, DirectInput::PointerDown { .. })
        {
            window::guard(window).map_err(PhoneError::refused)?;
        }
        if let Some(fail) = fail {
            return Err(PhoneError::refused(fail));
        }
        let name = match input {
            DirectInput::PointerDown { .. } => "PointerDown",
            DirectInput::PointerDrag { .. } => "PointerDrag",
            DirectInput::PointerUp { .. } => "PointerUp",
            DirectInput::Scroll { .. } => "Scroll",
        };
        let mut g = test_phones()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.last_direct
            .entry(info.id.clone())
            .or_default()
            .push(name.into());
        Ok(())
    }

    fn release(&self, _id: &PhoneId) {}

    fn disconnect(&self, _id: &PhoneId) {}

    fn debug(&self) -> serde_json::Value {
        serde_json::json!({})
    }
}
