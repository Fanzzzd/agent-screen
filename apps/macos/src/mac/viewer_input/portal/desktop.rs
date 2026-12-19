//! A native click on empty wallpaper can reveal the desktop on every
//! display. Keep the entire rejected press on the private tap thread.
use super::{PORTAL, Point, PortalEventKind, PortalRuntime, Rect, cg};
use crate::mac::ax;
use crate::model::{DisplayRole, WindowTarget};
use agent_screen_model::{open_menu::Listed, viewer_portal::PortalStep};
use dispatch2::{DispatchQueue, DispatchQueueGlobalPriority, DispatchTime, GlobalQueueIdentifier};
use std::cell::Cell;
use std::time::{Duration, Instant};

thread_local! {
    static SCROLL_OWNER: Cell<Option<(u64, u32, i32, Instant)>> = const { Cell::new(None) };
    static REJECTED: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn recipient(
    visit: u64,
    kind: PortalEventKind,
    at: Point,
) -> Result<Option<(i32, Option<Listed>)>, ()> {
    let recipient = cg::hit_window_at(at).filter(|&id| id != 0).and_then(|id| {
        if kind == PortalEventKind::Scroll
            && let Some((v, w, pid, checked)) = SCROLL_OWNER.get()
            && (v, w) == (visit, id)
            && checked.elapsed() < Duration::from_millis(150)
        {
            return Some((pid, None));
        }
        let w = cg::listed(id).filter(|w| w.layer >= 0)?;
        let pid = w.pid;
        if kind == PortalEventKind::Scroll {
            SCROLL_OWNER.set(Some((visit, id, pid, Instant::now())));
        }
        Some((
            pid,
            (kind == PortalEventKind::Down(0) && w.layer == 0).then_some(w),
        ))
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

#[derive(Clone, Copy)]
pub(super) struct Press {
    window: Listed,
    from: Point,
    start: Instant,
    state: DragState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragState {
    Pressed,
    Moving,
    Released,
}

impl Press {
    fn same_press(self, rt: &PortalRuntime, state: DragState) -> bool {
        rt.press
            .is_some_and(|p| p.start == self.start && p.state == state)
    }

    fn detect_translation(self) {
        let initial = self.window.bounds;
        let Some(live) = cg::listed(self.window.window).filter(|w| w.pid == self.window.pid) else {
            return;
        };
        if (live.bounds.width - initial.width).abs() >= 1.
            || (live.bounds.height - initial.height).abs() >= 1.
            || (live.bounds.x - initial.x).hypot(live.bounds.y - initial.y) < 1.
        {
            return;
        }
        let mut rt = PORTAL.lock();
        if self.same_press(&rt, DragState::Moving) {
            rt.model.grab_window(initial, self.from);
        }
    }

    // Some apps move a custom window asynchronously after mouseUp.
    fn check_release(self, display: u32, area: Rect, to: Point) {
        let current = || {
            self.same_press(&PORTAL.lock(), DragState::Released)
                && cg::window_display_role(display) == DisplayRole::Agent
                && cg::display_bounds(display) == area
        };
        if !current() {
            return;
        }
        let window = self.window;
        let Some(live) = cg::listed(window.window).filter(|w| w.pid == window.pid && w.layer == 0)
        else {
            return;
        };
        if area.contains(live.bounds.mid()) || crate::mac::activity::session_pause().is_some() {
            return;
        }
        let (x, y) = agent_screen_model::viewer_press::dragged_window_origin(
            window.bounds,
            self.from,
            to,
            area,
        );
        let target = WindowTarget {
            pid: window.pid,
            window_id: window.window,
        };
        let frame = Rect::new(x, y, window.bounds.width, window.bounds.height);
        if let Err(err) = ax::set_frame_asked_if(target, frame, current) {
            tracing::debug!("Viewer drag: window return failed: {err:?}");
        }
    }
}

fn after(ms: u64, f: impl FnOnce() + Send + 'static) {
    let at = DispatchTime::try_from(Duration::from_millis(ms)).unwrap_or(DispatchTime::NOW);
    if queue().after(at, f).is_err() {
        tracing::warn!("Viewer drag: could not schedule window check");
    }
}

impl PortalRuntime {
    pub(super) fn press_window(&mut self, window: Listed, from: Point) {
        let Some(g) = self.model.geometry() else {
            return;
        };
        if !g.display_bounds.contains(window.bounds.mid()) || !window.bounds.contains(from) {
            return;
        }
        let press = Press {
            window,
            from,
            start: Instant::now(),
            state: DragState::Pressed,
        };
        self.press = Some(press);
        if ax::in_title_strip(window.bounds, from) {
            self.model.grab_window(window.bounds, from);
            // The unified title strip can also contain editable fields and sliders.
            queue().exec_async(move || {
                let Some(e) = ax::element_at(window.pid, from) else {
                    return;
                };
                if matches!(
                    ax::string_attribute(&e, "AXRole").as_deref(),
                    Some(
                        "AXTextField"
                            | "AXTextArea"
                            | "AXSlider"
                            | "AXScrollBar"
                            | "AXLink"
                            | "AXButton"
                            | "AXRow"
                            | "AXCell"
                            | "AXTabGroup"
                            | "AXWebArea"
                    )
                ) {
                    let mut rt = PORTAL.lock();
                    if press.same_press(&rt, DragState::Pressed) {
                        rt.model.release_window();
                    }
                }
            });
        }
    }

    pub(super) fn track_window(
        &mut self,
        kind: PortalEventKind,
        step: &PortalStep,
        window_drag: bool,
    ) {
        let Some(press) = &mut self.press else {
            return;
        };
        match (kind, step) {
            (PortalEventKind::Drag(0), PortalStep::Route { .. })
                if press.state == DragState::Pressed =>
            {
                press.state = DragState::Moving;
                if !window_drag {
                    let captured = *press;
                    after(32, move || captured.detect_translation());
                }
            }
            (
                PortalEventKind::Up(0),
                PortalStep::Route { target, .. } | PortalStep::DeliverThenExit { target, .. },
            ) if window_drag && press.state == DragState::Moving => {
                press.state = DragState::Released;
                let captured = *press;
                let to = *target;
                if let Some(g) = self.model.geometry() {
                    after(160, move || {
                        captured.check_release(g.display, g.display_bounds, to);
                    });
                }
            }
            (PortalEventKind::Down(_) | PortalEventKind::Up(0), _) => self.press = None,
            _ if !self.model.has_buttons_held() => self.press = None,
            _ => {}
        }
    }
}

fn queue() -> dispatch2::DispatchRetained<DispatchQueue> {
    DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
        DispatchQueueGlobalPriority::Default,
    ))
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
