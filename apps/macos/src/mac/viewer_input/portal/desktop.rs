//! A native click on empty wallpaper can reveal the desktop on every
//! display. Keep the entire rejected press on the private tap thread.
use super::{Point, PortalEventKind, cg};
use std::cell::Cell;

thread_local! {
    static REJECTED: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn reject_press(kind: PortalEventKind, at: Point) -> bool {
    if kind != PortalEventKind::Down(0) {
        return false;
    }
    let window = cg::hit_window_at(at)
        .filter(|&id| id != 0)
        .and_then(cg::listed);
    let reject = window.is_none_or(|w| w.layer < 0);
    REJECTED.set(reject);
    reject
}

pub(super) fn rejected_tail(kind: PortalEventKind) -> bool {
    match kind {
        PortalEventKind::Down(0) => {
            REJECTED.set(false);
            false
        }
        PortalEventKind::Drag(0) => REJECTED.get(),
        PortalEventKind::Up(0) => REJECTED.take(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PortalEventKind::{Down, Drag, Up};

    #[test]
    fn rejected_left_press_survives_other_buttons_but_not_a_new_press() {
        REJECTED.set(true);
        assert!(!rejected_tail(Down(1)));
        assert!(rejected_tail(Drag(0)));
        assert!(!rejected_tail(Up(1)));
        assert!(rejected_tail(Up(0)));
        assert!(!rejected_tail(Up(0)));
        REJECTED.set(true);
        assert!(!rejected_tail(Down(0)));
        assert!(!rejected_tail(Drag(0)));
        assert!(!rejected_tail(Up(0)));
    }
}
