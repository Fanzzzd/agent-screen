//! Unit tests for the Windows GPUI desktop shell view-model, Takeover
//! enforcement, Input Queue approval actions, and sealed Autonomy Mode UI.

use super::state::{UiAction, UiTab, WindowsUiState, autonomy_mode_label};
use crate::core::WindowsCore;
use crate::core::semantic_mock::SemanticMockBackend;
use crate::i18n::{Lang, set_for_test};
use crate::win::capture::CapturedFrame;
use crate::win::ccd::ScreenRect;
use crate::win::windows::WindowInfo;
use agent_screen_mcp::protocol::ClickRequest;
use agent_screen_model::autonomy::Mode;
use serde_json::{Map, Value, json};
use std::sync::Arc;

fn map(val: Value) -> Map<String, Value> {
    match val {
        Value::Object(m) => m,
        _ => panic!("expected object"),
    }
}

fn click_params(display_id: u64, x: f64, y: f64, real_input: bool) -> Map<String, Value> {
    let req = ClickRequest {
        display_id: i64::try_from(display_id).expect("display_id"),
        x,
        y,
        button: "left".into(),
        count: 1,
        modifiers: Vec::new(),
        real_input,
        purpose: real_input.then(|| "test real input".into()),
        expect_seconds: real_input.then_some(3),
    };
    map(serde_json::to_value(req).expect("serialize click"))
}

fn setup_core_with_display() -> (Arc<SemanticMockBackend>, WindowsCore, u64) {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend(backend.clone());
    let created = core
        .dispatch(
            1,
            "createDisplay",
            &map(json!({ "client": "codex", "title": "UI Test", "sessionKey": "sess-ui", "width": 1280, "height": 720, "new": false })),
        )
        .expect("createDisplay");
    let display_id = created["displayId"].as_u64().expect("displayId");
    let bounds = core.ui_snapshot().displays[0].bounds;
    {
        let mut st = backend.state.lock();
        st.windows = vec![WindowInfo {
            hwnd: 500,
            pid: 42,
            title: "Editor".into(),
            class_name: "Chrome_WidgetWin_1".into(),
            bounds: ScreenRect::new(bounds.x + 20, bounds.y + 20, 800, 600),
            visible: true,
            minimized: false,
            cloaked: false,
        }];
        st.process_names
            .insert(42, r"C:\Program Files\Editor\editor.exe".into());
    }
    (backend, core, display_id)
}

#[test]
fn ui_state_starts_on_peek_when_driver_ready_and_setup_when_missing() {
    let (backend, core, display_id) = setup_core_with_display();
    let state = WindowsUiState::new(&core, UiTab::Peek);
    assert_eq!(state.tab, UiTab::Peek);
    assert_eq!(state.selected_display, Some(display_id));
    assert_eq!(state.snapshot.displays.len(), 1);
    assert_eq!(state.snapshot.displays[0].window_count, 1);

    backend.state.lock().fail_probe_driver = true;
    let state_missing = WindowsUiState::new(&core, UiTab::Peek);
    assert_eq!(state_missing.tab, UiTab::Setup);
    let checks = state_missing.diagnostic_checks();
    assert!(!checks[0].ok);
}

#[test]
fn takeover_toggle_blocks_agent_input_and_resumes_on_let_continue() {
    let (_backend, core, display_id) = setup_core_with_display();
    let mut ui = WindowsUiState::new(&core, UiTab::Peek);

    ui.apply_action(&core, UiAction::OpenViewer(display_id));
    assert_eq!(ui.tab, UiTab::Viewer);
    assert_eq!(ui.selected_display, Some(display_id));

    ui.apply_action(&core, UiAction::ToggleTakeover(display_id));
    assert!(core.is_takeover_active(display_id));
    assert!(ui.active_display().is_some_and(|d| d.takeover_active));

    // Agent pointer/keyboard actions are blocked while the user holds Takeover.
    let err = core
        .dispatch(1, "click", &click_params(display_id, 100.0, 100.0, false))
        .expect_err("click must be rejected during takeover");
    assert_eq!(err.code, "forbidden");
    assert!(err.message.contains("takeover"));

    // Read-only screenshot remains available so the agent can observe completion.
    assert!(
        core.dispatch(1, "screenshot", &map(json!({ "displayId": display_id })))
            .is_ok()
    );

    // Letting the agent continue clears Takeover and restores input delivery.
    ui.apply_action(&core, UiAction::ToggleTakeover(display_id));
    assert!(!core.is_takeover_active(display_id));
    assert!(
        core.dispatch(1, "click", &click_params(display_id, 100.0, 100.0, false))
            .is_ok()
    );
}

#[test]
fn approval_and_decline_actions_drive_input_queue() {
    let (_backend, core, display_id) = setup_core_with_display();
    let mut ui = WindowsUiState::new(&core, UiTab::Peek);

    // Request a guarded foreground click in Ask mode -> queues approval.
    let pending_err = core
        .dispatch(1, "click", &click_params(display_id, 100.0, 100.0, true))
        .expect_err("realInput click in Ask mode should queue");
    assert_eq!(pending_err.code, "input_pending");

    ui.sync(&core);
    assert!(ui.has_pending_approvals());
    assert_eq!(ui.queue().pending.len(), 1);
    let approval = ui.queue().approval;

    // Approve from UI -> retry succeeds immediately.
    ui.apply_action(&core, UiAction::ApproveInputQueue(approval));
    assert!(ui.last_error.is_none());
    assert!(
        core.dispatch(1, "click", &click_params(display_id, 100.0, 100.0, true))
            .is_ok()
    );

    // Queue another request and decline it via Not Now.
    core.notify_user_input();
    let _ = core
        .dispatch(1, "click", &click_params(display_id, 120.0, 120.0, true))
        .expect_err("second realInput click should queue after interrupt");
    ui.sync(&core);
    assert!(ui.has_pending_approvals());
    let next_approval = ui.queue().approval;
    ui.apply_action(&core, UiAction::DeclineInputQueue(next_approval));
    assert!(!ui.has_pending_approvals());
}

#[test]
fn autonomy_mode_switches_seal_to_store_and_stop_resets_to_ask() {
    let (_backend, core, _display_id) = setup_core_with_display();
    let mut ui = WindowsUiState::new(&core, UiTab::Setup);
    assert_eq!(ui.queue().mode, Mode::Ask);

    ui.apply_action(&core, UiAction::SetAutonomyMode(Mode::Auto));
    assert_eq!(ui.queue().mode, Mode::Auto);
    assert!(ui.last_error.is_none());

    ui.apply_action(&core, UiAction::SetAutonomyMode(Mode::Yolo));
    assert_eq!(ui.queue().mode, Mode::Yolo);

    ui.apply_action(&core, UiAction::StopAutonomy);
    assert_eq!(ui.queue().mode, Mode::Ask);
}

#[test]
fn frame_cache_prunes_when_display_is_ended_from_ui() {
    let (_backend, core, display_id) = setup_core_with_display();
    let mut ui = WindowsUiState::new(&core, UiTab::Peek);

    let frame = CapturedFrame {
        width: 2,
        height: 2,
        bgra: vec![
            0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 255, 255, 255, 255,
        ],
    };
    let png = frame.encode_png().expect("encode png");
    ui.store_frame(display_id, 2, 2, png);
    assert!(ui.frames.contains_key(&display_id));
    assert_eq!(ui.visible_frame_targets(), vec![display_id]);

    ui.apply_action(&core, UiAction::EndDisplay(display_id));
    assert!(ui.snapshot.displays.is_empty());
    assert!(!ui.frames.contains_key(&display_id));
    assert_eq!(ui.selected_display, None);
}

#[test]
fn ui_tab_parser_and_bilingual_mode_labels() {
    assert_eq!(UiTab::parse("peek"), Some(UiTab::Peek));
    assert_eq!(UiTab::parse("Viewer"), Some(UiTab::Viewer));
    assert_eq!(UiTab::parse("queue"), Some(UiTab::Approvals));
    assert_eq!(UiTab::parse("diagnostics"), Some(UiTab::Setup));
    assert_eq!(UiTab::parse("unknown"), None);

    set_for_test(Lang::En);
    assert_eq!(autonomy_mode_label(Mode::Ask), "Ask");
    assert_eq!(autonomy_mode_label(Mode::Auto), "Auto");
    assert_eq!(autonomy_mode_label(Mode::Yolo), "YOLO");

    set_for_test(Lang::ZhHans);
    assert_eq!(autonomy_mode_label(Mode::Ask), "询问");
    assert_eq!(autonomy_mode_label(Mode::Auto), "自动");
    assert_eq!(autonomy_mode_label(Mode::Yolo), "全自动 (YOLO)");
}
