//! Window constraints belong to the press that produced the observations.

use super::{
    ActivePortal, MotionMode, Point, PortalEventKind, PortalStep, Primary, Rect, ViewerPortal,
    clamp_to_entry, close_pt, is_valid_rect,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WindowHit {
    Unclassified,
    Title,
    Control,
    Sheet,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Pressed,
    Title,
    Observing,
    Moving,
    Released,
}

/// Identity of a single left press, including consecutive presses on the same window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowPress(u64);

#[derive(Clone, Copy, Debug)]
pub(super) struct Tracking {
    id: WindowPress,
    frame: Rect,
    from: Point,
    phase: Phase,
}

impl WindowPress {
    /// Whether a sample of this press can still change the window constraint.
    pub fn sampling(self, portal: &ViewerPortal, settled: bool) -> bool {
        match portal.phase(self) {
            Some(Phase::Observing) => {
                settled
                    || portal
                        .active
                        .as_ref()
                        .is_some_and(|a| a.window_drag.is_some())
            }
            Some(Phase::Moving) => settled,
            _ => false,
        }
    }

    /// A custom title bar can move its window after mouseUp. Only repair a
    /// translation of the original frame while the same release is current.
    pub fn repair(self, portal: &ViewerPortal, live: Rect, area: Rect, to: Point) -> Option<Rect> {
        let p = portal.tracking?;
        if !self.released(portal) || !escaped(live, area) || !window_translated(p.frame, live) {
            return None;
        }
        let (x, y) = crate::viewer_press::dragged_window_origin(p.frame, p.from, to, area);
        Some(Rect { x, y, ..p.frame })
    }

    pub fn released(self, portal: &ViewerPortal) -> bool {
        portal.phase(self) == Some(Phase::Released)
    }
}

fn escaped(frame: Rect, area: Rect) -> bool {
    !area.contains(frame.mid())
        || (frame.width <= area.width && (frame.x < area.x || frame.max_x() > area.max_x()))
        || (frame.height <= area.height && (frame.y < area.y || frame.max_y() > area.max_y()))
}

fn window_translated(start: Rect, frame: Rect) -> bool {
    (frame.width - start.width).abs() < 1.
        && (frame.height - start.height).abs() < 1.
        && super::dist_sq((frame.x, frame.y), (start.x, start.y)) >= 1.
}

impl ViewerPortal {
    /// Protect the first drag even if a custom title bar moves its window asynchronously.
    pub fn press_window(&mut self, frame: Rect, hit: WindowHit) -> Option<WindowPress> {
        let active = self.active.as_mut()?;
        let from = active.last_target;
        if !is_valid_rect(frame)
            || !matches!(active.primary, Primary::Pressed(_))
            || !frame.inset(4., 4.).contains(from)
            || matches!(hit, WindowHit::Control | WindowHit::Sheet)
        {
            return None;
        }
        self.next_press = self.next_press.wrapping_add(1);
        let id = WindowPress(self.next_press);
        let phase = if hit == WindowHit::Title {
            Phase::Title
        } else {
            Phase::Pressed
        };
        let press = Tracking {
            id,
            frame,
            from,
            phase,
        };
        active.window_drag = Some(WindowDrag::new(&press, active));
        self.tracking = Some(press);
        Some(id)
    }

    fn release_window(&mut self) {
        if let Some(a) = &mut self.active
            && let Some(drag) = a.window_drag.take()
            && a.primary == Primary::Dragging
        {
            a.projection_dirty = true;
            a.virtual_pos = if a.motion_mode == MotionMode::Absolute {
                drag.unconstrained
            } else {
                clamp_to_entry(drag.unconstrained, a.geometry.active_entry())
            };
        }
    }

    fn phase(&self, id: WindowPress) -> Option<Phase> {
        self.tracking.filter(|p| p.id == id).map(|p| p.phase)
    }

    pub fn window_press(&self) -> Option<WindowPress> {
        self.tracking.map(|p| p.id)
    }

    pub fn window_hit(&mut self, id: WindowPress, hit: WindowHit) {
        let Some(p) = self.tracking.as_mut().filter(|p| p.id == id) else {
            return;
        };
        match hit {
            WindowHit::Control if p.phase == Phase::Moving => {}
            WindowHit::Sheet | WindowHit::Control => self.cancel_window_press(),
            WindowHit::Title if p.phase == Phase::Pressed => p.phase = Phase::Title,
            WindowHit::Title if p.phase == Phase::Observing => p.confirm(self.active.as_mut()),
            _ => {}
        }
    }

    /// A probe may arrive after release or during an unrelated press.
    pub fn window_frame(&mut self, id: WindowPress, live: Option<Rect>, settled: bool) {
        let Some(p) = self.tracking.as_mut().filter(|p| p.id == id) else {
            return;
        };
        match p.phase {
            Phase::Observing if live.is_some_and(|frame| window_translated(p.frame, frame)) => {
                p.confirm(self.active.as_mut());
            }
            Phase::Observing if live == Some(p.frame) => {
                self.release_window();
                return;
            }
            Phase::Observing => {
                self.cancel_window_press();
                return;
            }
            Phase::Moving => {}
            _ => return,
        }
        if settled && let (Some(active), Some(frame)) = (&mut self.active, live) {
            active.settle_window(frame);
        }
    }

    pub fn cancel_window_press(&mut self) {
        self.tracking = None;
        self.release_window();
    }

    pub(super) fn track_press(&mut self, kind: PortalEventKind, step: &PortalStep) {
        use PortalEventKind::{Down, Drag, Up};
        let held = self.has_buttons_held();
        let Some(p) = &mut self.tracking else { return };
        match (kind, step) {
            (Drag(0), PortalStep::Route { .. }) => {
                p.phase = match p.phase {
                    Phase::Pressed => Phase::Observing,
                    Phase::Title => Phase::Moving,
                    phase => phase,
                };
            }
            (Up(0), PortalStep::Route { .. } | PortalStep::DeliverThenExit { .. })
                if matches!(p.phase, Phase::Observing | Phase::Moving) =>
            {
                p.phase = Phase::Released;
            }
            (Down(0) | Up(0), _) => self.tracking = None,
            (Down(_), _) if p.phase == Phase::Released => self.tracking = None,
            _ if p.phase != Phase::Released && !held => self.tracking = None,
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct WindowDrag {
    relative_frame: Rect,
    limits: (Point, Point),
    pub(super) unconstrained: Point,
}

impl Tracking {
    fn confirm(&mut self, active: Option<&mut ActivePortal>) {
        self.phase = Phase::Moving;
        if let Some(active) = active
            && active.window_drag.is_none()
        {
            active.window_drag = Some(WindowDrag::new(self, active));
            active.projection_dirty = true;
        }
    }
}

impl WindowDrag {
    fn new(press: &Tracking, active: &ActivePortal) -> Self {
        let relative_frame = press.frame.offset(-press.from.0, -press.from.1);
        Self {
            relative_frame,
            limits: window_limits(active.geometry, relative_frame),
            unconstrained: active.virtual_pos,
        }
    }

    pub(super) fn update_geometry(&mut self, geometry: super::PortalGeometry) {
        self.limits = window_limits(geometry, self.relative_frame);
    }
}

impl ActivePortal {
    // `AppKit` can change the grab offset when a native window snaps to a
    // screen edge. Only a settled same-size frame can establish a new one.
    fn settle_window(&mut self, frame: Rect) {
        let Some(drag) = &mut self.window_drag else {
            return;
        };
        let at = self.last_target;
        let expected = drag.relative_frame.offset(at.0, at.1);
        if !escaped(frame, self.geometry.display_bounds)
            && frame.contains(at)
            && (frame.width - expected.width).abs() < 1.
            && (frame.height - expected.height).abs() < 1.
            && !close_pt((expected.x, expected.y), (frame.x, frame.y), 2.)
        {
            drag.relative_frame = frame.offset(-at.0, -at.1);
            drag.update_geometry(self.geometry);
        }
    }

    pub(super) fn constrain_drag(
        &mut self,
        kind: PortalEventKind,
        at: Point,
        absolute: bool,
    ) -> Point {
        let Some(drag) = &mut self.window_drag else {
            return at;
        };
        if kind.moves_pointer() {
            drag.unconstrained = if absolute {
                at
            } else {
                (
                    drag.unconstrained.0 + (at.0 - self.virtual_pos.0),
                    drag.unconstrained.1 + (at.1 - self.virtual_pos.1),
                )
            };
        }
        let (min, max) = drag.limits;
        (at.0.clamp(min.0, max.0), at.1.clamp(min.1, max.1))
    }
}

fn window_limits(g: super::PortalGeometry, frame: Rect) -> (Point, Point) {
    let mut area = g.display_bounds;
    let menu = g.menu_height();
    if frame.height <= area.height - menu {
        area.y += menu;
        area.height -= menu;
    }
    let (min, max) = crate::viewer_press::window_origin_limits(frame, area);
    // AppKit can track the whole-point hardware cursor with a fractional
    // grab offset. Both the event and the rounded point must fit.
    let axis = |min: f64, max: f64| {
        let (first, last) = (min.ceil(), max.floor());
        if first <= last {
            (first, last)
        } else {
            (min, max)
        }
    };
    let (left, right) = axis(min.0 - frame.x, max.0 - frame.x);
    let (top, bottom) = axis(min.1 - frame.y, max.1 - frame.y);
    (
        super::agent_to_viewer((left, top), g.display_bounds, g.picture),
        super::agent_to_viewer((right, bottom), g.display_bounds, g.picture),
    )
}
