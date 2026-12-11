use super::super::click_target::resolve_real_click;
use super::super::keyboard::focused_hit;
use super::super::routing::{Hit, click_check_in, hit_list, topmost_hit_in};
use super::super::stamping::stamp_routing_using;
use crate::mac::cg;
use crate::model::{Rect, WindowTarget};

use objc2_core_graphics::CGWindowListOption;

const FINDER: WindowTarget = WindowTarget {
    pid: 100,
    window_id: 50,
};

const SHARING: WindowTarget = WindowTarget {
    pid: 200,
    window_id: 60,
};

const POPOVER: Rect = Rect::new(1000.0, 200.0, 320.0, 380.0);

// The arrow takes 13 pt above the remote content.
const CONTENT: Rect = Rect::new(1000.0, 213.0, 320.0, 367.0);

fn window(target: WindowTarget, bounds: Rect, layer: i64) -> cg::WindowInfo {
    cg::WindowInfo {
        target,
        owner_name: "Fixture".into(),
        title: String::new(),
        bounds,
        layer,
        alpha: 1.0,
    }
}

fn popover_hit(layer: i64, is_remote: impl Fn(i32) -> bool) -> Hit {
    let list = hit_list(
        vec![window(FINDER, POPOVER, layer)],
        vec![window(SHARING, CONTENT, 3)],
        24,
        25,
        101,
        is_remote,
    );
    assert_eq!(list.len(), 1);
    list[0]
}

#[test]
fn share_popover_click_goes_to_the_remote_view() {
    for layer in [0, 3] {
        let hit = popover_hit(layer, |p| p == SHARING.pid);
        assert_eq!(hit.host, FINDER);
        assert_eq!(hit.target, SHARING);
        assert_eq!(hit.bounds, POPOVER);
        assert_eq!(hit.content, Some(CONTENT));
    }
    let hit = popover_hit(0, |p| p == SHARING.pid);
    let at = (1100.0, 300.0);
    let mut fields = Vec::new();
    let (resolved, local) = stamp_routing_using(
        at,
        hit.target,
        |id| {
            cg::window_bounds_using(id, Some(hit.target.pid), |option, relative| {
                assert_eq!(option, CGWindowListOption::OptionIncludingWindow);
                assert_eq!(relative, SHARING.window_id);
                vec![window(SHARING, CONTENT, 3)]
            })
        },
        |field, value| fields.push((field, value)),
        |_| {},
    );
    assert!(fields.contains(&(40, SHARING.pid as i64)));
    assert!(fields.contains(&(51, SHARING.window_id as i64)));
    assert_eq!(resolved, Some(CONTENT));
    assert!((local.0 - 100.0).abs() < 0.000001);
    assert!((local.1 - 87.0).abs() < 0.000001);
}

#[test]
fn popup_menu_layer_host_is_not_retargeted_by_inset() {
    let hit = popover_hit(101, |p| p == SHARING.pid);
    assert_eq!(hit.target, FINDER);
}

#[test]
fn remote_service_window_is_never_retargeted() {
    let hit = popover_hit(0, |p| p == FINDER.pid || p == SHARING.pid);
    assert_eq!(hit.target, FINDER);
}

#[test]
fn retargeted_popover_is_not_an_app_window() {
    let hit = popover_hit(0, |p| p == SHARING.pid);
    let owners = std::collections::BTreeMap::new();
    assert_eq!(
        click_check_in(&[hit], 8, (1100.0, 300.0), &owners),
        Ok(None)
    );
}

#[test]
fn the_arrow_is_finders_window_for_the_click_guard() {
    let list = [popover_hit(0, |p| p == SHARING.pid)];
    let owners = std::collections::BTreeMap::new();
    // On the arrow the guard sees Finder's window, as the press goes
    // there; on the content the click takes the forwarding path.
    assert_eq!(
        click_check_in(&list, 8, (1100.0, 205.0), &owners),
        Ok(Some((FINDER, POPOVER)))
    );
    assert_eq!(click_check_in(&list, 8, (1100.0, 213.5), &owners), Ok(None));
    assert_eq!(
        topmost_hit_in(&list, (1100.0, 213.5)).map(|h| h.target),
        Some(SHARING)
    );
}

#[test]
fn real_click_reads_the_process_that_draws_the_point() {
    let list = [popover_hit(0, |p| p == SHARING.pid)];
    let at = |y| resolve_real_click(&list, &[FINDER], 101, |p| p == SHARING.pid, (1100.0, y));
    for (y, pid) in [
        (205.0, FINDER.pid),
        (212.5, FINDER.pid),
        (213.5, SHARING.pid),
    ] {
        let hit = at(y).unwrap();
        assert_eq!(hit.ax_pid, pid, "at y = {y}");
        assert_eq!(hit.window, FINDER);
        assert_eq!(hit.window_frame, POPOVER);
        assert_eq!(hit.menu, None);
    }
}

#[test]
fn a_press_on_the_arrow_goes_to_finder_and_one_on_the_content_to_sharing() {
    let list = [popover_hit(0, |p| p == SHARING.pid)];
    let goes_to = |at| topmost_hit_in(&list, at).map(|h| h.target);
    // On the arrow, above the content's top edge at y = 213.
    assert_eq!(goes_to((1100.0, 205.0)), Some(FINDER));
    assert_eq!(goes_to((1100.0, 212.5)), Some(FINDER));
    assert_eq!(goes_to((1100.0, 213.5)), Some(SHARING));
    assert_eq!(goes_to((1100.0, 300.0)), Some(SHARING));
    assert!(
        topmost_hit_in(&list, (1100.0, 205.0))
            .unwrap()
            .content
            .is_none()
    );
}

#[test]
fn a_click_on_a_window_covering_the_popover_stays_on_that_window() {
    const COVER: WindowTarget = WindowTarget {
        pid: 300,
        window_id: 70,
    };
    // Slightly larger than the popover, above it, and inside the inset
    // rule's 40 pt of the Share content.
    let cover = Rect::new(990.0, 190.0, 340.0, 400.0);
    let list = hit_list(
        vec![window(COVER, cover, 0), window(FINDER, POPOVER, 0)],
        vec![window(SHARING, CONTENT, 3)],
        24,
        25,
        101,
        |p| p == SHARING.pid,
    );
    assert_eq!(list[0].target, COVER);
    assert_eq!(list[0].content, None);
    assert_eq!(list[1].target, SHARING);
    assert_eq!(list[1].content, Some(CONTENT));
    assert_eq!(
        topmost_hit_in(&list, (1100.0, 300.0)).map(|h| h.target),
        Some(COVER)
    );
    // A file panel's exact window still gets its panel.
    let list = hit_list(
        vec![window(COVER, cover, 0), window(FINDER, POPOVER, 0)],
        vec![window(SHARING, POPOVER, 0)],
        24,
        25,
        101,
        |p| p == SHARING.pid,
    );
    assert_eq!(list[0].target, COVER);
    assert_eq!(list[1].target, SHARING);
    assert_eq!(list[1].content, None);
}

#[test]
fn keys_after_a_click_on_the_arrow_go_to_finder() {
    let list = [popover_hit(0, |p| p == SHARING.pid)];
    // The click focuses what it hit, and the popover stays open.
    let clicked = topmost_hit_in(&list, (1100.0, 205.0)).unwrap().target;
    assert_eq!(clicked, FINDER);
    let keys = focused_hit(&list, Some(clicked)).unwrap();
    assert_eq!(keys.target, FINDER);
    assert_eq!(keys.host, FINDER);
    assert!(!keys.needs_wake(&[]));
}

#[test]
fn keys_after_a_click_on_the_content_go_to_sharing() {
    let list = [popover_hit(0, |p| p == SHARING.pid)];
    let clicked = topmost_hit_in(&list, (1100.0, 300.0)).unwrap().target;
    assert_eq!(clicked, SHARING);
    let keys = focused_hit(&list, Some(clicked)).unwrap();
    assert_eq!(keys.target, SHARING);
    assert_eq!(keys.host, FINDER);
    assert_eq!(keys.content, Some(CONTENT));
    assert!(!keys.needs_wake(&[]));
}

#[test]
fn keys_after_focusing_a_file_panels_app_window_go_to_the_panel() {
    let list = hit_list(
        vec![window(FINDER, POPOVER, 0)],
        vec![window(SHARING, POPOVER, 0)],
        24,
        25,
        101,
        |p| p == SHARING.pid,
    );
    assert_eq!(focused_hit(&list, Some(FINDER)).unwrap().target, SHARING);
    assert!(focused_hit(&list, None).is_none());
}

#[test]
fn keys_on_an_unclicked_popover_send_no_wake_click() {
    let popover = popover_hit(0, |p| p == SHARING.pid);
    assert!(!popover.needs_wake(&[]));
    // A file panel at the app window's frame still gets its wake click,
    // once.
    let list = hit_list(
        vec![window(FINDER, POPOVER, 0)],
        vec![window(SHARING, POPOVER, 0)],
        24,
        25,
        101,
        |p| p == SHARING.pid,
    );
    let panel = list[0];
    assert_eq!(panel.target, SHARING);
    assert!(panel.content.is_none());
    assert!(panel.needs_wake(&[]));
    assert!(!panel.needs_wake(&[SHARING.window_id]));
}

#[test]
fn a_scroll_near_the_content_bottom_lands_inside_it() {
    let list = [popover_hit(0, |p| p == SHARING.pid)];
    // 5 pt above the bottom edge, which the popover and its content share.
    let at = (1100.0, 575.0);
    let hit = topmost_hit_in(&list, at).unwrap();
    assert_eq!(hit.target, SHARING);
    for routed in [Some(CONTENT), None] {
        let local = hit.scroll_location(at, routed);
        assert!((local.0 - 100.0).abs() < 0.000001);
        assert!((local.1 - 362.0).abs() < 0.000001);
        assert!(local.1 < CONTENT.height);
    }
    // An ordinary window keeps its window-relative point.
    let finder = Hit {
        target: FINDER,
        host: FINDER,
        bounds: POPOVER,
        layer: 0,
        content: None,
    };
    assert_eq!(finder.scroll_location(at, None), (100.0, 375.0));
    assert_eq!(finder.scroll_location(at, Some(POPOVER)), (100.0, 375.0));
}
