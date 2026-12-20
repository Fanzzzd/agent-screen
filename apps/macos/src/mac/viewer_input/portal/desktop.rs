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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Title,
    Control,
    Unclassified,
    Sheet,
}

fn title_hit(window: Listed, at: Point) -> Hit {
    let target = WindowTarget {
        pid: window.pid,
        window_id: window.window,
    };
    if let Some(e) = ax::element_at(window.pid, at)
        && matches!(
            ax::string_attribute(&e, "AXRole").as_deref(),
            Some(
                "AXButton"
                    | "AXPopUpButton"
                    | "AXMenuButton"
                    | "AXTextField"
                    | "AXTextArea"
                    | "AXComboBox"
                    | "AXSlider"
                    | "AXScrollBar"
                    | "AXLink"
                    | "AXRow"
                    | "AXCell"
                    | "AXRadioButton"
                    | "AXCheckBox"
                    | "AXSplitter"
            )
        )
    {
        return Hit::Control;
    }
    if ax::host_window_target(target) != target {
        Hit::Sheet
    } else if ax::on_title_bar(target, window.bounds, at) {
        Hit::Title
    } else {
        Hit::Unclassified
    }
}

pub(super) struct TitleSample {
    window: Listed,
    at: Point,
    checked: Instant,
    hit: Hit,
}

// AppKit controls can block AX queries while tracking the mouse. Use
// the settled hover hit only for the same point, window and visit.
pub(in crate::mac::viewer_input) fn sample_title(visit: u64, window: Listed, at: Point) {
    if !ax::in_title_strip(window.bounds, at) || !matches!(window.layer, 0 | 3 | 8) {
        return;
    }
    let checked = Instant::now();
    let hit = title_hit(window, at);
    let mut rt = PORTAL.lock();
    if rt.visit == visit && rt.model.target() == Some(at) && !rt.model.has_buttons_held() {
        rt.title = Some(TitleSample {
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
    from: Point,
    start: Instant,
    last_drag: Option<Instant>,
    state: DragState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragState {
    Pressed,
    Title,
    Observing,
    Moving,
    Released,
}

impl Press {
    fn same_press(self, rt: &PortalRuntime, state: DragState) -> bool {
        rt.press
            .is_some_and(|p| p.start == self.start && p.state == state)
    }

    fn resolve_title(self, rt: &mut PortalRuntime, hit: Hit) {
        let Some(press) = rt.press.as_mut().filter(|p| p.start == self.start) else {
            return;
        };
        match hit {
            Hit::Control | Hit::Sheet if hit == Hit::Sheet || press.state != DragState::Moving => {
                rt.model.release_window();
                rt.press = None;
            }
            Hit::Title if press.state == DragState::Pressed => press.state = DragState::Title,
            Hit::Title if press.state == DragState::Observing => {
                press.state = DragState::Moving;
                if !rt.model.dragging_window() {
                    rt.model.grab_window(self.window.bounds, self.from);
                }
            }
            _ => {}
        }
    }

    fn target(self) -> WindowTarget {
        WindowTarget {
            pid: self.window.pid,
            window_id: self.window.window,
        }
    }

    fn translated(self, frame: Rect) -> bool {
        let start = self.window.bounds;
        (frame.width - start.width).abs() < 1.
            && (frame.height - start.height).abs() < 1.
            && (frame.x - start.x).hypot(frame.y - start.y) >= 1.
    }

    fn sample_frame(self) {
        let rt = PORTAL.lock();
        let Some(press) = rt
            .press
            .filter(|p| p.start == self.start && p.state != DragState::Released)
        else {
            return;
        };
        let probing = press.state == DragState::Observing && rt.model.dragging_window();
        drop(rt);
        let settled = press
            .last_drag
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(32));
        if !settled && !probing {
            after(32, move || self.sample_frame());
            return;
        }
        let live = cg::listed(self.window.window)
            .filter(|w| w.pid == self.window.pid && w.layer == self.window.layer)
            .map(|w| w.bounds);
        let mut rt = PORTAL.lock();
        let Some(current) = rt
            .press
            .filter(|p| p.start == self.start && p.state != DragState::Released)
        else {
            return;
        };
        current.confirm_translation(&mut rt, live);
        let Some(p) = &mut rt.press else { return };
        if !settled || p.last_drag != press.last_drag {
            after(32, move || self.sample_frame());
            return;
        }
        p.last_drag = None;
        if p.state == DragState::Moving
            && let Some(frame) = live
        {
            rt.model.settle_window(frame);
        }
    }

    fn confirm_translation(self, rt: &mut PortalRuntime, live: Option<Rect>) {
        if !self.same_press(rt, DragState::Observing) {
            return;
        }
        if live.is_some_and(|frame| self.translated(frame)) {
            if !rt.model.dragging_window() {
                rt.model.grab_window(self.window.bounds, self.from);
            }
            rt.press = Some(Self {
                state: DragState::Moving,
                ..self
            });
        } else {
            rt.model.release_window();
            if live.is_none_or(|f| f != self.window.bounds) {
                rt.press = None;
            }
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
        let Some(live) =
            cg::listed(window.window).filter(|w| w.pid == window.pid && w.layer == window.layer)
        else {
            return;
        };
        let frame = live.bounds;
        let escaped = !area.contains(frame.mid())
            || (frame.width <= area.width && (frame.x < area.x || frame.max_x() > area.max_x()))
            || (frame.height <= area.height && (frame.y < area.y || frame.max_y() > area.max_y()));
        if !escaped
            || !self.translated(frame)
            || crate::mac::activity::session_pause().is_some()
            || ax::host_window_target(self.target()) != self.target()
        {
            return;
        }
        let (x, y) = agent_screen_model::viewer_press::dragged_window_origin(
            window.bounds,
            self.from,
            to,
            area,
        );
        let target = self.target();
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
        if !window.bounds.inset(4., 4.).contains(from) {
            return;
        }
        let press = Press {
            window,
            from,
            start: Instant::now(),
            last_drag: None,
            state: DragState::Pressed,
        };
        self.press = Some(press);
        // AppKit permits performDrag from any view, including borderless
        // content. The first packet can cross a seam before a frame update.
        self.model.grab_window(window.bounds, from);
        if !ax::in_title_strip(window.bounds, from) {
            return;
        }
        if let Some(sample) = self.title.take().filter(|s| {
            s.window == window && s.at == from && s.checked.elapsed() < Duration::from_millis(500)
        }) {
            press.resolve_title(self, sample.hit);
        } else {
            queue().exec_async(move || {
                let hit = title_hit(window, from);
                press.resolve_title(&mut PORTAL.lock(), hit);
            });
        }
    }

    pub(super) fn end_window_tracking(&mut self, preempted: bool) {
        if preempted || self.press.is_none_or(|p| p.state != DragState::Released) {
            self.press = None;
        }
    }

    pub(super) fn track_window(&mut self, kind: PortalEventKind, step: &PortalStep) {
        let Some(press) = &mut self.press else {
            return;
        };
        match (kind, step) {
            (PortalEventKind::Drag(0), PortalStep::Route { .. }) => {
                press.state = match press.state {
                    DragState::Title => DragState::Moving,
                    DragState::Pressed => DragState::Observing,
                    DragState::Released => return,
                    state => state,
                };
                if press.last_drag.replace(Instant::now()).is_none() {
                    let captured = *press;
                    after(32, move || captured.sample_frame());
                }
            }
            (
                PortalEventKind::Up(0),
                PortalStep::Route { target, .. } | PortalStep::DeliverThenExit { target, .. },
            ) if matches!(press.state, DragState::Observing | DragState::Moving) => {
                press.state = DragState::Released;
                let captured = *press;
                let to = *target;
                if let Some(g) = self.model.geometry() {
                    after(160, move || {
                        captured.check_release(g.display, g.display_bounds, to);
                        let mut rt = PORTAL.lock();
                        if captured.same_press(&rt, DragState::Released) {
                            rt.press = None;
                        }
                    });
                }
            }
            (PortalEventKind::Down(0) | PortalEventKind::Up(0), _) => self.press = None,
            (PortalEventKind::Down(_), _) if press.state == DragState::Released => {
                self.press = None;
            }
            _ if !self.model.has_buttons_held() => self.end_window_tracking(false),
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
        rt.press_window(
            Listed {
                window: 8,
                pid: 100,
                layer: 0,
                alpha: 1.,
                bounds,
            },
            from,
        );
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
        let PortalStep::Route { target, .. } = rt.model.step(input, &[]) else {
            panic!("missing drag")
        };
        assert!(
            (bounds.x + target.0 - from.0 - 1280.).abs() < 0.01,
            "left edge landed at {}",
            bounds.x + target.0 - from.0
        );
    }

    #[test]
    fn unclassified_custom_drag_regions_keep_the_first_packet_guard_at_the_edge() {
        let frame = Rect::new(1280., -644., 700., 488.);
        let mut rt = pressed(frame);
        let press = rt.press.unwrap();
        assert!(rt.model.dragging_window());
        press.resolve_title(&mut rt, Hit::Unclassified);
        assert!(rt.model.dragging_window());
    }

    #[test]
    fn a_fixed_control_or_resize_releases_the_provisional_bounds() {
        let frame = Rect::new(1600., -644., 640., 488.);
        for live in [
            Some(frame),
            Some(Rect {
                width: 600.,
                ..frame
            }),
            None,
        ] {
            let mut rt = pressed(frame);
            let mut press = rt.press.unwrap();
            press.state = DragState::Observing;
            rt.press = Some(press);
            press.confirm_translation(&mut rt, live);
            assert!(!rt.model.dragging_window());
            assert_eq!(rt.press.is_some(), live == Some(frame));
        }
        let rt = pressed(Rect::new(1280., -800., 1280., 800.));
        assert!(rt.model.dragging_window());
    }

    #[test]
    fn late_window_sample_cannot_constrain_a_new_press() {
        let frame = Rect::new(1600., -644., 640., 488.);
        let mut rt = pressed(frame);
        let mut press = rt.press.unwrap();
        press.state = DragState::Observing;
        rt.press = Some(press);
        press.confirm_translation(&mut rt, Some(frame.offset(10., 0.)));
        assert!(rt.model.dragging_window());
        assert!(press.same_press(&rt, DragState::Moving));
        rt.press = None;
        rt.model.release_window();
        press.confirm_translation(&mut rt, Some(frame.offset(50., 0.)));
        assert!(!rt.model.dragging_window());
    }

    #[test]
    fn a_slider_in_the_title_strip_owns_the_first_drag_even_at_the_screen_edge() {
        use agent_screen_model::viewer_portal::{PortalInput, PortalMotion};
        let mut rt = pressed(Rect::new(1280., -800., 1280., 800.));
        let from = rt.model.target().unwrap();
        let mut window = rt.press.take().unwrap().window;
        rt.model.release_window();
        window.bounds = Rect::new(1310., from.1 - 46., 1250., 320.);
        rt.title = Some(TitleSample {
            window,
            at: from,
            hit: Hit::Control,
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
        assert!(rt.title.is_none());
        assert!(!rt.model.dragging_window());
        assert!(
            matches!(rt.model.step(input, &[]), PortalStep::Route { target, .. } if target.0 > from.0 + 23.)
        );
    }

    #[test]
    fn late_title_hit_does_not_trap_controls_or_claim_a_sheet() {
        let frame = Rect::new(1600., -644., 640., 488.);
        let mut rt = pressed(frame);
        let mut press = rt.press.unwrap();
        press.state = DragState::Observing;
        rt.press = Some(press);
        press.resolve_title(&mut rt, Hit::Control);
        assert!(!rt.model.dragging_window());
        press.resolve_title(&mut rt, Hit::Sheet);
        assert!(rt.press.is_none());
        press.confirm_translation(&mut rt, Some(frame.offset(8., 0.)));
        assert!(!rt.model.dragging_window());
        let edge = pressed(Rect::new(1600., -402., 640., 488.));
        assert!(edge.press.is_none());
    }

    #[test]
    fn release_check_survives_immediate_exit_but_not_a_new_press_or_preemption() {
        let mut rt = pressed(Rect::new(1600., -644., 640., 488.));
        let mut press = rt.press.unwrap();
        press.state = DragState::Released;
        rt.press = Some(press);
        rt.end_window_tracking(false);
        rt.track_window(PortalEventKind::Move, &PortalStep::PassThrough);
        assert!(press.same_press(&rt, DragState::Released));
        rt.track_window(Down(1), &PortalStep::PassThrough);
        assert!(rt.press.is_none());
        rt.press = Some(press);
        rt.end_window_tracking(true);
        assert!(rt.press.is_none());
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
