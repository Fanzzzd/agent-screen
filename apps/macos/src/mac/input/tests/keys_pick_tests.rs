use super::super::keyboard::choose_for_keys;
use super::super::routing::Hit;
use crate::model::{Rect, WindowTarget};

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
    let picked = choose_for_keys(&list, DISPLAY, Some(old.target), &[1]);
    assert_eq!(picked.map(|h| h.target), Some(new.target));
    // Once recorded, the focused window keeps the keys.
    let picked = choose_for_keys(&list, DISPLAY, Some(old.target), &[1, 2]);
    assert_eq!(picked.map(|h| h.target), Some(old.target));
}

#[test]
fn another_apps_new_window_does_not_take_the_keys() {
    let old = doc(10, 1);
    let other = doc(20, 3);
    let picked = choose_for_keys(&[other, old], DISPLAY, Some(old.target), &[1]);
    assert_eq!(picked.map(|h| h.target), Some(old.target));
}
