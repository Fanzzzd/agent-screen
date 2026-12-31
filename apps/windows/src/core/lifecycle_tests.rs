//! Focused regression tests for Round 2 lifecycle, window membership,
//! authorization revocation, live CCD geometry revalidation, pending rollback
//! cleanup, input option rejection, and screenshot/settle dispatch.

use super::tests::{MockBackend, create_default_display, to_params};
use super::*;
use crate::win::ccd::ScreenRect;
use crate::win::windows::WindowInfo;
use agent_screen_mcp::protocol::{
    ClickRequest, CreateDisplayRequest, FollowUpRequest, KeyRequest, ListWindowsRequest,
    PlaceWindowRequest, TypeRequest, ZoomScreenshotRequest,
};
use std::sync::atomic::Ordering;
use std::time::Duration;

#[test]
fn one_pixel_overlapping_user_window_is_excluded_from_list_place_and_input() {
    let backend = MockBackend::with_primary_monitor();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 10, "s-overlap")["displayId"]
        .as_i64()
        .unwrap();

    // Virtual display parks at (2560, -1080, 1920, 1080).
    // User window extends 1px onto the virtual display at x=2560.
    backend.add_window(WindowInfo {
        hwnd: 5001,
        pid: 700,
        title: "User Edge Overlap".into(),
        class_name: "Chrome".into(),
        bounds: ScreenRect::new(1561, -900, 1000, 600),
        visible: true,
        minimized: false,
        cloaked: false,
    });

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
    assert!(listed["windows"].as_array().unwrap().is_empty());

    let place_err = core
        .dispatch(
            10,
            "placeWindow",
            &to_params(&PlaceWindowRequest {
                display_id,
                window_id: Some(5001),
                app: None,
                timeout_seconds: None,
                user_instruction: None,
                purpose: None,
                expect_seconds: None,
                x: Some(10.0),
                y: Some(10.0),
                width: Some(800.0),
                height: Some(600.0),
            }),
        )
        .unwrap_err();
    assert_eq!(place_err.code, "forbidden");

    let click_err = core
        .dispatch(
            10,
            "click",
            &to_params(&ClickRequest {
                display_id,
                x: 0.0,
                y: 200.0,
                button: "left".into(),
                count: 1,
                modifiers: vec![],
                real_input: false,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap_err();
    assert_eq!(click_err.code, "not_found");
    assert!(backend.state.lock().click_calls.is_empty());
}

#[test]
fn authorization_is_one_shot_and_revoked_when_pid_or_user_reclaim_changes_ownership() {
    let backend = MockBackend::with_primary_monitor();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 10, "s-auth")["displayId"]
        .as_i64()
        .unwrap();
    let disp_u64 = u64::try_from(display_id).unwrap();

    // User authorizes moving window 1001 (pid 500) onto the display.
    core.authorize_window(disp_u64, 1001, 500).unwrap();

    // If HWND 1001 is recycled by another process (pid 999), authorization is revoked.
    backend.state.lock().windows[0].pid = 999;
    let recycled_err = core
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
                y: Some(10.0),
                width: Some(600.0),
                height: Some(400.0),
            }),
        )
        .unwrap_err();
    assert_eq!(recycled_err.code, "forbidden");

    // Re-authorize with current pid 999 -> placement succeeds once.
    core.authorize_window(disp_u64, 1001, 999).unwrap();
    core.dispatch(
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
            x: Some(20.0),
            y: Some(20.0),
            width: Some(600.0),
            height: Some(400.0),
        }),
    )
    .unwrap();

    // User drags window 1001 back onto primary monitor -> agent must NOT retain permanent auth.
    backend.state.lock().windows[0].bounds = ScreenRect::new(100, 100, 600, 400);
    let reclaim_err = core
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
                x: Some(30.0),
                y: Some(30.0),
                width: Some(600.0),
                height: Some(400.0),
            }),
        )
        .unwrap_err();
    assert_eq!(reclaim_err.code, "forbidden");
}

#[test]
fn live_ccd_geometry_is_revalidated_before_input() {
    let backend = MockBackend::with_primary_monitor();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 10, "s-geom")["displayId"]
        .as_i64()
        .unwrap();

    // Simulate OS moving the virtual display in CCD to (5000, 200) and a window living there.
    {
        let mut s = backend.state.lock();
        let vdisp = s.ccd_displays.iter_mut().find(|d| !d.primary).unwrap();
        vdisp.bounds = ScreenRect::new(5000, 200, 1920, 1080);
    }
    backend.add_window(WindowInfo {
        hwnd: 6001,
        pid: 800,
        title: "MovedApp".into(),
        class_name: "App".into(),
        bounds: ScreenRect::new(5050, 250, 800, 600),
        visible: true,
        minimized: false,
        cloaked: false,
    });

    // Click at display-local (100, 100) must resolve against live CCD origin (5000, 200) -> (5100, 300).
    let clicked = core
        .dispatch(
            10,
            "click",
            &to_params(&ClickRequest {
                display_id,
                x: 100.0,
                y: 100.0,
                button: "left".into(),
                count: 1,
                modifiers: vec![],
                real_input: false,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap();
    assert_eq!(clicked["windowId"], 6001);
    assert_eq!(
        backend.state.lock().click_calls[0],
        (6001, 5100, 300, crate::win::windows::MouseButton::Left, 1)
    );

    // If the display disappears from CCD, input fails cleanly without posting anything.
    backend.state.lock().ccd_displays.retain(|d| d.primary);
    let gone = core
        .dispatch(
            10,
            "click",
            &to_params(&ClickRequest {
                display_id,
                x: 100.0,
                y: 100.0,
                button: "left".into(),
                count: 1,
                modifiers: vec![],
                real_input: false,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap_err();
    assert_eq!(gone.code, "not_found");
    assert_eq!(backend.state.lock().click_calls.len(), 1);
}

#[test]
fn failed_rollback_retains_guid_and_retries_in_watchdog_and_shutdown() {
    let backend = MockBackend::with_primary_monitor();
    backend.fail_ccd_position.store(true, Ordering::SeqCst);
    backend.fail_remove_once.store(true, Ordering::SeqCst);
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_millis(15));

    let err = core
        .dispatch(
            1,
            "createDisplay",
            &to_params(&CreateDisplayRequest {
                session_key: "s-rb".into(),
                client: "Codex".into(),
                title: "FailRollback".into(),
                width: None,
                height: None,
                new: false,
                adopt_groups: None,
                turns: None,
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, "failed");

    // Watchdog must retry the queued GUID until removal succeeds.
    for _ in 0..80 {
        if backend.removed_count() == 1 && core.diagnostics().pending_cleanup == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(backend.removed_count(), 1);
    assert_eq!(core.diagnostics().pending_cleanup, 0);

    // Second failure where remove fails until Drop runs.
    backend.fail_remove_always.store(true, Ordering::SeqCst);
    let _ = core
        .dispatch(
            1,
            "createDisplay",
            &to_params(&CreateDisplayRequest {
                session_key: "s-rb-drop".into(),
                client: "Codex".into(),
                title: "FailDrop".into(),
                width: None,
                height: None,
                new: false,
                adopt_groups: None,
                turns: None,
            }),
        )
        .unwrap_err();
    assert_eq!(core.diagnostics().pending_cleanup, 1);

    backend.fail_remove_always.store(false, Ordering::SeqCst);
    drop(core);
    assert_eq!(backend.removed_count(), 2);
}

#[test]
fn unsupported_click_modifiers_and_input_method_options_are_rejected() {
    let backend = MockBackend::with_primary_monitor();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 10, "s-opts")["displayId"]
        .as_i64()
        .unwrap();
    backend.add_window(WindowInfo {
        hwnd: 7001,
        pid: 801,
        title: "Target".into(),
        class_name: "App".into(),
        bounds: ScreenRect::new(2600, -1000, 800, 600),
        visible: true,
        minimized: false,
        cloaked: false,
    });

    let bad_mod_err = core
        .dispatch(
            10,
            "click",
            &to_params(&ClickRequest {
                display_id,
                x: 100.0,
                y: 100.0,
                button: "left".into(),
                count: 1,
                modifiers: vec!["bogus".into()],
                real_input: false,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap_err();
    assert_eq!(bad_mod_err.code, "invalid");

    // Valid click modifiers require guarded SendInput and therefore wait on approval in Ask mode.
    let mod_pending = core
        .dispatch(
            10,
            "click",
            &to_params(&ClickRequest {
                display_id,
                x: 100.0,
                y: 100.0,
                button: "left".into(),
                count: 1,
                modifiers: vec!["shift".into()],
                real_input: false,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap_err();
    assert_eq!(mod_pending.code, "input_pending");

    let ime_type_err = core
        .dispatch(
            10,
            "type",
            &to_params(&TypeRequest {
                display_id,
                window_id: None,
                text: "hi".into(),
                via_input_method: true,
                input_source: None,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap_err();
    assert_eq!(ime_type_err.code, "invalid");

    let src_type_err = core
        .dispatch(
            10,
            "type",
            &to_params(&TypeRequest {
                display_id,
                window_id: None,
                text: "hi".into(),
                via_input_method: false,
                input_source: Some("zh-CN".into()),
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap_err();
    assert_eq!(src_type_err.code, "invalid");

    let ime_key_err = core
        .dispatch(
            10,
            "key",
            &to_params(&KeyRequest {
                display_id,
                window_id: None,
                keys: "Return".into(),
                via_input_method: true,
                input_source: None,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap_err();
    assert_eq!(ime_key_err.code, "invalid");

    assert!(backend.state.lock().click_calls.is_empty());
    assert!(backend.state.lock().text_calls.is_empty());
    assert!(backend.state.lock().key_calls.is_empty());
}

#[test]
fn screenshot_zoom_and_settle_dispatch_respect_ownership_and_return_png() {
    let backend = MockBackend::with_primary_monitor();
    let core = WindowsCore::with_backend_and_watchdog(backend, Duration::from_secs(60));
    let display_id = create_default_display(&core, 10, "s-shot")["displayId"]
        .as_i64()
        .unwrap();

    // Non-owning connection cannot screenshot or settle.
    assert_eq!(
        core.dispatch(
            99,
            "screenshot",
            &to_params(&FollowUpRequest {
                display_id,
                settle: true,
                news: true,
            }),
        )
        .unwrap_err()
        .code,
        "forbidden"
    );
    assert_eq!(
        core.dispatch(
            99,
            "settle",
            &to_params(&FollowUpRequest {
                display_id,
                settle: true,
                news: true,
            }),
        )
        .unwrap_err()
        .code,
        "forbidden"
    );

    // Zoom screenshot crops to [1, 1, 3, 4] -> 2x3 PNG.
    let zoom = core
        .dispatch(
            10,
            "screenshot",
            &to_params(&ZoomScreenshotRequest {
                display_id,
                region: [1.0, 1.0, 3.0, 4.0],
            }),
        )
        .unwrap();
    assert_eq!(zoom["width"], 2);
    assert_eq!(zoom["height"], 3);
    assert_eq!(zoom["mimeType"], "image/png");
    assert!(!zoom["data"].as_str().unwrap().is_empty());

    let settled = core
        .dispatch(
            10,
            "settle",
            &to_params(&FollowUpRequest {
                display_id,
                settle: true,
                news: true,
            }),
        )
        .unwrap();
    assert_eq!(settled["settled"], true);
    assert_eq!(settled["stable"], true);
    assert_eq!(settled["displayId"], display_id);

    // In a Takeover the agent may look, but its action gets no feedback.
    let look = |settle| {
        let news = true;
        let request = FollowUpRequest {
            display_id,
            settle,
            news,
        };
        core.dispatch(10, "screenshot", &to_params(&request))
    };
    core.set_takeover(u64::try_from(display_id).unwrap(), true)
        .unwrap();
    assert!(look(false).is_ok());
    assert!(look(true).is_err());
}

#[test]
fn cloned_or_overlapping_ccd_display_is_rejected_before_operations() {
    let backend = MockBackend::with_primary_monitor();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 10, "s-clone")["displayId"]
        .as_i64()
        .unwrap();

    // Case 1: OS mirrors the virtual display onto primary monitor's bounds (0, 0).
    {
        let mut s = backend.state.lock();
        let vdisp = s.ccd_displays.iter_mut().find(|d| !d.primary).unwrap();
        vdisp.bounds = ScreenRect::new(0, 0, 1920, 1080);
    }
    let overlap_err = core
        .dispatch(
            10,
            "listWindows",
            &to_params(&ListWindowsRequest {
                display_id,
                strays: false,
            }),
        )
        .unwrap_err();
    assert_eq!(overlap_err.code, "forbidden");

    // Case 2: Non-overlapping bounds, but cloned onto the same (adapter_luid, source_id) as primary.
    {
        let mut s = backend.state.lock();
        let primary_luid = s.ccd_displays[0].adapter_luid;
        let primary_src = s.ccd_displays[0].source_id;
        let vdisp = s.ccd_displays.iter_mut().find(|d| !d.primary).unwrap();
        vdisp.bounds = ScreenRect::new(2560, -1080, 1920, 1080);
        vdisp.adapter_luid = primary_luid;
        vdisp.source_id = primary_src;
    }
    // Update stored adapter_luid to match simulated CCD mirror so find_by_target resolves it.
    {
        let mut reg = core.registry.lock();
        let d = reg
            .displays
            .get_mut(&u64::try_from(display_id).unwrap())
            .unwrap();
        d.adapter_luid = backend.state.lock().ccd_displays[0].adapter_luid;
    }
    let clone_err = core
        .dispatch(
            10,
            "screenshot",
            &to_params(&FollowUpRequest {
                display_id,
                settle: false,
                news: false,
            }),
        )
        .unwrap_err();
    assert_eq!(clone_err.code, "forbidden");
    assert!(backend.state.lock().capture_calls.is_empty());
}

#[test]
fn concurrent_place_window_requests_use_up_the_single_authorization() {
    let backend = MockBackend::with_primary_monitor();
    let core = Arc::new(WindowsCore::with_backend_and_watchdog(
        backend.clone(),
        Duration::from_secs(60),
    ));
    let display_id = create_default_display(&core, 10, "s-race-auth")["displayId"]
        .as_i64()
        .unwrap();
    core.authorize_window(u64::try_from(display_id).unwrap(), 1001, 500)
        .unwrap();

    // Synchronize both threads inside `list_windows` so both observe window 1001 on
    // the primary monitor before racing on the single approval.
    let list_barrier = Arc::new(std::sync::Barrier::new(2));
    {
        let barrier = Arc::clone(&list_barrier);
        let reads = std::sync::atomic::AtomicUsize::new(0);
        *backend.on_list_windows.lock() = Some(Arc::new(move || {
            if reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 {
                barrier.wait();
            }
        }));
    }
    let place_call = || {
        core.dispatch(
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
                y: Some(10.0),
                width: Some(600.0),
                height: Some(400.0),
            }),
        )
    };
    std::thread::scope(|s| {
        let calls = [s.spawn(place_call), s.spawn(place_call)];
        for call in calls {
            call.join().unwrap().unwrap();
        }
    });
    // The user takes the window back; no approval is left to move it again.
    let home = ScreenRect::new(100, 100, 1200, 800);
    backend.state.lock().windows[0].bounds = home;
    assert_eq!(place_call().unwrap_err().code, "forbidden");
    assert_eq!(backend.state.lock().windows[0].bounds, home);
}

#[test]
fn disconnect_during_in_flight_create_display_rolls_back_instead_of_orphaning() {
    let backend = MockBackend::with_primary_monitor();
    let core = Arc::new(WindowsCore::with_backend_and_watchdog(
        backend.clone(),
        Duration::from_secs(60),
    ));

    // Simulate connection 42 disconnecting while add_display is executing.
    let core_for_hook = Arc::clone(&core);
    *backend.on_add_display.lock() = Some(Box::new(move || {
        core_for_hook.release_connection(42);
    }));

    let err = core
        .dispatch(
            42,
            "createDisplay",
            &to_params(&CreateDisplayRequest {
                session_key: "s-inflight".into(),
                client: "Codex".into(),
                title: "InFlight".into(),
                width: None,
                height: None,
                new: false,
                adopt_groups: None,
                turns: None,
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, "failed");
    assert_eq!(core.diagnostics().managed_displays, 0);
    assert_eq!(backend.removed_count(), 1);
}

#[test]
fn watchdog_reconciliation_does_not_evict_display_registered_during_ccd_query() {
    let backend = MockBackend::with_primary_monitor();
    let core = Arc::new(WindowsCore::with_backend_and_watchdog(
        backend.clone(),
        Duration::from_secs(60),
    ));
    let first_id = create_default_display(&core, 10, "s-old")["displayId"]
        .as_u64()
        .unwrap();

    // Remove the first display from CCD so reconciliation should evict it,
    // while simultaneously registering a brand-new display #2 DURING query_active_displays.
    backend.state.lock().ccd_displays.retain(|d| d.primary);
    let registry_for_hook = Arc::clone(&core.registry);
    *backend.on_ccd_query.lock() = Some(Box::new(move || {
        registry_for_hook.lock().displays.insert(
            999,
            ManagedDisplay {
                display_id: 999,
                monitor_guid: WinGuid::random_v4(),
                adapter_luid: AdapterLuid {
                    low_part: 77,
                    high_part: 0,
                },
                target_id: 555,
                width: 1920,
                height: 1080,
                refresh_hz: 60,
                bounds: ScreenRect::new(2560, -1080, 1920, 1080),
                session_key: "new-during-query".into(),
                label: "New display".into(),
                client: "Test".into(),
                owner_connection: 11,
                authorized_windows: HashMap::new(),
                handovers: HashMap::new(),
                focused_window: None,
                pressed: None,
                cursor_pos: None,
            },
        );
    }));

    let dyn_backend: Arc<dyn HostBackend> = backend;
    watchdog::reconcile_displays_against_ccd(
        &dyn_backend,
        &core.registry,
        &core.queue_state,
        &core.elements,
        &core.takeover_displays,
        &core.loan_cancel,
        &core.placement,
    );

    let reg = core.registry.lock();
    assert!(
        !reg.displays.contains_key(&first_id),
        "vanished display should be evicted"
    );
    assert!(
        reg.displays.contains_key(&999),
        "newly registered display must NOT be evicted by stale CCD snapshot"
    );
}

#[test]
fn screenshot_and_settle_wait_for_frames_to_stabilize_when_settle_enabled() {
    let backend = MockBackend::with_primary_monitor();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 10, "s-settle")["displayId"]
        .as_i64()
        .unwrap();

    let frame_a = crate::win::capture::CapturedFrame {
        width: 2,
        height: 2,
        bgra: vec![10; 16],
    };
    let frame_b = crate::win::capture::CapturedFrame {
        width: 2,
        height: 2,
        bgra: vec![90; 16],
    };
    {
        let mut s = backend.state.lock();
        s.scripted_frames.push_back(frame_a.clone());
        s.scripted_frames.push_back(frame_b.clone());
        s.scripted_frames.push_back(frame_b.clone());
    }

    // screenshot with settle=true must poll A -> B -> B (3 captures) before returning.
    let shot = core
        .dispatch(
            10,
            "screenshot",
            &to_params(&FollowUpRequest {
                display_id,
                settle: true,
                news: true,
            }),
        )
        .unwrap();
    assert_eq!(backend.state.lock().capture_calls.len(), 3);
    assert_eq!(shot["width"], 2);
    assert_eq!(shot["height"], 2);

    // screenshot with settle=false captures once immediately without waiting.
    backend.state.lock().scripted_frames.push_back(frame_a);
    let immediate = core
        .dispatch(
            10,
            "screenshot",
            &to_params(&FollowUpRequest {
                display_id,
                settle: false,
                news: false,
            }),
        )
        .unwrap();
    assert_eq!(backend.state.lock().capture_calls.len(), 4);
    assert_eq!(immediate["width"], 2);

    // settle method polls until consecutive frames stabilize (B -> B: 2 captures).
    {
        let mut s = backend.state.lock();
        s.scripted_frames.push_back(frame_b.clone());
        s.scripted_frames.push_back(frame_b);
    }
    let settled = core
        .dispatch(
            10,
            "settle",
            &to_params(&FollowUpRequest {
                display_id,
                settle: true,
                news: true,
            }),
        )
        .unwrap();
    assert_eq!(settled["settled"], true);
    assert_eq!(settled["stable"], true);
    assert_eq!(settled["framesChecked"], 2);
    assert_eq!(backend.state.lock().capture_calls.len(), 6);
}
