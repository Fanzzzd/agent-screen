//! A native click on empty wallpaper can reveal the desktop on every
//! display. Keep the entire rejected press on the private tap thread.
use super::{PORTAL, Point, PortalEventKind, PortalRuntime, Rect, cg};
use crate::mac::ax;
use crate::model::{DisplayRole, WindowTarget};
use agent_screen_model::{
    open_menu::Listed,
    viewer_portal::{PortalStep, WindowHit as Hit, WindowPress},
};
use dispatch2::{DispatchQueue, DispatchQueueGlobalPriority, DispatchTime, GlobalQueueIdentifier};
use std::cell::Cell;
use std::time::{Duration, Instant};

thread_local! {
    static SCROLL_OWNER: Cell<Option<(u64, u32, i32, Instant)>> = const { Cell::new(None) };
    static REJECTED: Cell<u32> = const { Cell::new(0) };
}

pub(super) fn recipient(
    visit: u64,
    display: u32,
    kind: PortalEventKind,
    at: Point,
) -> Result<Option<(i32, Option<Listed>)>, ()> {
    let recipient = cg::hit_window_at(at).filter(|&id| id != 0).and_then(|id| {
        if kind == PortalEventKind::Scroll
            && let Some((v, w, pid, checked)) = SCROLL_OWNER.get()
            && (v, w) == (visit, id)
            && checked.elapsed() < Duration::from_millis(150)
        {
            return Some(Ok((pid, None)));
        }
        let w = cg::listed(id).filter(|w| w.layer >= 0)?;
        let area = cg::display_bounds(display);
        if w.pid == crate::num::own_pid()
            || !belongs(w.bounds, area, || {
                cg::active_displays()
                    .into_iter()
                    .filter(|&id| id != display)
                    .map(cg::display_bounds)
                    .collect()
            })
        {
            return Some(Err(()));
        }
        let pid = w.pid;
        if kind == PortalEventKind::Scroll {
            SCROLL_OWNER.set(Some((visit, id, pid, Instant::now())));
        }
        Some(Ok((
            pid,
            (kind == PortalEventKind::Down(0) && matches!(w.layer, 0 | 3 | 8)).then_some(w),
        )))
    });
    if (kind == PortalEventKind::Down(0) && recipient.is_none())
        || matches!(recipient, Some(Err(())))
    {
        if let PortalEventKind::Down(b) = kind {
            REJECTED.set(REJECTED.get() | mask(b));
        }
        return Err(());
    }
    recipient.transpose()
}

fn belongs(bounds: Rect, area: Rect, others: impl FnOnce() -> Vec<Rect>) -> bool {
    area.contains(bounds.mid())
        || agent_screen_model::arrangement::window_belongs_to_area(&bounds, &area, &others())
}

fn mask(b: u8) -> u32 {
    1u32.checked_shl(b.into()).unwrap_or(0)
}

pub(super) fn rejected_tail(kind: PortalEventKind) -> bool {
    let before = REJECTED.get();
    match kind {
        PortalEventKind::Down(b) | PortalEventKind::Up(b) => {
            REJECTED.set(before & !mask(b));
            matches!(kind, PortalEventKind::Up(_)) && before & mask(b) != 0
        }
        PortalEventKind::Drag(b) => before & mask(b) != 0,
        _ => false,
    }
}

fn window_hit(window: Listed, at: Point, hit: ax::PointerHit) -> Hit {
    let ax::PointerHit::Other(element) = hit else {
        return Hit::Control;
    };
    if !ax::in_title_strip(window.bounds, at) {
        return Hit::Unclassified;
    }
    let target = WindowTarget {
        pid: window.pid,
        window_id: window.window,
    };
    if ax::host_window_target(target) != target {
        Hit::Sheet
    } else if element.is_some_and(|e| ax::title_bar_element(target, window.bounds, at, e)) {
        Hit::Title
    } else {
        Hit::Unclassified
    }
}

pub(super) struct HitSample {
    window: Listed,
    at: Point,
    checked: Instant,
    hit: Hit,
}

// AppKit controls can block AX queries while tracking the mouse. Use
// the settled hover hit only for the same point, window and visit.
pub(in crate::mac::viewer_input) fn sample_hit(
    visit: u64,
    window: Listed,
    at: Point,
    pointer: ax::PointerHit,
) {
    if !matches!(window.layer, 0 | 3 | 8) {
        return;
    }
    let checked = Instant::now();
    let hit = window_hit(window, at, pointer);
    let mut rt = PORTAL.lock();
    if rt.visit == visit && rt.model.target() == Some(at) && !rt.model.has_buttons_held() {
        rt.hit = Some(HitSample {
            window,
            at,
            checked,
            hit,
        });
    }
}

#[derive(Clone, Copy)]
pub(super) struct Press {
    window: Listed,
    id: WindowPress,
    last_drag: Option<Instant>,
}

impl Press {
    fn current(self, rt: &PortalRuntime) -> bool {
        rt.model.window_press() == Some(self.id)
    }

    fn target(self) -> WindowTarget {
        WindowTarget {
            pid: self.window.pid,
            window_id: self.window.window,
        }
    }

    fn sample_frame(self) {
        let rt = PORTAL.lock();
        let Some(at) = rt
            .press
            .filter(|_| self.current(&rt))
            .and_then(|p| p.last_drag)
        else {
            return;
        };
        let settled = at.elapsed() >= Duration::from_millis(32);
        let sample = self.id.sampling(&rt.model, settled);
        drop(rt);
        if !sample {
            if !settled {
                after(32, move || self.sample_frame());
            }
            return;
        }
        let live = cg::listed(self.window.window)
            .filter(|w| w.pid == self.window.pid && w.layer == self.window.layer)
            .map(|w| w.bounds);
        let mut rt = PORTAL.lock();
        if !self.current(&rt) {
            return;
        }
        let settled = settled && rt.press.is_some_and(|p| p.last_drag == Some(at));
        rt.model.window_frame(self.id, live, settled);
        if !self.current(&rt) {
            rt.press = None;
        } else if !settled {
            after(32, move || self.sample_frame());
        } else if let Some(p) = &mut rt.press {
            p.last_drag = None;
        }
    }

    // Some apps move a custom window asynchronously after mouseUp.
    fn check_release(self, display: u32, area: Rect, to: Point) {
        let current = || {
            self.id.released(&PORTAL.lock().model)
                && cg::window_display_role(display) == DisplayRole::Agent
                && cg::display_bounds(display) == area
        };
        if !current() {
            return;
        }
        let window = self.window;
        let Some(live) =
            cg::listed(window.window).filter(|w| w.pid == window.pid && w.layer == window.layer)
        else {
            return;
        };
        let Some(frame) = self.id.repair(&PORTAL.lock().model, live.bounds, area, to) else {
            return;
        };
        let target = self.target();
        if crate::mac::activity::session_pause().is_some()
            || ax::host_window_target(target) != target
        {
            return;
        }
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
        let hit = self
            .hit
            .take()
            .filter(|s| {
                s.window == window
                    && s.at == from
                    && s.checked.elapsed() < Duration::from_millis(500)
            })
            .map(|s| s.hit);
        let Some(id) = self
            .model
            .press_window(window.bounds, hit.unwrap_or(Hit::Unclassified))
        else {
            return;
        };
        self.press = Some(Press {
            window,
            id,
            last_drag: None,
        });
        if hit.is_none() {
            queue().exec_async(move || {
                if let Ok(pointer) = ax::pointer_hit(window.pid, from) {
                    let hit = window_hit(window, from, pointer);
                    PORTAL.lock().model.window_hit(id, hit);
                }
            });
        }
    }

    pub(super) fn end_window_tracking(&mut self, preempted: bool) {
        if preempted || self.press.is_none_or(|p| !p.id.released(&self.model)) {
            self.press = None;
            self.model.cancel_window_press();
        }
    }

    pub(super) fn track_window(&mut self, kind: PortalEventKind, step: &PortalStep) {
        let Some(press) = &mut self.press else { return };
        if self.model.window_press() != Some(press.id) {
            self.press = None;
            return;
        }
        match (kind, step) {
            (PortalEventKind::Drag(0), PortalStep::Route { .. })
                if !press.id.released(&self.model) =>
            {
                if press.last_drag.replace(Instant::now()).is_none() {
                    let captured = *press;
                    after(32, move || captured.sample_frame());
                }
            }
            (
                PortalEventKind::Up(0),
                PortalStep::Route { target, .. } | PortalStep::DeliverThenExit { target, .. },
            ) if press.id.released(&self.model) => {
                let captured = *press;
                let to = *target;
                if let Some(g) = self.model.geometry() {
                    after(160, move || {
                        captured.check_release(g.display, g.display_bounds, to);
                        let mut rt = PORTAL.lock();
                        if captured.id.released(&rt.model) {
                            rt.end_window_tracking(true);
                        }
                    });
                }
            }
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

    fn pressed(bounds: Rect) -> PortalRuntime {
        let mut rt = PortalRuntime::new();
        let display = Rect::new(1280., -800., 1280., 800.);
        let image = Rect::new(100., 100., 640., 400.);
        let users = [Rect::new(0., 0., 1280., 800.)];
        let geometry = super::super::PortalGeometry::new(7, 42, image, display, 24., true);
        rt.model.set_geometry(Some(geometry), &users);
        let from = rt
            .model
            .activate(
                geometry,
                Down(0),
                image.mid(),
                crate::mac::clock::now(),
                &users,
                Vec::new(),
            )
            .unwrap();
        let window = Listed {
            window: 8,
            pid: 100,
            layer: 0,
            alpha: 1.,
            bounds,
        };
        rt.hit = Some(HitSample {
            window,
            at: from,
            hit: Hit::Unclassified,
            checked: Instant::now(),
        });
        rt.press_window(window, from);
        rt
    }

    #[test]
    fn fast_custom_window_drag_stays_inside_before_the_first_frame_update() {
        use agent_screen_model::viewer_portal::{PortalInput, PortalMotion};
        let bounds = Rect::new(1600., -644., 640., 488.);
        let mut rt = pressed(bounds);
        let from = rt.model.target().unwrap();
        let input = PortalInput {
            kind: Drag(0),
            raw: from,
            motion: PortalMotion::Relative((-500., 30.)),
            timestamp: crate::mac::clock::now(),
            any_button_down: true,
        };
        let PortalStep::Route { target, .. } =
            rt.model.prepare(input, &[]).deliver(|| None, |_| None)
        else {
            panic!("missing drag")
        };
        assert!(
            (bounds.x + target.0 - from.0 - 1280.).abs() < 0.01,
            "left edge landed at {}",
            bounds.x + target.0 - from.0
        );
    }

    #[test]
    fn a_control_on_a_full_size_window_owns_its_first_drag() {
        use agent_screen_model::viewer_portal::{PortalInput, PortalMotion};
        let mut rt = pressed(Rect::new(1280., -800., 1280., 800.));
        let from = rt.model.target().unwrap();
        let window = rt.press.take().unwrap().window;
        rt.model.cancel_window_press();
        rt.hit = Some(HitSample {
            window,
            at: from,
            hit: window_hit(window, from, ax::PointerHit::Control(None)),
            checked: Instant::now(),
        });
        rt.press_window(window, from);
        let input = PortalInput {
            kind: Drag(0),
            raw: from,
            motion: PortalMotion::Relative((12., 0.)),
            timestamp: crate::mac::clock::now(),
            any_button_down: true,
        };
        assert!(rt.hit.is_none());
        assert!(rt.model.window_press().is_none());
        assert!(
            matches!(rt.model.prepare(input, &[]).deliver(||None, |_|None), PortalStep::Route { target, .. } if target.0 > from.0 + 23.)
        );
    }

    #[test]
    fn reject_a_foreign_window_but_accept_an_oversized_window_centered_offscreen() {
        let area = Rect::new(1280., 0., 1280., 800.);
        let overlaps = Rect::new(800., 0., 640., 488.);
        assert!(!belongs(overlaps, area, || vec![Rect::new(
            0., 0., 1280., 800.
        )]));
        assert!(belongs(overlaps, area, Vec::new));
        assert!(belongs(area, area, || panic!("no display scan needed")));
    }

    #[test]
    fn rejected_left_press_survives_other_buttons_but_not_a_new_press() {
        REJECTED.set(1);
        assert!(!rejected_tail(Down(1)));
        assert!(rejected_tail(Drag(0)));
        assert!(!rejected_tail(Up(1)));
        assert!(rejected_tail(Up(0)));
        assert!(!rejected_tail(Up(0)));
        REJECTED.set(1);
        assert!(!rejected_tail(Down(0)));
        assert!(!rejected_tail(Drag(0)));
        assert!(!rejected_tail(Up(0)));
    }
}
