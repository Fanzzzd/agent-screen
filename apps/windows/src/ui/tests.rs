//! Unit tests for the Windows GPUI desktop shell view-model, Takeover
//! enforcement, Input Queue approval actions, and sealed Autonomy Mode UI.

use super::state::{
    UiAction, UiTab, WindowsUiState, active_displays_summary, autonomy_mode_label,
    render_image_from_bgra, window_count_label,
};
use crate::core::WindowsCore;
use crate::core::handover::Transfer;
use crate::core::semantic_mock::SemanticMockBackend;
use crate::i18n::{Lang, set_for_test};
use crate::win::capture::CapturedFrame;
use crate::win::ccd::ScreenRect;
use crate::win::input::{LoanCancel, LoanPermit};
use crate::win::windows::WindowInfo;
use agent_screen_mcp::protocol::ClickRequest;
use agent_screen_model::autonomy::Mode;
use agent_screen_store::Store;
use agent_screen_store::seal::{Check, SEAL_LEN, Sealer};
use agent_screen_ui::Assets;
use gpui::AssetSource as _;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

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

struct FailingWriteSealer {
    fail_seals: AtomicBool,
    retire_calls: AtomicUsize,
}

impl FailingWriteSealer {
    fn new() -> Self {
        Self {
            fail_seals: AtomicBool::new(false),
            retire_calls: AtomicUsize::new(0),
        }
    }
}

impl Sealer for FailingWriteSealer {
    fn seal(&self, _domain: &str, _payload: &[u8]) -> Option<Vec<u8>> {
        if self.fail_seals.load(Ordering::Acquire) {
            None
        } else {
            Some(vec![7u8; SEAL_LEN])
        }
    }

    fn check(&self, _domain: &str, _payload: &[u8], _seal: &[u8]) -> Check {
        if self.retire_calls.load(Ordering::Acquire) == 0 {
            Check::Good
        } else {
            Check::Stale
        }
    }

    fn retire(&self, _domain: &str) -> bool {
        self.retire_calls.fetch_add(1, Ordering::AcqRel);
        true
    }
}

#[test]
fn ui_state_starts_on_peek_when_driver_ready_and_setup_when_missing() {
    let (backend, core, display_id) = setup_core_with_display();
    let state = WindowsUiState::new(&core, UiTab::Peek);
    assert_eq!(state.tab, UiTab::Peek);
    assert_eq!(state.selected_display, Some(display_id));
    let shown = state.active_display().unwrap();
    assert_eq!(shown.label, "UI Test");
    assert_eq!(shown.client, "codex");
    assert_eq!(state.snapshot.displays.len(), 1);
    assert_eq!(state.snapshot.displays[0].window_count, 1);

    backend.state.lock().fail_probe_driver = true;
    let state_missing = WindowsUiState::new(&core, UiTab::Peek);
    assert_eq!(state_missing.tab, UiTab::Setup);
    let checks = state_missing.diagnostic_checks();
    assert!(!checks[0].ok);
}

#[test]
fn takeover_blocks_agent_input_revokes_open_grant_and_resumes_on_let_continue() {
    let (_backend, core, display_id) = setup_core_with_display();
    let mut ui = WindowsUiState::new(&core, UiTab::Peek);

    // Open a user Input Queue grant on display_id first.
    let _ = core
        .dispatch(1, "click", &click_params(display_id, 100.0, 100.0, true))
        .expect_err("realInput click should queue");
    let _ = ui.sync(&core);
    let approval = ui.queue().approval;
    let reviewed_ids: Vec<u64> = ui.queue().pending.iter().map(|i| i.request_id).collect();
    let _ = ui.apply_action(
        &core,
        UiAction::ApproveInputQueue {
            approval,
            reviewed_ids,
        },
    );
    assert!(ui.queue().grant_open);

    let _ = ui.apply_action(&core, UiAction::OpenViewer(display_id));
    assert_eq!(ui.tab, UiTab::Viewer);
    assert_eq!(ui.selected_display, Some(display_id));

    // Enabling Takeover must immediately revoke the open grant and block input.
    let _ = ui.apply_action(&core, UiAction::SetTakeover(display_id, true));
    assert!(core.is_takeover_active(display_id));
    let _ = ui.apply_action(&core, UiAction::SetTakeover(display_id, true));
    assert!(
        core.is_takeover_active(display_id),
        "replaying Pause must not resume input"
    );
    assert!(ui.active_display().is_some_and(|d| d.takeover_active));
    assert!(
        !ui.queue().grant_open,
        "takeover must revoke existing open grant"
    );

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

    // Letting the agent continue clears Takeover without reviving the revoked grant.
    let _ = ui.apply_action(&core, UiAction::SetTakeover(display_id, false));
    assert!(!core.is_takeover_active(display_id));
    assert!(!ui.queue().grant_open);
    let retry_err = core
        .dispatch(1, "click", &click_params(display_id, 100.0, 100.0, true))
        .expect_err("revoked grant must not survive takeover toggle");
    assert_eq!(retry_err.code, "input_pending");
    assert!(
        core.dispatch(1, "click", &click_params(display_id, 100.0, 100.0, false))
            .is_ok()
    );
}

#[test]
fn loan_permit_wait_is_immediately_interrupted_on_cancel() {
    let cancel = LoanCancel::new();
    let permit = LoanPermit::new_authorized_with_cancel(7, cancel.clone());
    let trigger = cancel;
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(25));
        trigger.trigger();
    });
    let start = Instant::now();
    let interrupted = permit.wait_or_cancel(Duration::from_secs(10));
    handle.join().expect("trigger thread");
    assert!(interrupted);
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "hold_key sleep must wake immediately on Takeover/Stop cancellation"
    );
}

#[test]
fn takeover_right_after_loan_admission_cancels_minted_permit() {
    let (_backend, core, display_id) = setup_core_with_display();
    let disp_i64 = i64::try_from(display_id).expect("display_id");

    // Enqueue and approve a foreground loan on display_id.
    let err = core
        .admit_test_foreground_permit(1, disp_i64, 42, "hold_key:a")
        .expect_err("first request in Ask mode queues");
    assert_eq!(err.code, "input_pending");
    let snap = core.ui_snapshot().queue;
    let ids: Vec<u64> = snap.pending.iter().map(|i| i.request_id).collect();
    assert!(core.allow_input_queue_reviewed(snap.approval, &ids));

    // Admission mints the permit under `queue_state` lock, then releases the lock.
    let permit = core
        .admit_test_foreground_permit(1, disp_i64, 42, "hold_key:a")
        .expect("approved foreground loan must admit");
    assert!(!permit.is_cancelled());

    // Interleaving: Takeover runs immediately after admission returns and BEFORE
    // the input backend executes `op(&permit)`.
    core.set_takeover(display_id, true)
        .expect("set_takeover succeeds");

    assert!(
        permit.is_cancelled(),
        "permit minted under admission lock must observe Takeover fired right after admission"
    );
    let start = Instant::now();
    assert!(permit.wait_or_cancel(Duration::from_secs(10)));
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn approval_and_decline_require_every_affected_request_to_be_reviewed() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend(backend.clone());
    let mut display_ids = Vec::new();
    for conn in 1..=4u64 {
        let created = core
            .dispatch(
                conn,
                "createDisplay",
                &map(json!({
                    "client": "codex",
                    "title": format!("Agent {conn}"),
                    "sessionKey": format!("sess-ui-{conn}"),
                    "width": 1280,
                    "height": 720,
                    "new": true
                })),
            )
            .expect("createDisplay");
        let display_id = created["displayId"].as_u64().expect("displayId");
        display_ids.push((conn, display_id));
    }
    {
        let snapshot = core.ui_snapshot();
        let mut st = backend.state.lock();
        st.windows.clear();
        for (idx, disp) in snapshot.displays.iter().enumerate() {
            let pid = 100 + u32::try_from(idx).expect("idx");
            st.windows.push(WindowInfo {
                hwnd: 500 + u64::try_from(idx).expect("idx"),
                pid,
                title: format!("Editor {idx}"),
                class_name: "Chrome_WidgetWin_1".into(),
                bounds: ScreenRect::new(disp.bounds.x + 20, disp.bounds.y + 20, 800, 600),
                visible: true,
                minimized: false,
                cloaked: false,
            });
            st.process_names
                .insert(pid, r"C:\Program Files\Editor\editor.exe".into());
        }
    }

    let mut ui = WindowsUiState::new(&core, UiTab::Peek);

    // Enqueue 4 foreground requests across 4 distinct agent displays so >3 are pending.
    for &(conn, display_id) in &display_ids {
        let err = core
            .dispatch(conn, "click", &click_params(display_id, 100.0, 100.0, true))
            .expect_err("realInput click in Ask mode should queue");
        assert_eq!(err.code, "input_pending");
    }

    let _ = ui.sync(&core);
    assert!(ui.has_pending_approvals());
    assert_eq!(ui.queue().pending.len(), 4);
    let approval = ui.queue().approval;
    let all_ids: Vec<u64> = ui.queue().pending.iter().map(|i| i.request_id).collect();
    let partial_ids = all_ids[..3].to_vec();

    // Approving or declining with only 3 of 4 reviewed IDs must fail closed.
    let _ = ui.apply_action(
        &core,
        UiAction::ApproveInputQueue {
            approval,
            reviewed_ids: partial_ids.clone(),
        },
    );
    assert!(ui.last_error.is_some());
    assert_eq!(ui.queue().pending.len(), 4);

    let _ = ui.apply_action(
        &core,
        UiAction::DeclineInputQueue {
            approval,
            reviewed_ids: partial_ids,
        },
    );
    assert!(ui.last_error.is_some());
    assert_eq!(ui.queue().pending.len(), 4);

    // Reviewing all 4 IDs approves the batch cleanly.
    let _ = ui.apply_action(
        &core,
        UiAction::ApproveInputQueue {
            approval,
            reviewed_ids: all_ids,
        },
    );
    assert!(ui.last_error.is_none());
    let (first_conn, first_display) = display_ids[0];
    assert!(
        core.dispatch(
            first_conn,
            "click",
            &click_params(first_display, 100.0, 100.0, true)
        )
        .is_ok()
    );

    // Queue another request and decline it with its full reviewed ID list.
    core.notify_user_input();
    let _ = core
        .dispatch(
            first_conn,
            "click",
            &click_params(first_display, 180.0, 120.0, true),
        )
        .expect_err("second realInput click should queue after interrupt");
    let _ = ui.sync(&core);
    assert!(ui.has_pending_approvals());
    let next_approval = ui.queue().approval;
    let next_ids: Vec<u64> = ui.queue().pending.iter().map(|i| i.request_id).collect();
    let _ = ui.apply_action(
        &core,
        UiAction::DeclineInputQueue {
            approval: next_approval,
            reviewed_ids: next_ids,
        },
    );
    assert!(ui.last_error.is_none());
    assert!(!ui.has_pending_approvals());
}

#[test]
fn autonomy_mode_switches_seal_to_store_and_stop_retires_seal_on_write_failure() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let sealer = Arc::new(FailingWriteSealer::new());
    let core = WindowsCore::with_store_and_sealer(Store::open_in_memory(), sealer.clone(), backend);
    let mut ui = WindowsUiState::new(&core, UiTab::Setup);
    assert_eq!(ui.queue().mode, Mode::Ask);

    let _ = ui.apply_action(&core, UiAction::SetAutonomyMode(Mode::Auto));
    assert_eq!(ui.queue().mode, Mode::Auto);
    assert!(ui.last_error.is_none());

    let _ = ui.apply_action(&core, UiAction::SetAutonomyMode(Mode::Yolo));
    assert_eq!(ui.queue().mode, Mode::Yolo);

    // Simulate sealed persistence failure during Stop Autonomy: in-memory mode
    // resets to Ask, the stored seal domain is retired, and the UI surfaces an error.
    sealer.fail_seals.store(true, Ordering::Release);
    let _ = ui.apply_action(&core, UiAction::StopAutonomy);
    assert_eq!(ui.queue().mode, Mode::Ask);
    assert_eq!(sealer.retire_calls.load(Ordering::Acquire), 1);
    assert!(ui.last_error.is_some());
    assert!(ui.last_notice.is_none());
}

#[test]
fn frame_cache_evicts_replaced_unknown_and_ended_display_render_images() {
    let (_backend, core, display_id) = setup_core_with_display();
    let mut ui = WindowsUiState::new(&core, UiTab::Peek);

    let make_image = || {
        let frame = CapturedFrame {
            width: 2,
            height: 2,
            bgra: vec![
                0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 255, 255, 255, 255,
            ],
        };
        render_image_from_bgra(frame.width, frame.height, frame.bgra).expect("render image")
    };

    let first = make_image();
    assert!(
        ui.store_frame(display_id, 2, 2, Arc::clone(&first))
            .is_none()
    );
    assert!(ui.frames.contains_key(&display_id));
    assert_eq!(ui.visible_frame_targets(), vec![display_id]);

    // Replacing a frame returns the prior RenderImage for immediate GPU eviction.
    let second = make_image();
    let replaced = ui
        .store_frame(display_id, 2, 2, Arc::clone(&second))
        .expect("replaced frame must be evicted");
    assert_eq!(replaced.id, first.id);

    // Unknown displays return the image immediately without retaining it.
    let orphan = make_image();
    let rejected = ui
        .store_frame(999_999, 2, 2, Arc::clone(&orphan))
        .expect("unknown display frame must be evicted immediately");
    assert_eq!(rejected.id, orphan.id);

    // Ending a display returns its cached RenderImage for GPU eviction.
    core.end_display_from_ui(display_id).unwrap();
    let evicted = ui.sync(&core);
    assert_eq!(evicted.len(), 1);
    assert_eq!(evicted[0].id, second.id);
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
    assert_eq!(autonomy_mode_label(Mode::Yolo), "YOLO");
}

#[test]
fn yolo_confirmation_flow_and_pluralized_summaries() {
    let (_backend, core, _display_id) = setup_core_with_display();
    let mut ui = WindowsUiState::new(&core, UiTab::Setup);
    assert!(!ui.confirming_yolo);
    assert_eq!(ui.queue().mode, Mode::Ask);

    let _ = ui.apply_action(&core, UiAction::RequestYoloConfirm);
    assert!(ui.confirming_yolo);
    assert_eq!(ui.queue().mode, Mode::Ask);

    let _ = ui.apply_action(&core, UiAction::CancelYoloConfirm);
    assert!(!ui.confirming_yolo);
    assert_eq!(ui.queue().mode, Mode::Ask);

    let _ = ui.apply_action(&core, UiAction::RequestYoloConfirm);
    let _ = ui.apply_action(&core, UiAction::ConfirmYolo);
    assert!(!ui.confirming_yolo);
    assert_eq!(ui.queue().mode, Mode::Yolo);

    let _ = ui.apply_action(&core, UiAction::DismissNotice);
    assert!(ui.last_notice.is_none());
    assert!(ui.last_error.is_none());

    set_for_test(Lang::En);
    assert_eq!(active_displays_summary(0), "No active virtual displays");
    assert_eq!(active_displays_summary(1), "1 virtual display active");
    assert_eq!(active_displays_summary(3), "3 virtual displays active");
    assert_eq!(window_count_label(1), "1 window");
    assert_eq!(window_count_label(2), "2 windows");

    set_for_test(Lang::ZhHans);
    assert_eq!(active_displays_summary(1), "当前 1 个虚拟显示器运行中");
    assert_eq!(window_count_label(1), "1 个窗口");
}

#[test]
fn embedded_svg_assets_load_all_shell_icons() {
    let icons = [
        "icons/alert.svg",
        "icons/autonomy.svg",
        "icons/bell.svg",
        "icons/check.svg",
        "icons/chevron-right.svg",
        "icons/clients.svg",
        "icons/close.svg",
        "icons/display.svg",
        "icons/hand.svg",
        "icons/lock.svg",
        "icons/overview.svg",
        "icons/play.svg",
        "icons/pointer.svg",
        "icons/stop.svg",
        "icons/tiles.svg",
    ];
    for path in icons {
        let bytes = Assets
            .load(path)
            .expect("asset load")
            .expect("icon bytes present");
        assert!(!bytes.is_empty(), "icon {path} must be non-empty");
    }
    assert!(Assets.load("icons/missing.svg").unwrap().is_none());
}
#[test]
fn handovers_return_to_the_same_bounds_on_take_back_end_disconnect_and_quit() {
    for exit in ["manual", "ui", "agent", "disconnect", "quit"] {
        let (backend, core, id) = setup_core_with_display();
        let original = ScreenRect::new(37, 50, 1480, 880);
        backend.state.lock().windows[0].bounds = original;
        let give = core
            .transfer_candidates(id, Transfer::Give)
            .unwrap()
            .remove(0);
        core.transfer_window(id, Transfer::Give, &give).unwrap();
        let back = core
            .transfer_candidates(id, Transfer::TakeBack)
            .unwrap()
            .remove(0);
        assert_ne!(back.bounds, original);
        assert!(core.transfer_window(id, Transfer::Give, &give).is_err());
        match exit {
            "manual" => core.transfer_window(id, Transfer::TakeBack, &back).unwrap(),
            "ui" => core.end_display_from_ui(id).unwrap(),
            "agent" => {
                core.dispatch(1, "endDisplay", &map(json!({"displayId":id})))
                    .unwrap();
            }
            "disconnect" => core.release_connection(1),
            _ => drop(core),
        }
        assert_eq!(backend.state.lock().windows[0].bounds, original, "{exit}");
    }
}

#[test]
fn give_rechecks_identity_scope_and_privilege_before_moving_anything() {
    let (backend, core, id) = setup_core_with_display();
    let home = ScreenRect::new(40, 50, 900, 500);
    backend.state.lock().windows[0].bounds = home;
    let give = core
        .transfer_candidates(id, Transfer::Give)
        .unwrap()
        .remove(0);
    backend.state.lock().elevated_pids.insert(give.pid);
    assert!(core.transfer_window(id, Transfer::Give, &give).is_err());
    backend.state.lock().elevated_pids.clear();
    backend.state.lock().windows[0].title = "Another document".into();
    assert!(core.transfer_window(id, Transfer::Give, &give).is_err());
    backend.state.lock().windows[0] = give.clone();
    core.transfer_window(id, Transfer::Give, &give).unwrap();
    backend.state.lock().windows[0].pid = 43;
    let replacement = backend.state.lock().windows[0].bounds;
    core.release_connection(1);
    assert_eq!(backend.state.lock().windows[0].bounds, replacement);
}

#[test]
fn take_back_invalidates_pending_input_on_the_changed_display() {
    let (backend, core, id) = setup_core_with_display();
    let back = core
        .transfer_candidates(id, Transfer::TakeBack)
        .unwrap()
        .remove(0);
    let err = core
        .dispatch(1, "click", &click_params(id, 100., 100., true))
        .unwrap_err();
    assert_eq!(err.code, "input_pending");
    let before = core.ui_snapshot().queue;
    assert_eq!(before.pending.len(), 1);
    backend.state.lock().reject_placement = Some(back.hwnd);
    assert!(core.transfer_window(id, Transfer::TakeBack, &back).is_err());
    assert_eq!(core.ui_snapshot().queue.pending, before.pending);
    backend.state.lock().reject_placement = None;
    core.transfer_window(id, Transfer::TakeBack, &back).unwrap();
    let after = core.ui_snapshot().queue;
    assert!(after.pending.is_empty());
    assert_ne!(before.approval, after.approval);
    assert!(!core.allow_input_queue_reviewed(before.approval, &[before.pending[0].request_id]));
}

#[test]
fn windows_that_look_the_same_have_different_choices() {
    set_for_test(Lang::En);
    let window = |hwnd, title: &str, bounds| WindowInfo {
        hwnd,
        pid: 42,
        title: title.into(),
        class_name: "Notepad".into(),
        bounds,
        visible: true,
        minimized: false,
        cloaked: false,
    };
    let full = ScreenRect::new(0, 0, 1920, 1080);
    let part = ScreenRect::new(40, 50, 900, 500);
    let list = [
        (window(1, "Untitled", full), "notepad"),
        (window(2, "Untitled", full), "notepad"),
        (window(3, "Untitled", part), "notepad"),
        (window(4, "Untitled", full), "paint"),
        (window(5, "Report", full), "notepad"),
    ];
    let untitled = vec![(window(6, " ", full), "notepad".to_owned())];
    assert_eq!(super::picker::choices(untitled)[0].title, "Untitled window");
    let list = list.map(|(w, app)| (w, app.to_owned())).to_vec();
    let details: Vec<_> = super::picker::choices(list)
        .into_iter()
        .map(|c| c.detail)
        .collect();
    assert_eq!(
        details,
        [
            "notepad · 1920 × 1080 · 0, 0 · 1 from the front",
            "notepad · 1920 × 1080 · 0, 0 · 2 from the front",
            "notepad · 900 × 500 · 40, 50",
            "paint",
            "notepad",
        ]
    );
}
