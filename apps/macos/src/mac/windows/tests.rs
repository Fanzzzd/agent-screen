use super::lanes::{return_home, times_returned, write_frame_unless_returned};
use super::presence::{
    LeftWhen, any_shows_among, counts_on, filter_on_display, left_when, panels_among, placed,
    siblings, window_belongs_on_display,
};
use super::{Lanes, Window, away_by_app, physically_occupied_displays};
use crate::mac::cg;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::hosted_panel::Departure;
use agent_screen_model::placement::PutAway;
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};

use std::sync::mpsc;
use std::time::Duration;

fn window(pid: i32, window_id: u32) -> Window {
    Window {
        target: WindowTarget { pid, window_id },
        app: String::new(),
        title: String::new(),
        bounds: Rect::default(),
        layer: 0,
        off_display: false,
    }
}

#[test]
fn an_app_is_read_once_for_all_its_windows() {
    let mut reads = Vec::new();
    let away = away_by_app(
        vec![
            window(1, 10),
            window(1, 11),
            window(1, 12),
            window(2, 20),
            window(2, 21),
        ],
        |pid, wanted| {
            let mut ids: Vec<u32> = wanted.iter().copied().collect();
            ids.sort_unstable();
            reads.push((pid, ids));
            let mut map = HashMap::new();
            if pid == 1 {
                map.insert(10, true);
                map.insert(11, false);
            } else {
                map.insert(20, false);
            }
            (map, pid == 2)
        },
        |w| {
            if w.target.window_id == 12 {
                (1, 0)
            } else {
                (1, 1)
            }
        },
    );
    assert_eq!(reads, vec![(1, vec![10, 11, 12]), (2, vec![20, 21])]);
    let whys: Vec<_> = away.into_iter().map(|(_, why)| why).collect();
    assert_eq!(whys[0], PutAway::Minimized);
    assert_eq!(whys[1], PutAway::OtherSpace);
    assert_eq!(whys[2], PutAway::Closed);
    assert_eq!(whys[3], PutAway::Hidden);
    assert_eq!(whys[4], PutAway::OtherSpace);
}

/// Runs `f` on a thread; whether it finished within 300 ms.
fn finishes(f: impl FnOnce() + Send + 'static) -> bool {
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        f();
        // The caller gave up after 300 ms and dropped its receiver.
        done.send(()).ok();
    });
    finished.recv_timeout(Duration::from_millis(300)).is_ok()
}

#[test]
fn a_stuck_move_home_blocks_neither_reads_nor_other_windows() {
    let lanes = std::sync::Arc::new(Lanes::default());
    let (release, held) = mpsc::channel::<()>();
    let (entered, inside) = mpsc::channel::<()>();
    let stuck = std::thread::spawn({
        let lanes = lanes.clone();
        move || {
            lanes.home(1, move || {
                entered.send(()).ok();
                // An app that doesn't answer Accessibility.
                held.recv_timeout(Duration::from_secs(5)).ok();
                true
            })
        }
    });
    inside.recv_timeout(Duration::from_secs(1)).unwrap();
    let read = finishes({
        let lanes = lanes.clone();
        move || {
            lanes.times_returned(1);
        }
    });
    let other_home = finishes({
        let lanes = lanes.clone();
        move || {
            lanes.home(2, || true);
        }
    });
    let other_move = finishes({
        let lanes = lanes.clone();
        move || {
            lanes.agent_move(3, || Ok(())).ok();
            lanes.unless_returned_since(4, 0, true, || Ok(())).ok();
        }
    });
    // The same window waits its turn.
    let same = finishes({
        let lanes = lanes.clone();
        move || {
            lanes.agent_move(1, || Ok(())).ok();
        }
    });
    release.send(()).ok();
    stuck.join().unwrap();
    assert!(read, "the main thread's read waited for an OS call");
    assert!(
        other_home && other_move,
        "another window waited for this one's OS call"
    );
    assert!(!same, "the same window's move ran beside its move home");
    // Once home, the agent's move is refused.
    assert!(lanes.agent_move(1, || Ok(())).is_err());
}

#[test]
fn a_move_decided_before_a_take_back_stays_home() {
    let lanes = Lanes::default();
    let seen = lanes.times_returned(5);
    lanes.home(5, || true);
    let mut moved = false;
    assert!(
        lanes
            .unless_returned_since(5, seen, true, || {
                moved = true;
                Ok(())
            })
            .is_err()
    );
    assert!(!moved);
    // Handed over again after it: the agent's to move once more.
    let now = lanes.times_returned(5);
    assert!(lanes.unless_returned_since(5, now, true, || Ok(())).is_ok());
    assert!(lanes.agent_move(5, || Ok(())).is_ok());
}

#[test]
fn a_failed_handover_keeps_the_window_returned() {
    let lanes = Lanes::default();
    lanes.home(6, || true);
    let seen = lanes.times_returned(6);
    assert!(
        lanes
            .unless_returned_since(6, seen, true, || {
                Err::<(), _>("the app refused the move".into())
            })
            .is_err()
    );
    assert!(lanes.agent_move(6, || Ok(())).is_err());
}

#[test]
fn a_window_that_couldnt_go_home_is_the_agents_to_move_again() {
    let lanes = Lanes::default();
    assert!(!lanes.home(7, || false));
    assert!(lanes.agent_move(7, || Ok(())).is_ok());
    // Still, a move decided before the try doesn't follow it.
    assert!(lanes.unless_returned_since(7, 0, false, || Ok(())).is_err());
    // One the user had taken back before stays theirs.
    assert!(lanes.home(8, || true));
    assert!(!lanes.home(8, || false));
    assert!(lanes.agent_move(8, || Ok(())).is_err());
}

#[test]
fn taken_back_holds_from_home_until_handed_over() {
    let lanes = Lanes::default();
    assert!(!lanes.taken_back(9));
    // Marked before the move home finishes, so a frame write waiting
    // in the lane sees it (#413).
    lanes.home(9, || {
        assert!(lanes.taken_back(9));
        true
    });
    assert!(lanes.taken_back(9));
    let seen = lanes.times_returned(9);
    assert!(
        lanes
            .unless_returned_since(9, seen, true, || Ok(()))
            .is_ok()
    );
    assert!(!lanes.taken_back(9));
    assert!(!lanes.home(10, || false));
    assert!(!lanes.taken_back(10));
}

#[test]
fn a_frame_write_after_the_window_went_home_doesnt_run() {
    let seen = times_returned(900_003);
    return_home(900_003, || true);
    let mut wrote = false;
    let result = write_frame_unless_returned(900_003, seen, || {
        wrote = true;
        Ok(())
    });
    assert!(!wrote && result.is_err(), "the writer ran after Take Back");
    // Decided after the return, it writes.
    let now = times_returned(900_003);
    assert!(write_frame_unless_returned(900_003, now, || Ok(())).is_ok());
}

#[test]
fn filter_on_display_uses_recorded_owners_on_virtual_displays_and_geometry_on_user_screens() {
    let online = [
        (1, Rect::new(0.0, 0.0, 2560.0, 1440.0), false),
        (7, Rect::new(2560.0, -800.0, 1280.0, 800.0), true),
        (8, Rect::new(3840.0, -800.0, 1280.0, 800.0), true),
    ];
    let win = |window_id, x, y| Window {
        target: WindowTarget { pid: 42, window_id },
        app: "Test".into(),
        title: format!("w{window_id}"),
        bounds: Rect::new(x, y, 400.0, 300.0),
        layer: 0,
        off_display: false,
    };
    let windows = vec![
        // Recorded on 7, transiently sitting on 8 before AX shift finishes.
        win(10, 3940.0, -700.0),
        // Unrecorded sheet sitting on 8.
        win(11, 4000.0, -650.0),
        // Recorded on 7, returned to user screen 1.
        win(12, 200.0, 200.0),
        // Recorded on 7, actually sitting on 7.
        win(13, 2660.0, -700.0),
    ];
    let mut owners = BTreeMap::new();
    owners.insert(10, 7);
    owners.insert(12, 7);
    owners.insert(13, 7);

    let on_7 = filter_on_display(7, &windows, &online, &owners);
    assert_eq!(on_7.len(), 2);
    assert_eq!(on_7[0].target.window_id, 10);
    assert!(on_7[0].off_display);
    assert_eq!(on_7[0].bounds, Rect::new(1380.0, 100.0, 400.0, 300.0));
    let off_json = on_7[0].display_json(1.0);
    assert_eq!(off_json["offDisplay"], json!(true));
    assert!(off_json.get("x").is_none() && off_json.get("y").is_none());

    assert_eq!(on_7[1].target.window_id, 13);
    assert!(!on_7[1].off_display);
    let on_json = on_7[1].display_json(1.0);
    assert!(on_json.get("offDisplay").is_none());
    assert_eq!(on_json["x"], json!(100));
    assert_eq!(on_json["y"], json!(100));

    // Display 8 sees only its own unrecorded window 11 in `filter_on_display`,
    // yet `physically_occupied_displays` STILL flags 8 as occupied if 8 were
    // a spare covered by 7's unshifted window 10 (L4).
    let on_8 = filter_on_display(8, &windows, &online, &owners);
    assert_eq!(on_8.len(), 1);
    assert_eq!(on_8[0].target.window_id, 11);
    let occupied = physically_occupied_displays(&[8], &[windows[0].clone()], &online);
    assert!(occupied.contains(&8));
    // A narrow overhang from a window centered on display 7 does NOT mark 8 occupied (M1).
    let overhang = win(14, 920.0, 100.0);
    assert!(physically_occupied_displays(&[8], &[overhang], &online).is_empty());

    let on_user = filter_on_display(1, &windows, &online, &owners);
    assert_eq!(on_user.len(), 1);
    assert_eq!(on_user[0].target.window_id, 12);

    // `window_belongs_on_display` must match `filter_on_display` for every
    // display/window pair (user display and recorded-owner agent displays).
    for display_id in [1, 7, 8] {
        let expected: HashSet<u32> = filter_on_display(display_id, &windows, &online, &owners)
            .into_iter()
            .map(|w| w.target.window_id)
            .collect();
        for w in &windows {
            assert_eq!(
                window_belongs_on_display(
                    display_id,
                    w.target.window_id,
                    &w.bounds,
                    &online,
                    &owners
                ),
                expected.contains(&w.target.window_id),
                "mismatch for display {display_id} window {}",
                w.target.window_id
            );
        }
    }
}

#[test]
fn a_display_missing_from_the_active_list_has_no_count() {
    let online = [(7, Rect::new(2560.0, -800.0, 1280.0, 800.0), true)];
    let windows = vec![Window {
        bounds: Rect::new(2660.0, -700.0, 400.0, 300.0),
        ..window(42, 10)
    }];
    let counts = counts_on(&[7, 8], &windows, &online, &BTreeMap::new());
    assert_eq!(counts.get(&7), Some(&1));
    // 8 wasn't listed: unknown, never 0 (#453).
    assert_eq!(counts.get(&8), None);
    // The active list failed: nothing is known.
    assert!(counts_on(&[7, 8], &windows, &[], &BTreeMap::new()).is_empty());
}

#[test]
fn panels_among_matches_views_in_global_points() {
    let window = |pid, id, bounds, layer, off_display| Window {
        target: WindowTarget { pid, window_id: id },
        app: "Preview".into(),
        title: String::new(),
        bounds,
        layer,
        off_display,
    };
    let area = Rect::new(3000.0, 100.0, 1280.0, 800.0);
    let local = Rect::new(240.0, 120.0, 800.0, 450.0);
    let view = |bounds| cg::WindowInfo {
        target: WindowTarget {
            pid: 90,
            window_id: 50,
        },
        owner_name: "Open and Save Panel Service".into(),
        title: String::new(),
        bounds,
        layer: 8,
    };
    let shown = [
        window(10, 2, local, 8, false),
        window(10, 1, Rect::new(0.0, 40.0, 900.0, 700.0), 0, false),
    ];
    let drawn = [view(local.offset(area.x, area.y))];
    let panels = panels_among(&shown, area, &drawn, &[10]);
    assert_eq!(panels.len(), 1);
    assert_eq!(panels[0].target.window_id, 2);
    assert_eq!(panels[0].app, "Preview");
    assert_eq!(panels[0].size, (800.0, 450.0));
    // Another app's, one at the same place on another display, and one that
    // already left the display.
    assert!(panels_among(&shown, area, &drawn, &[11]).is_empty());
    assert!(panels_among(&shown, area, &[view(local)], &[10]).is_empty());
    let left = [window(10, 2, local, 8, true)];
    assert!(panels_among(&left, area, &drawn, &[10]).is_empty());
}

#[test]
fn a_window_is_off_a_display_only_on_evidence() {
    let target = |window_id| WindowTarget { pid: 10, window_id };
    let window = |id, x| Window {
        target: target(id),
        app: "Preview".into(),
        title: String::new(),
        bounds: Rect::new(x, 100.0, 400.0, 300.0),
        layer: 0,
        off_display: false,
    };
    let online = [
        (1, Rect::new(0.0, 0.0, 1512.0, 982.0), false),
        (7, Rect::new(3000.0, 0.0, 1280.0, 800.0), true),
    ];
    let windows = [window(1, 100.0), window(2, 3100.0), window(3, 9000.0)];
    let at = |id, online| placed(7, target(id), &windows, online);
    assert_eq!(at(1, &online), Some(Departure::Left));
    assert_eq!(at(2, &online), Some(Departure::Here));
    // On no display macOS lists, as when the ended one is missing.
    assert_eq!(at(3, &online), Some(Departure::Unknown));
    assert_eq!(at(2, &online[..1]), Some(Departure::Unknown));
    assert_eq!(at(1, &online[..1]), Some(Departure::Left));
    assert_eq!(at(1, &[]), Some(Departure::Unknown));
    // Not listed says nothing: its Spaces tell.
    assert_eq!(at(4, &online), None);
    assert_eq!(placed(7, target(1), &[], &online), None);
}

#[test]
fn a_panels_app_keeps_its_windows_out_of_sight() {
    let info = |pid, window_id, layer, size| cg::WindowInfo {
        target: WindowTarget { pid, window_id },
        owner_name: "Preview".into(),
        title: String::new(),
        bounds: Rect::new(0.0, 0.0, size, size),
        layer,
    };
    let shown = [window(10, 1), window(20, 2)];
    let listed = [
        info(10, 1, 0, 500.0),
        // Minimized, or of a hidden app.
        info(10, 3, 0, 500.0),
        // On the user's screen, ordered out, a menu bar strip, a menu.
        info(10, 4, 0, 500.0),
        info(10, 5, 0, 500.0),
        info(10, 6, 0, 30.0),
        info(10, 7, 101, 500.0),
        info(20, 8, 0, 500.0),
    ];
    let on_screen = HashSet::from([1, 2, 4]);
    assert_eq!(
        siblings(10, &shown, &listed, &on_screen, |w| w == 5),
        [1, 3]
    );
}

#[test]
fn an_ordinary_window_in_the_closet_already_left() {
    let target = WindowTarget {
        pid: 10,
        window_id: 1,
    };
    let at = |x| {
        [Window {
            bounds: Rect::new(x, 100.0, 400.0, 300.0),
            ..window(10, 1)
        }]
    };
    // `online_display_areas` leaves the closet out: it covers no area here.
    let online = [
        (1, Rect::new(0.0, 0.0, 1512.0, 982.0), false),
        (7, Rect::new(3000.0, 0.0, 1280.0, 800.0), true),
    ];
    let left = |when, windows: &[Window]| left_when(when, 7, target, windows, &online);
    let (closet, here, user) = (at(9000.0), at(3100.0), at(100.0));
    assert!(left(LeftWhen::OffDisplay, &closet));
    assert!(!left(LeftWhen::OnAnother, &closet));
    for when in [LeftWhen::OffDisplay, LeftWhen::OnAnother] {
        assert!(left(when, &user));
        assert!(!left(when, &here));
        // Off the on-screen list, as a minimized one, it still moves home.
        assert!(!left(when, &[]));
    }
}

#[test]
fn a_returned_window_still_shows_until_its_layout_moves_it() {
    let online = [
        (1, Rect::new(0.0, 0.0, 1512.0, 982.0), false),
        (7, Rect::new(3000.0, 0.0, 1280.0, 800.0), true),
    ];
    let at = |id, x| Window {
        bounds: Rect::new(x, 100.0, 400.0, 300.0),
        ..window(10, id)
    };
    let targets = [1, 2].map(|window_id| WindowTarget { pid: 10, window_id });
    let shows = |windows: &[Window]| any_shows_among(7, &targets, windows, &online);
    assert!(shows(&[at(1, 100.0), at(2, 3100.0)]));
    // On the user's display, in the closet, minimized, or another window.
    assert!(!shows(&[at(1, 100.0), at(2, 9000.0)]));
    assert!(!shows(&[at(1, 100.0)]));
    assert!(!shows(&[at(3, 3100.0)]));
}
