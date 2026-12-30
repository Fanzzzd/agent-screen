use super::super::keyboard::choose_for_keys;
use super::super::routing::Hit;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::key_window::{Focus, KeyTarget, Loss};

fn focus(hit: Hit) -> Focus {
    Focus::Window(KeyTarget {
        target: hit.target,
        host: hit.host,
        app: "TextEdit".into(),
        title: "a.txt".into(),
    })
}

const DISPLAY: Rect = Rect::new(0.0, 0.0, 1000.0, 800.0);

fn doc(pid: i32, window_id: u32) -> Hit {
    let target = WindowTarget { pid, window_id };
    Hit {
        target,
        host: target,
        bounds: Rect::new(100.0, 100.0, 400.0, 300.0),
        layer: 0,
        content: None,
    }
}

#[test]
fn a_window_opened_since_the_last_pick_takes_the_keys() {
    let old = doc(10, 1);
    let new = doc(10, 2);
    // cmd+n put the new window in front of the focused one.
    let list = [new, old];
    let picked = choose_for_keys(&list, DISPLAY, &focus(old), Some(&[1]), |_| false).unwrap();
    assert_eq!(picked.map(|h| h.target), Some(new.target));
    // Once recorded, the focused window keeps the keys.
    let picked = choose_for_keys(&list, DISPLAY, &focus(old), Some(&[1, 2]), |_| false).unwrap();
    assert_eq!(picked.map(|h| h.target), Some(old.target));
}

#[test]
fn another_apps_new_window_does_not_take_the_keys() {
    let old = doc(10, 1);
    let other = doc(20, 3);
    let picked =
        choose_for_keys(&[other, old], DISPLAY, &focus(old), Some(&[1]), |_| false).unwrap();
    assert_eq!(picked.map(|h| h.target), Some(old.target));
}

#[test]
fn stale_and_taken_back_targets_block_retries_until_refocused() {
    let old = doc(10, 1);
    let other = doc(20, 2);
    for taken in [false, true] {
        let mut worker = super::super::worker::Worker::new();
        worker.focused = focus(old);
        if taken {
            worker.focused.forget_target(old.target);
        }
        for _ in 0..2 {
            assert!(worker.choose(&[other], DISPLAY).is_none());
            let lost = worker.lost.take().unwrap();
            assert_eq!(lost.window.title, "a.txt");
            assert_eq!(lost.reason, if taken { Loss::Left } else { Loss::Closed });
        }
        worker.focused = focus(other);
        assert_eq!(
            worker.choose(&[other], DISPLAY).unwrap().target,
            other.target
        );
    }
}

#[test]
fn a_hidden_tab_elsewhere_blocks_even_a_sibling_but_a_closed_panel_does_not() {
    let panel = Hit {
        host: doc(10, 5).target,
        ..doc(99, 1)
    };
    let sibling = doc(10, 2);
    let list = [doc(20, 3), sibling];
    let pick = |away| choose_for_keys(&list, DISPLAY, &focus(panel), Some(&[]), |_| away);
    assert_eq!(pick(true).err().unwrap().reason, Loss::Left);
    assert_eq!(pick(false).unwrap().unwrap().target, sibling.target);
}

#[test]
fn a_visible_window_on_another_display_blocks_even_a_sibling() {
    let old = doc(10, 1);
    let away = Hit {
        bounds: old.bounds.offset(1000., 0.),
        ..old
    };
    let lost = choose_for_keys(&[doc(10, 2), away], DISPLAY, &focus(old), Some(&[]), |_| {
        false
    });
    assert_eq!(lost.err().unwrap().reason, Loss::Left);
}

#[test]
fn a_remote_panel_reassigned_to_a_different_host_cannot_take_keys() {
    let panel = Hit {
        host: doc(10, 5).target,
        ..doc(99, 1)
    };
    let other = Hit {
        host: doc(20, 6).target,
        ..panel
    };
    let lost = choose_for_keys(&[other], DISPLAY, &focus(panel), Some(&[]), |_| false);
    assert_eq!(lost.err().unwrap().reason, Loss::Closed);
}

#[test]
fn the_window_a_call_names_gets_its_keys_beside_another_of_the_app() {
    let (named, other) = (doc(10, 1), doc(10, 2));
    let mut worker = super::super::worker::Worker::new();
    worker.focused = focus(named);
    worker.named = Some(named.target);
    let picked = worker.choose(&[other, named], DISPLAY);
    assert_eq!(picked.map(|h| h.target), Some(named.target));
    // One that its own keys opened takes the next.
    worker.known = Some(vec![1]);
    let picked = worker.choose(&[other, named], DISPLAY);
    assert_eq!(picked.map(|h| h.target), Some(other.target));
    // Once it closes, no other takes them.
    assert!(worker.choose(&[other], DISPLAY).is_none());
    assert_eq!(worker.lost.unwrap().reason, Loss::Closed);
}
