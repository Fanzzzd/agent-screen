use super::super::RealClickHit;
use super::super::agent_keys::wait_typeahead;
use super::super::click_target::resolve_real_click;
use super::super::drag::{
    VIEWER_DRAG_GUARD_TTL, ViewerDragGuard, foreign_recorded_top_window_in, resolve_drag_under,
    viewer_watching_window, viewer_watching_window_at,
};
use super::super::routing::{
    Hit, PANEL_CACHE_TTL, PanelCacheEntry, click_check_in, panel_cache_valid, panel_keys,
    resolve_menu_pids, topmost_hit_in,
};
use crate::model::{Rect, WindowTarget};
use std::thread;
use std::time::{Duration, Instant};

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[test]
fn a_takeover_ends_the_typeahead_wait_at_once() {
    let stopped = Arc::new(AtomicBool::new(false));
    let flag = stopped.clone();
    let takeover = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        flag.store(true, Ordering::Relaxed);
    });
    let start = Instant::now();
    assert!(!wait_typeahead(&stopped));
    takeover.join().unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
}

#[test]
fn the_typeahead_wait_outlasts_a_search() {
    let start = Instant::now();
    assert!(wait_typeahead(&AtomicBool::new(false)));
    assert!(start.elapsed() >= Duration::from_millis(1200));
}

#[test]
fn drag_and_real_click_accept_session_popup_menus_and_sheets_only_on_the_display() {
    let area = Rect::new(4288.0, -800.0, 1280.0, 800.0);
    let sheet = WindowTarget {
        pid: 100,
        window_id: 201,
    };
    let appex_menu = WindowTarget {
        pid: 300,
        window_id: 401,
    };
    let stranger_menu = WindowTarget {
        pid: 999,
        window_id: 902,
    };
    let sheet_rect = Rect::new(4500.0, -700.0, 600.0, 400.0);
    let menu_rect = Rect::new(4600.0, -600.0, 200.0, 180.0);
    let hits = vec![
        Hit {
            host: appex_menu,
            target: appex_menu,
            bounds: menu_rect,
            layer: 101,
            content: None,
        },
        Hit {
            host: sheet,
            target: WindowTarget {
                pid: 300,
                window_id: 301,
            },
            bounds: sheet_rect,
            layer: 8,
            content: None,
        },
    ];
    let at_menu = (4650.0, -520.0);
    let at_sheet = (4900.0, -520.0);

    // #205 Expected #3: drag opening a pop-up menu (same pid or `.appex`
    // remote service) keeps seeing `drop` on the display.
    assert_eq!(
        resolve_drag_under(
            &hits,
            (sheet, sheet),
            area,
            (500, 101),
            |p| p == 300,
            at_menu
        ),
        Some(sheet)
    );
    assert_eq!(
        resolve_drag_under(&hits, (sheet, sheet), area, (500, 101), |_| false, at_sheet),
        Some(sheet)
    );
    // An unrelated non-remote app's menu does not pass.
    let stranger_hits = vec![
        Hit {
            host: stranger_menu,
            target: stranger_menu,
            bounds: menu_rect,
            layer: 101,
            content: None,
        },
        hits[1],
    ];
    assert_eq!(
        resolve_drag_under(
            &stranger_hits,
            (sheet, sheet),
            area,
            (500, 101),
            |_| false,
            at_menu
        ),
        None
    );

    // #205 Expected #2: real_click on an open pop-up menu resolves to the
    // owning display window + menu frame, and rejects unrelated menus.
    assert_eq!(
        resolve_real_click(&hits, &[sheet], 101, |p| p == 300, at_menu),
        Some(RealClickHit {
            window: sheet,
            window_frame: sheet_rect,
            menu: Some((appex_menu, menu_rect)),
            ax_pid: 300,
        })
    );
    assert_eq!(
        resolve_real_click(&stranger_hits, &[sheet], 101, |_| false, at_menu),
        None
    );

    // #207 + L7: native menus only probe their own PIDs, and `.appex`
    // remote-service menus add only the frontmost adjacent host window PID,
    // skipping unrelated side windows (`999`) and background windows (`888`)
    // behind the host window.
    let behind_host = Hit {
        host: WindowTarget {
            pid: 888,
            window_id: 888,
        },
        target: WindowTarget {
            pid: 888,
            window_id: 888,
        },
        bounds: sheet_rect,
        layer: 0,
        content: None,
    };
    let bystander = Hit {
        host: WindowTarget {
            pid: 999,
            window_id: 999,
        },
        target: WindowTarget {
            pid: 999,
            window_id: 999,
        },
        bounds: Rect::new(4700.0, -500.0, 200.0, 200.0),
        layer: 0,
        content: None,
    };
    let native_menu = Hit {
        host: sheet,
        target: sheet,
        bounds: menu_rect,
        layer: 101,
        content: None,
    };
    let all_windows = vec![hits[0], bystander, hits[1], behind_host];
    assert_eq!(
        resolve_menu_pids(&native_menu, &all_windows, Some(area), |_| false),
        vec![100]
    );
    assert_eq!(
        resolve_menu_pids(&hits[0], &all_windows, Some(area), |p| p == 300),
        vec![300, 100]
    );
}

#[test]
fn hit_routing_follows_visual_z_order_and_agent_check_refuses_foreign_top_window() {
    let pt = (4100.0, -500.0);
    let foreign_top = Hit {
        host: WindowTarget {
            pid: 10,
            window_id: 101,
        },
        target: WindowTarget {
            pid: 10,
            window_id: 101,
        },
        bounds: Rect::new(4000.0, -600.0, 400.0, 300.0),
        layer: 0,
        content: None,
    };
    let own_below = Hit {
        host: WindowTarget {
            pid: 20,
            window_id: 202,
        },
        target: WindowTarget {
            pid: 20,
            window_id: 202,
        },
        bounds: Rect::new(3950.0, -650.0, 500.0, 400.0),
        layer: 0,
        content: None,
    };
    let mut owners = std::collections::BTreeMap::new();
    owners.insert(101, 7);
    owners.insert(202, 8);

    // 1. Foreign window 101 (recorded on 7) visibly covers 202 (recorded on 8) on display 8:
    //    - Viewer `topmost_hit_in` delivers to what the user sees on top (101), never clicking through to 202!
    //    - Agent `foreign_recorded_top_window_in` refuses on display 8 naming owner 7!
    let stack_foreign_on_top = [foreign_top, own_below];
    assert_eq!(
        topmost_hit_in(&stack_foreign_on_top, pt).map(|h| h.target.window_id),
        Some(101)
    );
    assert_eq!(
        foreign_recorded_top_window_in(&stack_foreign_on_top, 8, pt, &owners),
        Some((foreign_top.host, 7))
    );

    // 2. When display 8's own window 202 is visibly on top of 101, agent input on 8 is allowed!
    let stack_own_on_top = [own_below, foreign_top];
    assert_eq!(
        topmost_hit_in(&stack_own_on_top, pt).map(|h| h.target.window_id),
        Some(202)
    );
    assert_eq!(
        foreign_recorded_top_window_in(&stack_own_on_top, 8, pt, &owners),
        None
    );
}

#[test]
fn viewer_drag_guard_scopes_pause_to_watched_window_only() {
    assert!(!viewer_watching_window(777_001));
    assert!(!viewer_watching_window(777_002));
    {
        let _g1 = ViewerDragGuard::new(777_001);
        assert!(viewer_watching_window(777_001));
        assert!(!viewer_watching_window(777_002));
        {
            let _g2 = ViewerDragGuard::new(777_001);
            assert!(viewer_watching_window(777_001));
        }
        assert!(viewer_watching_window(777_001));
    }
    assert!(!viewer_watching_window(777_001));

    // Leaked guards auto-expire after VIEWER_DRAG_GUARD_TTL (L7).
    let t0 = Instant::now();
    let _leaked = ViewerDragGuard::new_at(777_003, t0);
    assert!(viewer_watching_window_at(
        777_003,
        t0 + Duration::from_secs(9)
    ));
    assert!(!viewer_watching_window_at(
        777_003,
        t0 + VIEWER_DRAG_GUARD_TTL
    ));
}

#[test]
fn panel_cache_invalidates_on_layout_change_or_ttl() {
    let host = Hit {
        host: WindowTarget {
            pid: 10,
            window_id: 100,
        },
        target: WindowTarget {
            pid: 10,
            window_id: 100,
        },
        bounds: Rect::new(0.0, 0.0, 800.0, 600.0),
        layer: 0,
        content: None,
    };
    let moved = Hit {
        bounds: Rect::new(10.0, 0.0, 800.0, 600.0),
        ..host
    };
    let t0 = Instant::now();
    let entry: PanelCacheEntry = (panel_keys(&[host]), t0, Vec::new());
    assert!(panel_cache_valid(
        &entry,
        &panel_keys(&[host]),
        t0 + Duration::from_millis(100)
    ));
    assert!(!panel_cache_valid(
        &entry,
        &panel_keys(&[moved]),
        t0 + Duration::from_millis(10)
    ));
    assert!(!panel_cache_valid(
        &entry,
        &panel_keys(&[host]),
        t0 + PANEL_CACHE_TTL
    ));
}

#[test]
fn click_check_in_refuses_foreign_and_returns_owned_top_window() {
    let pt = (150.0, 150.0);
    let foreign = Hit {
        host: WindowTarget {
            pid: 11,
            window_id: 101,
        },
        target: WindowTarget {
            pid: 11,
            window_id: 101,
        },
        bounds: Rect::new(100.0, 100.0, 300.0, 200.0),
        layer: 0,
        content: None,
    };
    let own = Hit {
        host: WindowTarget {
            pid: 22,
            window_id: 202,
        },
        target: WindowTarget {
            pid: 22,
            window_id: 202,
        },
        bounds: Rect::new(100.0, 100.0, 300.0, 200.0),
        layer: 0,
        content: None,
    };
    let mut owners = std::collections::BTreeMap::new();
    owners.insert(101, 7);
    owners.insert(202, 8);

    assert_eq!(
        click_check_in(&[foreign, own], 8, pt, &owners),
        Err((foreign.host, 7))
    );
    assert_eq!(
        click_check_in(&[own, foreign], 8, pt, &owners),
        Ok(Some((own.target, own.bounds)))
    );
}
