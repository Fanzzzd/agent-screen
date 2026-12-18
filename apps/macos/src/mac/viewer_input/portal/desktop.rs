//! A native click on empty wallpaper can reveal the desktop on every
//! display. Keep the entire rejected press on the private tap thread.
use super::{Point, PortalEventKind, cg};
use std::cell::Cell;
use std::time::{Duration, Instant};

thread_local! {
    static SCROLL_OWNER: Cell<Option<(u64, u32, i32, Instant)>> = const { Cell::new(None) };
    static REJECTED: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn recipient(visit: u64, kind: PortalEventKind, at: Point) -> Result<Option<i32>, ()> {
    let recipient = cg::hit_window_at(at).filter(|&id| id != 0).and_then(|id| {
        if kind == PortalEventKind::Scroll
            && let Some((v, w, pid, checked)) = SCROLL_OWNER.get()
            && (v, w) == (visit, id)
            && checked.elapsed() < Duration::from_millis(150)
        {
            return Some(pid);
        }
        let pid = cg::listed(id).filter(|w| w.layer >= 0)?.pid;
        if kind == PortalEventKind::Scroll {
            SCROLL_OWNER.set(Some((visit, id, pid, Instant::now())));
        }
        Some(pid)
    });
    if kind == PortalEventKind::Down(0) && recipient.is_none() {
        REJECTED.set(true);
        return Err(());
    }
    Ok(recipient)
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
