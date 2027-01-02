use super::backend::HostBackend;
use super::*;
use crate::win::background::{Gate, PostedInput};
use crate::win::capture::{CaptureCapabilities, CaptureError, CapturedFrame};
use crate::win::ccd::{ActiveDisplay, CcdError, ScreenRect};
use crate::win::sudovda::{
    AdapterLuid, EXPECTED_PROTOCOL, ProtocolVersion, SudoVdaError, VirtualDisplayAddOut,
    VirtualDisplayAddParams, VirtualDisplayWatchdog, WinGuid,
};
use crate::win::windows::{KeyChord, MouseButton, Placement, WindowError, WindowInfo};
use agent_screen_mcp::protocol::{
    ClickRequest, CreateDisplayRequest, DisplayOnlyRequest, KeyRequest, ListWindowsRequest,
    PlaceWindowRequest, TypeRequest,
};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

#[derive(Default)]
pub(crate) struct MockState {
    pub(crate) ccd_displays: Vec<ActiveDisplay>,
    pub(crate) windows: Vec<WindowInfo>,
    pub(crate) removed_guids: Vec<WinGuid>,
    pub(crate) placed_calls: Vec<(u64, ScreenRect)>,
    pub(crate) click_calls: Vec<(u64, i32, i32, MouseButton, u8)>,
    pub(crate) text_calls: Vec<(u64, String)>,
    pub(crate) key_calls: Vec<(u64, KeyChord)>,
    pub(crate) capture_calls: Vec<ScreenRect>,
    pub(crate) scripted_frames: VecDeque<CapturedFrame>,
    pub(crate) next_target: u32,
}

type HookFn = Box<dyn Fn() + Send + Sync>;

pub(crate) struct MockBackend {
    pub(crate) state: Mutex<MockState>,
    pub(crate) on_ccd_query: Mutex<Option<HookFn>>,
    pub(crate) on_add_display: Mutex<Option<HookFn>>,
    pub(crate) on_list_windows: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    pub(crate) fail_ccd_query: AtomicBool,
    pub(crate) fail_ccd_position: AtomicBool,
    pub(crate) fail_remove_once: AtomicBool,
    pub(crate) fail_remove_always: AtomicBool,
    pub(crate) fail_ping: AtomicBool,
    pub(crate) ping_count: AtomicU32,
}

impl MockBackend {
    pub(crate) fn with_primary_monitor() -> Arc<Self> {
        let primary = ActiveDisplay {
            adapter_luid: AdapterLuid {
                low_part: 1,
                high_part: 0,
            },
            source_id: 0,
            target_id: 10,
            device_name: r"\\.\DISPLAY1".into(),
            friendly_name: "Primary".into(),
            bounds: ScreenRect::new(0, 0, 2560, 1440),
            primary: true,
            refresh_hz: 60,
        };
        let user_win = WindowInfo {
            hwnd: 1001,
            pid: 500,
            title: "User Browser".into(),
            class_name: "Chrome_WidgetWin_1".into(),
            bounds: ScreenRect::new(100, 100, 1200, 800),
            visible: true,
            minimized: false,
            cloaked: false,
        };
        Arc::new(Self {
            state: Mutex::new(MockState {
                ccd_displays: vec![primary],
                windows: vec![user_win],
                next_target: 100,
                ..MockState::default()
            }),
            on_ccd_query: Mutex::new(None),
            on_add_display: Mutex::new(None),
            on_list_windows: Mutex::new(None),
            fail_ccd_query: AtomicBool::new(false),
            fail_ccd_position: AtomicBool::new(false),
            fail_remove_once: AtomicBool::new(false),
            fail_remove_always: AtomicBool::new(false),
            fail_ping: AtomicBool::new(false),
            ping_count: AtomicU32::new(0),
        })
    }

    pub(crate) fn add_window(&self, win: WindowInfo) {
        self.state.lock().windows.push(win);
    }

    pub(crate) fn removed_count(&self) -> usize {
        self.state.lock().removed_guids.len()
    }
}

impl HostBackend for MockBackend {
    fn probe_driver(&self) -> Result<ProtocolVersion, SudoVdaError> {
        Ok(EXPECTED_PROTOCOL)
    }

    fn add_display(
        &self,
        params: &VirtualDisplayAddParams,
    ) -> Result<VirtualDisplayAddOut, SudoVdaError> {
        let hook = self.on_add_display.lock().take();
        if let Some(f) = hook {
            f();
        }
        let mut s = self.state.lock();
        s.next_target += 1;
        let target_id = s.next_target;
        let adapter_luid = AdapterLuid {
            low_part: 77,
            high_part: 0,
        };
        let w = params.width;
        let h = params.height;
        s.ccd_displays.push(ActiveDisplay {
            adapter_luid,
            source_id: target_id,
            target_id,
            device_name: format!(r"\\.\DISPLAY{target_id}"),
            friendly_name: "AgentScreen".into(),
            bounds: ScreenRect::new(2560, 0, w, h),
            primary: false,
            refresh_hz: 60,
        });
        Ok(VirtualDisplayAddOut {
            adapter_luid,
            target_id,
        })
    }

    fn remove_display(&self, monitor_guid: WinGuid) -> Result<(), SudoVdaError> {
        if self.fail_remove_always.load(Ordering::SeqCst)
            || self.fail_remove_once.swap(false, Ordering::SeqCst)
        {
            return Err(SudoVdaError::Io(std::io::Error::other(
                "transient remove error",
            )));
        }
        self.state.lock().removed_guids.push(monitor_guid);
        Ok(())
    }

    fn ping_driver(&self) -> Result<(), SudoVdaError> {
        self.ping_count.fetch_add(1, Ordering::SeqCst);
        if self.fail_ping.load(Ordering::SeqCst) {
            return Err(SudoVdaError::DriverUnavailable);
        }
        Ok(())
    }

    fn watchdog_config(&self) -> Result<VirtualDisplayWatchdog, SudoVdaError> {
        Ok(VirtualDisplayWatchdog {
            timeout: 6,
            countdown: 6,
        })
    }

    fn query_active_displays(&self) -> Result<Vec<ActiveDisplay>, CcdError> {
        let hook = self.on_ccd_query.lock().take();
        if let Some(f) = hook {
            f();
        }
        if self.fail_ccd_query.load(Ordering::SeqCst) {
            return Err(CcdError::Io("simulated CCD query failure".into()));
        }
        Ok(self.state.lock().ccd_displays.clone())
    }

    fn set_display_position(
        &self,
        adapter_luid: AdapterLuid,
        target_id: u32,
        x: i32,
        y: i32,
    ) -> Result<(), CcdError> {
        if self.fail_ccd_position.load(Ordering::SeqCst) {
            return Err(CcdError::SharedSource {
                adapter_luid,
                target_id,
                source_id: 0,
            });
        }
        let mut s = self.state.lock();
        let disp = s
            .ccd_displays
            .iter_mut()
            .find(|d| d.adapter_luid == adapter_luid && d.target_id == target_id)
            .ok_or(CcdError::NotFound {
                adapter_luid,
                target_id,
            })?;
        disp.bounds.x = x;
        disp.bounds.y = y;
        Ok(())
    }

    fn list_windows(&self) -> Result<Vec<WindowInfo>, WindowError> {
        let snapshot = self.state.lock().windows.clone();
        let hook = self.on_list_windows.lock().clone();
        if let Some(f) = hook {
            f();
        }
        Ok(snapshot)
    }

    fn is_moving(&self, _hwnd: u64) -> bool {
        false
    }

    fn inspect_window(&self, hwnd: u64) -> Option<WindowInfo> {
        self.list_windows()
            .ok()?
            .into_iter()
            .find(|w| w.hwnd == hwnd)
    }

    fn return_window(&self, hwnd: u64, target: ScreenRect) -> Result<Placement, WindowError> {
        self.place_window_no_activate(hwnd, target)
    }

    fn place_window_no_activate(
        &self,
        hwnd: u64,
        target: ScreenRect,
    ) -> Result<Placement, WindowError> {
        let mut s = self.state.lock();
        s.placed_calls.push((hwnd, target));
        if let Some(w) = s.windows.iter_mut().find(|w| w.hwnd == hwnd) {
            w.bounds = target;
        }
        Ok(Placement::Done)
    }

    fn post_input(
        &self,
        hwnd: u64,
        input: &PostedInput<'_>,
        _gate: Gate<'_>,
    ) -> Result<(), WindowError> {
        let mut state = self.state.lock();
        match *input {
            PostedInput::Click {
                at: (x, y),
                button,
                count,
            } => state.click_calls.push((hwnd, x, y, button, count)),
            PostedInput::Text(text) => state.text_calls.push((hwnd, text.to_owned())),
            PostedInput::Keys(chord) => state.key_calls.push((hwnd, chord.clone())),
            _ => return Err(WindowError::UnsupportedPlatform),
        }
        drop(state);
        Ok(())
    }

    fn capture_display(&self, bounds: ScreenRect) -> Result<CapturedFrame, CaptureError> {
        let mut s = self.state.lock();
        s.capture_calls.push(bounds);
        if let Some(frame) = s.scripted_frames.pop_front() {
            return Ok(frame);
        }
        // Compact 4x4 synthetic BGRA frame keeps test PNG encoding fast and deterministic.
        let width = 4u32;
        let height = 4u32;
        Ok(CapturedFrame {
            width,
            height,
            bgra: vec![0x80; (width * height * 4) as usize],
        })
    }

    fn capture_capabilities(&self) -> CaptureCapabilities {
        CaptureCapabilities {
            wgc_supported: true,
            d3d11_available: true,
            detail: "mock".into(),
        }
    }

    fn process_image_name(&self, _pid: u32) -> Option<String> {
        Some(r"C:\Program Files\Mock\mock.exe".into())
    }

    fn ccd_poll_interval(&self) -> Duration {
        Duration::ZERO
    }

    fn ccd_poll_attempts(&self) -> usize {
        2
    }

    fn settle_poll_interval(&self) -> Duration {
        Duration::ZERO
    }
}

pub(crate) fn to_params<T: Serialize>(req: &T) -> Map<String, Value> {
    match serde_json::to_value(req).unwrap() {
        Value::Object(map) => map,
        other => panic!("expected object, got {other:?}"),
    }
}

#[test]
fn dispatch_ping_and_diagnostics_return_windows_metadata() {
    let core = WindowsCore::in_memory();
    let ping = core.dispatch(1, "ping", &Map::new()).unwrap();
    assert_eq!(ping.get("ok"), Some(&json!(true)));
    assert_eq!(ping.get("platform"), Some(&json!("windows")));

    let diag = core.dispatch(1, "getDiagnostics", &Map::new()).unwrap();
    assert_eq!(diag.get("platform"), Some(&json!("windows")));
    assert_eq!(
        diag.get("version"),
        Some(&json!(env!("AGENTSCREEN_BUILD_VERSION")))
    );
}

#[test]
fn dispatch_rejects_unknown_methods_cleanly() {
    let core = WindowsCore::in_memory();
    let err = core.dispatch(1, "notARealMethod", &Map::new()).unwrap_err();
    assert_eq!(err.code, "invalid");
}

pub(crate) fn create_default_display(
    core: &WindowsCore,
    connection: u64,
    session_key: &str,
) -> Map<String, Value> {
    core.dispatch(
        connection,
        "createDisplay",
        &to_params(&CreateDisplayRequest {
            session_key: session_key.into(),
            client: "Codex".into(),
            title: "Work".into(),
            width: None,
            height: None,
            new: false,
            adopt_groups: None,
            turns: None,
        }),
    )
    .unwrap()
}

#[test]
fn typed_mcp_create_reuse_list_and_ownership_checks() {
    let backend = MockBackend::with_primary_monitor();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));

    // Omitted width/height serialize as JSON `null` in CreateDisplayRequest.
    let created = create_default_display(&core, 10, "sess-alpha");
    let display_id = created["displayId"].as_i64().unwrap();
    assert_eq!(created["width"], 1920);
    assert_eq!(created["height"], 1080);
    assert_eq!(created["reused"], false);
    assert_eq!(created["bounds"]["x"], 2560);
    assert_eq!(created["bounds"]["y"], -1080);

    // Reusing with new=false returns the same displayId.
    let reused = create_default_display(&core, 10, "sess-alpha");
    assert_eq!(reused["displayId"], display_id);
    assert_eq!(reused["reused"], true);

    backend.add_window(WindowInfo {
        hwnd: 2002,
        pid: 900,
        title: "Notepad".into(),
        class_name: "Notepad".into(),
        bounds: ScreenRect::new(2600, -1000, 800, 600),
        visible: true,
        minimized: false,
        cloaked: false,
    });

    // listWindows returns only the display's window, never the user's window (1001).
    let listed = core
        .dispatch(
            10,
            "listWindows",
            &to_params(&ListWindowsRequest {
                display_id,
                strays: false,
            }),
        )
        .unwrap();
    let wins = listed["windows"].as_array().unwrap();
    assert_eq!(wins.len(), 1);
    assert_eq!(wins[0]["windowId"], 2002);

    // A different connection (99) cannot list or end display 1.
    for (method, params) in [
        (
            "listWindows",
            to_params(&ListWindowsRequest {
                display_id,
                strays: false,
            }),
        ),
        ("endDisplay", to_params(&DisplayOnlyRequest { display_id })),
    ] {
        let err = core.dispatch(99, method, &params).unwrap_err();
        assert_eq!(err.code, "forbidden", "method {method} should be forbidden");
    }

    // Even the owning connection cannot grab an unauthorized user window (1001).
    let grab_err = core
        .dispatch(
            10,
            "placeWindow",
            &to_params(&PlaceWindowRequest {
                display_id,
                window_id: Some(1001),
                app: None,
                timeout_seconds: None,
                user_instruction: None,
                purpose: None,
                expect_seconds: None,
                x: Some(10.0),
                y: Some(20.0),
                width: Some(800.0),
                height: Some(600.0),
            }),
        )
        .unwrap_err();
    assert_eq!(grab_err.code, "forbidden");
}

#[test]
fn typed_mcp_place_click_type_key_and_end_display() {
    let backend = MockBackend::with_primary_monitor();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 10, "sess-beta")["displayId"]
        .as_i64()
        .unwrap();

    backend.add_window(WindowInfo {
        hwnd: 2002,
        pid: 900,
        title: "Notepad".into(),
        class_name: "Notepad".into(),
        bounds: ScreenRect::new(2600, -1000, 800, 600),
        visible: true,
        minimized: false,
        cloaked: false,
    });

    // Placing window 2002 (already on the display) translates display-local floats to desktop coords.
    let placed = core
        .dispatch(
            10,
            "placeWindow",
            &to_params(&PlaceWindowRequest {
                display_id,
                window_id: Some(2002),
                app: None,
                timeout_seconds: None,
                user_instruction: None,
                purpose: None,
                expect_seconds: None,
                x: Some(100.4),
                y: Some(50.6),
                width: Some(900.0),
                height: Some(600.0),
            }),
        )
        .unwrap();
    assert_eq!(placed["window"]["windowId"], 2002);
    assert_eq!(
        backend.state.lock().placed_calls[0],
        (2002, ScreenRect::new(2660, -1029, 900, 600))
    );

    // Click with float display-local coords maps to desktop screen coords and targets 2002.
    let clicked = core
        .dispatch(
            10,
            "click",
            &to_params(&ClickRequest {
                display_id,
                x: 150.2,
                y: 80.7,
                button: "left".into(),
                count: 2,
                modifiers: vec![],
                real_input: false,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap();
    assert_eq!(clicked["windowId"], 2002);
    assert_eq!(
        backend.state.lock().click_calls[0],
        (2002, 2710, -999, MouseButton::Left, 2)
    );

    // Type and key chords target window 2002 without touching user windows.
    core.dispatch(
        10,
        "type",
        &to_params(&TypeRequest {
            display_id,
            window_id: None,
            text: "hello".into(),
            via_input_method: false,
            input_source: None,
            purpose: None,
            expect_seconds: None,
        }),
    )
    .unwrap();
    core.dispatch(
        10,
        "key",
        &to_params(&KeyRequest {
            display_id,
            window_id: None,
            keys: "ctrl+shift+Delete".into(),
            via_input_method: false,
            input_source: None,
            purpose: None,
            expect_seconds: None,
        }),
    )
    .unwrap();
    assert_eq!(
        backend.state.lock().text_calls,
        vec![(2002, "hello".into())]
    );
    assert_eq!(backend.state.lock().key_calls.len(), 1);
    assert_eq!(backend.state.lock().key_calls[0].0, 2002);

    // End display succeeds with DisplayOnlyRequest { displayId }.
    let ended = core
        .dispatch(
            10,
            "endDisplay",
            &to_params(&DisplayOnlyRequest { display_id }),
        )
        .unwrap();
    assert_eq!(ended["ended"], true);
    assert_eq!(ended["displayId"], display_id);
}

#[test]
fn create_display_rolls_back_on_ccd_discovery_or_parking_failure() {
    let backend = MockBackend::with_primary_monitor();
    backend.fail_ccd_position.store(true, Ordering::SeqCst);
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));

    let err = core
        .dispatch(
            1,
            "createDisplay",
            &to_params(&CreateDisplayRequest {
                session_key: "s1".into(),
                client: "Codex".into(),
                title: "FailPark".into(),
                width: Some(1280),
                height: Some(720),
                new: false,
                adopt_groups: None,
                turns: None,
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, "failed");
    assert_eq!(backend.state.lock().removed_guids.len(), 1);
    assert_eq!(core.diagnostics().managed_displays, 0);

    backend.fail_ccd_position.store(false, Ordering::SeqCst);
    backend.fail_ccd_query.store(true, Ordering::SeqCst);
    let err = core
        .dispatch(
            1,
            "createDisplay",
            &to_params(&CreateDisplayRequest {
                session_key: "s2".into(),
                client: "Codex".into(),
                title: "FailQuery".into(),
                width: Some(1280),
                height: Some(720),
                new: false,
                adopt_groups: None,
                turns: None,
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, "failed");
    assert_eq!(backend.state.lock().removed_guids.len(), 2);
    assert_eq!(core.diagnostics().managed_displays, 0);
}

#[test]
fn end_display_retains_entry_on_transient_error_until_retry_succeeds() {
    let backend = MockBackend::with_primary_monitor();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let created = core
        .dispatch(
            1,
            "createDisplay",
            &to_params(&CreateDisplayRequest {
                session_key: "s1".into(),
                client: "Codex".into(),
                title: "Retry".into(),
                width: None,
                height: None,
                new: false,
                adopt_groups: None,
                turns: None,
            }),
        )
        .unwrap();
    let display_id = created["displayId"].as_i64().unwrap();

    backend.fail_remove_once.store(true, Ordering::SeqCst);
    let first_err = core
        .dispatch(
            1,
            "endDisplay",
            &to_params(&DisplayOnlyRequest { display_id }),
        )
        .unwrap_err();
    assert_eq!(first_err.code, "failed");
    assert_eq!(core.diagnostics().managed_displays, 1);

    // Retry succeeds and removes the entry cleanly.
    let second = core
        .dispatch(
            1,
            "endDisplay",
            &to_params(&DisplayOnlyRequest { display_id }),
        )
        .unwrap();
    assert_eq!(second["ended"], true);
    assert_eq!(core.diagnostics().managed_displays, 0);
}

#[test]
fn watchdog_pings_live_displays_and_evicts_on_repeated_failures() {
    let backend = MockBackend::with_primary_monitor();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_millis(15));
    core.dispatch(
        1,
        "createDisplay",
        &to_params(&CreateDisplayRequest {
            session_key: "wd".into(),
            client: "Codex".into(),
            title: "Watchdog".into(),
            width: None,
            height: None,
            new: false,
            adopt_groups: None,
            turns: None,
        }),
    )
    .unwrap();

    // Wait for at least one successful heartbeat ping.
    for _ in 0..50 {
        if backend.ping_count.load(Ordering::SeqCst) >= 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(backend.ping_count.load(Ordering::SeqCst) >= 2);
    assert_eq!(core.diagnostics().managed_displays, 1);

    // Simulate ping failures while CCD still reports the virtual display active:
    // watchdog records the error but must NOT blindly evict a live CCD display.
    backend.fail_ping.store(true, Ordering::SeqCst);
    for _ in 0..80 {
        if core.diagnostics().watchdog_error.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let diag = core.diagnostics();
    assert!(diag.watchdog_error.is_some());
    assert_eq!(diag.managed_displays, 1);

    // Once CCD confirms the virtual display is gone, watchdog reconciles and evicts it.
    backend.state.lock().ccd_displays.retain(|d| d.primary);
    for _ in 0..80 {
        if core.diagnostics().managed_displays == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(core.diagnostics().managed_displays, 0);
}
