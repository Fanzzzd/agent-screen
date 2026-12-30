use super::super::RealClickHit;
use super::super::click_target::{checked_click_hit, resolve_real_click};
use super::super::drag::{foreign_recorded_top_window_in, resolve_drag_under};
use super::super::forwarder::AgentStop;
use super::super::popup_keys::wait_typeahead;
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
    let flag = Arc::new(AtomicBool::new(false));
    let display = super::super::Forwarder::default();
    let forwarder = display
        .clone()
        .for_run(Some(&display.run_stop(flag.clone())));
    let takeover = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        flag.store(true, Ordering::Relaxed);
    });
    let start = Instant::now();
    assert!(!wait_typeahead(Some(start), &forwarder.stopped));
    takeover.join().unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
}

#[test]
fn the_typeahead_wait_outlasts_a_search() {
    let start = Instant::now();
    assert!(wait_typeahead(Some(start), &AgentStop::default()));
    assert!(start.elapsed() >= Duration::from_millis(1200));
}

#[test]
fn no_typeahead_wait_without_an_earlier_key() {
    let start = Instant::now();
    assert!(wait_typeahead(None, &AgentStop::default()));
    assert!(start.elapsed() < Duration::from_millis(500));
}

fn win(pid: i32, window_id: u32) -> WindowTarget {
    WindowTarget { pid, window_id }
}

fn hit(host: WindowTarget, target: WindowTarget, bounds: Rect, layer: i64) -> Hit {
    Hit {
        host,
        target,
        bounds,
        layer,
        content: None,
    }
}

#[test]
fn only_right_up_accepts_a_new_menu_covering_the_original_hit() {
    use agent_screen_model::open_menu::{AIM_GONE, Listed, MENU_LAYER};

    let area = Rect::new(1000.0, 0.0, 800.0, 600.0);
    let at = (1050.0, 50.0);
    let owner = win(7, 1);
    let host = hit(owner, owner, area, 0);
    let panel = Rect::new(1040.0, 40.0, 180.0, 90.0);
    let menu = hit(win(7, 2), win(7, 2), panel, MENU_LAYER);
    let before = [Listed {
        window: 1,
        pid: 7,
        layer: 0,
        alpha: 1.0,
        bounds: area,
    }];
    let release = Some((before.as_slice(), area));
    for layer in [MENU_LAYER, 0] {
        let now = [Hit { layer, ..menu }, host];
        assert_eq!(
            checked_click_hit(&now, at, owner, None, Some((1, area)), release),
            Ok(7),
            "menu opened on rightMouseDown at level {layer}"
        );
        assert!(checked_click_hit(&now, at, owner, None, None, None).is_err());
        let kept = |alpha| {
            let panel = Listed {
                window: 2,
                layer,
                alpha,
                bounds: panel,
                ..before[0]
            };
            let listed = [before[0], panel];
            checked_click_hit(&now, at, owner, None, None, Some((&listed, area)))
        };
        assert_eq!(kept(0.0), Ok(7), "transparent before the press");
        for alpha in [0.01, 1.0] {
            assert!(kept(alpha).is_err(), "already open at alpha {alpha}");
        }
    }
    for cover in [
        hit(win(8, 2), win(8, 2), panel, MENU_LAYER),
        hit(win(7, 2), win(8, 3), panel, MENU_LAYER),
        hit(win(7, 2), win(7, 2), area, 0),
        hit(
            win(7, 2),
            win(7, 2),
            Rect {
                height: 30.0,
                ..panel
            },
            0,
        ),
        hit(win(8, 2), win(8, 2), panel, 0),
        hit(win(7, 2), win(8, 3), panel, 0),
        hit(win(7, 2), win(7, 2), panel.offset(-60.0, 0.0), 0),
        hit(win(7, 2), win(7, 2), panel.offset(-60.0, 0.0), MENU_LAYER),
    ] {
        assert!(checked_click_hit(&[cover, host], at, owner, None, None, release).is_err());
    }
    // Even a valid new menu cannot hide a changed or missing target.
    let replacement = hit(win(7, 3), win(7, 3), area, 0);
    assert!(checked_click_hit(&[menu, replacement], at, owner, None, None, release).is_err());
    assert_eq!(
        checked_click_hit(&[menu], at, owner, None, Some((1, area)), release),
        Err(AIM_GONE)
    );
}

/// Every background click, press and drag asks this as it goes out, after
/// each wait on the input thread.
#[test]
fn a_press_goes_out_only_onto_the_pop_up_where_the_agent_saw_it() {
    use super::super::worker::Worker;

    let at = (1100.0, 100.0);
    let seen = Rect::new(1040.0, 40.0, 180.0, 90.0);
    let main = hit(
        win(7, 1),
        win(7, 1),
        Rect::new(1000.0, 0.0, 800.0, 600.0),
        0,
    );
    let popup = hit(win(7, 2), win(7, 2), seen, 0);
    let hosted = Hit {
        target: win(8, 3),
        content: Some(seen.inset(12.0, 12.0)),
        ..popup
    };
    let press = |aim, now: &[Hit]| {
        let mut worker = Worker::new();
        worker.aim = aim;
        let goes = worker.still_aimed(at, topmost_hit_in(now, at));
        assert_eq!(worker.closed, !goes);
        (goes, worker.moved)
    };
    let aimed = |now: &[Hit]| press(Some((2, seen)), now);
    for popup in [popup, hosted] {
        assert_eq!(aimed(&[popup, main]), (true, false));
        for bounds in [seen.offset(0.0, -15.0), seen.inset(0.0, -10.0)] {
            assert!(bounds.contains(at));
            let now = [Hit { bounds, ..popup }, main];
            assert_eq!(aimed(&now), (false, true));
            assert_eq!(press(None, &now), (true, false), "aimed at no pop-up");
        }
    }
    assert_eq!(aimed(&[main]), (false, false), "closed");
    let view = hosted.content.map(|frame| (3, frame));
    assert_eq!(press(view, &[hosted, main]), (true, false));
}

/// Accessibility can take a while to name a menu's item. The menu changes
/// then, and the item is the one now at the point.
#[test]
fn a_menu_that_changes_as_its_item_is_looked_up_is_not_pressed() {
    use super::super::worker::Worker;
    use crate::mac::ax::MenuPress::{self, Held, NoItem, Pressed};
    use std::cell::Cell;

    let at = (1100.0, 100.0);
    let seen = Rect::new(1040.0, 40.0, 180.0, 90.0);
    let menu = hit(win(7, 2), win(7, 2), seen, 101);
    let moved = Hit {
        bounds: seen.offset(0.0, -15.0),
        ..menu
    };
    let under = hit(
        win(7, 1),
        win(7, 1),
        Rect::new(1000.0, 0.0, 800.0, 600.0),
        0,
    );
    // An item's label, then the item. As the app names the item, the menu
    // becomes `then`, or the user takes over (`stops`). Gives what came of it, with the processes asked, the
    // items pressed, and whether the pop-up was found gone.
    let walk =
        |aim, then: Hit, item: &str, stops: bool, takes: bool| -> (MenuPress, [u32; 2], bool) {
            let (now, asked, pressed) = (Cell::new(menu), Cell::new(0), Cell::new(0));
            let found = Cell::new(false);
            let mut worker = Worker::new();
            worker.aim = aim;
            let done = crate::mac::ax::press_walk(
                [0, 0].into_iter().map(|label| {
                    asked.set(asked.get() + 1);
                    Some(label)
                }),
                |&depth| {
                    if depth == 0 {
                        return Some("AXStaticText".into());
                    }
                    now.set(then);
                    found.set(true);
                    Some(item.into())
                },
                |&depth| Some(depth + 1),
                || !(stops && found.get()),
                || worker.still_aimed(at, topmost_hit_in(&[now.get()], at)),
                |_| {
                    pressed.set(pressed.get() + 1);
                    takes
                },
            );
            (done, [asked.get(), pressed.get()], worker.closed)
        };
    let aim = Some((2, seen));
    let item = "AXMenuItem";
    assert_eq!(walk(aim, menu, item, false, true), (Pressed, [1, 1], false));
    for then in [moved, under] {
        assert_eq!(walk(aim, then, item, false, true), (Held, [1, 0], true));
        // Aimed at no pop-up, as before.
        assert_eq!(
            walk(None, then, item, false, true),
            (Pressed, [1, 1], false)
        );
    }
    // The user took over.
    assert_eq!(walk(aim, menu, item, true, true), (NoItem, [1, 0], false));
    // No item, or none that takes the press: the posted click may go on.
    assert_eq!(
        walk(aim, menu, "AXMenu", false, true),
        (NoItem, [2, 0], false)
    );
    assert_eq!(walk(aim, menu, item, false, false), (NoItem, [2, 2], false));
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
        hit(appex_menu, appex_menu, menu_rect, 101),
        hit(sheet, win(300, 301), sheet_rect, 8),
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
    let stranger_hits = vec![hit(stranger_menu, stranger_menu, menu_rect, 101), hits[1]];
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
    let behind = win(888, 888);
    let behind_host = hit(behind, behind, sheet_rect, 0);
    let side = win(999, 999);
    let bystander = hit(side, side, Rect::new(4700.0, -500.0, 200.0, 200.0), 0);
    let native_menu = hit(sheet, sheet, menu_rect, 101);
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
