use super::super::routing::hit_list;
use super::super::stamping::stamp_routing_using;
use crate::mac::cg;
use crate::model::{Rect, WindowTarget};

use objc2_core_graphics::CGWindowListOption;

fn window(target: WindowTarget, bounds: Rect) -> cg::WindowInfo {
    cg::WindowInfo {
        target,
        bounds,
        layer: 0,
        alpha: 1.0,
        owner_name: "Fixture".into(),
        title: String::new(),
    }
}

#[test]
fn ordinary_hit_and_mismatched_remote_keep_their_original_target() {
    let host = window(
        WindowTarget {
            pid: 12,
            window_id: 34,
        },
        Rect::new(4000.0, -2000.0, 497.0, 182.0),
    );
    let mut remote = window(
        WindowTarget {
            pid: 13,
            window_id: 35,
        },
        host.bounds,
    );
    remote.bounds.width += 2.0;
    for panels in [Vec::new(), vec![remote]] {
        // An ordinary/non-XPC process is not in the remote-panel list.
        let list = hit_list(vec![host.clone()], &panels, 24, 25, 101, |_| false);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].target, host.target);
        assert_eq!(list[0].bounds, host.bounds);
    }
}

#[test]
fn targeted_frame_wins_and_does_not_scan_the_full_list() {
    let target = WindowTarget {
        pid: 13,
        window_id: 35,
    };
    let expected = Rect::new(4000.0, -2000.0, 497.0, 182.0);
    let mut calls = 0;
    let got = cg::window_bounds_using(target.window_id, Some(target.pid), |option, id| {
        calls += 1;
        assert_eq!(option, CGWindowListOption::OptionIncludingWindow);
        assert_eq!(id, target.window_id);
        vec![window(target, expected)]
    });
    assert_eq!(got, Some(expected));
    assert_eq!(calls, 1);
}

#[test]
fn moved_remote_uses_its_current_frame_not_the_host_or_an_old_frame() {
    let target = WindowTarget {
        pid: 13,
        window_id: 35,
    };
    let moved = Rect::new(4200.0, -1800.0, 497.0, 182.0);
    let host = window(
        WindowTarget {
            pid: 12,
            window_id: 34,
        },
        Rect::new(4000.0, -2000.0, 497.0, 182.0),
    );
    let (bounds, local) = stamp_routing_using(
        (4645.0, -1639.0),
        target,
        |id| {
            cg::window_bounds_using(id, Some(target.pid), |option, relative| {
                if option == CGWindowListOption::OptionIncludingWindow {
                    Vec::new()
                } else {
                    assert_eq!(relative, 0);
                    vec![host.clone(), window(target, moved)]
                }
            })
        },
        |_, _| {},
        |_| {},
    );
    assert_eq!(bounds, Some(moved));
    assert_eq!(local, (445.0, 161.0));
}

#[test]
fn missing_remote_does_not_borrow_a_host_or_reused_window_id() {
    let target = WindowTarget {
        pid: 13,
        window_id: 35,
    };
    let other = window(
        WindowTarget {
            pid: 14,
            window_id: 35,
        },
        Rect::new(0.0, 0.0, 800.0, 600.0),
    );
    let host = window(
        WindowTarget {
            pid: 12,
            window_id: 34,
        },
        Rect::new(4000.0, -2000.0, 497.0, 182.0),
    );
    let at = (4445.0, -1839.0);
    let (bounds, local) = stamp_routing_using(
        at,
        target,
        |id| {
            cg::window_bounds_using(id, Some(target.pid), |option, _| {
                if option == CGWindowListOption::OptionIncludingWindow {
                    vec![other.clone()]
                } else {
                    vec![host.clone(), other.clone()]
                }
            })
        },
        |_, _| {},
        |_| {},
    );
    assert_eq!(bounds, None);
    // This is the pre-existing missing-window behavior, not a claim
    // that sending global-as-local to a vanished target is safe.
    assert_eq!(local, at);
}

#[test]
fn ordinary_bounds_queries_do_not_scan_offscreen_windows() {
    let mut queries = Vec::new();
    assert_eq!(
        cg::window_bounds_using(8440, None, |option, relative| {
            queries.push((option, relative));
            Vec::new()
        }),
        None
    );
    assert_eq!(queries, [(CGWindowListOption::OptionIncludingWindow, 8440)]);
}
