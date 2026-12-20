//! Single-entry Viewer Pointer Portal state machine.
//!
//! When the pointer enters the Viewer's live picture below the menu bar strip
//! with no mouse button held from outside, the real system cursor warps once
//! onto the Agent Display while a local surrogate cursor tracks the Viewer
//! position. Motion, clicks, drags, and scrolls flow through `WindowServer`
//! until the pointer leaves the picture, hits an occluding window, or is
//! force-exited.

use crate::model::Rect;
use crate::pointer_turn::Stamp;
use crate::pointer_turn::visible;
use alloc::vec::Vec;
use core::time::Duration;

mod motion;

#[cfg(test)]
mod tests;

pub type Point = (f64, f64);

/// Grace window after entry warp for in-flight HID events that still carry
/// User Display coordinates before the first event arrives on the Agent Display.
pub const ENTRY_WARP_GRACE: Duration = Duration::from_millis(40);

/// Squared Viewer-space left-click slop radius (`3.0 * 3.0` pt).
pub const CLICK_SLOP_SQ: f64 = 9.0;

/// Maximum per-axis quantization error when matching an absolute pointer jump
/// across displays against the previous virtual position or warp target.
const ABSOLUTE_TOLERANCE: f64 = 2.5;

/// Minimum Viewer-space distance between `proj(last_target)` and `virtual_pos`
/// required to classify a post-warp-origin delta (`raw - delta ~= last_target`)
/// as an absolute device (`15.0 * 15.0` pt^2).
const POST_WARP_ABS_GAP_SQ: f64 = 225.0;

/// Live Viewer geometry in global top-left coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PortalGeometry {
    pub window: u32,
    pub window_origin: Point,
    pub display: u32,
    pub picture: Rect,
    /// Active portal region: `picture` with the scaled menu bar strip trimmed off the top.
    pub entry: Rect,
    pub display_bounds: Rect,
    pub eligible: bool,
}

impl PortalGeometry {
    /// Trim the scaled top menu bar strip off `picture` to build `entry`.
    pub fn entry_rect(picture: Rect, display_bounds: Rect, menubar_display_height: f64) -> Rect {
        if !is_valid_rect(picture)
            || !is_valid_rect(display_bounds)
            || !menubar_display_height.is_finite()
        {
            return Rect::default();
        }
        let trim = if menubar_display_height > 0.0 {
            (menubar_display_height * picture.height / display_bounds.height).min(picture.height)
        } else {
            0.0
        };
        Rect::new(
            picture.x,
            picture.y + trim,
            picture.width,
            picture.height - trim,
        )
    }

    pub fn new(
        window: u32,
        display: u32,
        picture: Rect,
        display_bounds: Rect,
        menubar_display_height: f64,
        eligible: bool,
    ) -> Self {
        Self {
            window,
            window_origin: (picture.x, picture.y),
            display,
            picture,
            entry: Self::entry_rect(picture, display_bounds, menubar_display_height),
            display_bounds,
            eligible,
        }
    }

    /// True when `picture`, `entry`, and `display_bounds` are finite and at least 1 pt in each axis.
    pub fn is_valid(&self) -> bool {
        is_valid_rect(self.picture)
            && is_valid_rect(self.entry)
            && is_valid_rect(self.display_bounds)
    }

    /// True when this geometry is eligible and valid for entering or staying in the Portal.
    pub fn can_enter(&self) -> bool {
        self.eligible && self.is_valid()
    }
}

/// Scale by the full picture, limiting only the final display point so
/// the right and bottom edges cannot reach a neighbouring display.
pub fn viewer_to_agent(at: Point, picture: Rect, bounds: Rect) -> Point {
    if !is_valid_rect(picture) || !is_valid_rect(bounds) || !is_finite_point(at) {
        return (bounds.x, bounds.y);
    }
    clamp_to_rect(project_to_screen(at, picture, bounds), bounds)
}

/// Project a display point back through the same scale as the live picture.
pub fn agent_to_viewer(at: Point, bounds: Rect, picture: Rect) -> Point {
    if !is_valid_rect(picture) || !is_valid_rect(bounds) || !is_finite_point(at) {
        return (picture.x, picture.y);
    }
    project_to_screen(clamp_to_rect(at, bounds), bounds, picture)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortalEventKind {
    Move,
    Down(u8),
    Drag(u8),
    Up(u8),
    Scroll,
}

impl PortalEventKind {
    pub fn moves_pointer(self) -> bool {
        matches!(self, Self::Move | Self::Drag(_))
    }

    pub fn takes_over(self) -> bool {
        matches!(self, Self::Down(_) | Self::Scroll)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PortalInput {
    pub kind: PortalEventKind,
    pub raw: Point,
    pub motion: PortalMotion,
    pub timestamp: Stamp,
    /// A button already held before this packet, excluding its own Down.
    pub any_button_down: bool,
}

/// Only an accelerated relative HID sample is independent of cursor warps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PortalMotion {
    Relative(Point),
    Quartz(Point),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MotionMode {
    Unknown,
    Relative,
    Absolute,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PortalStep {
    PassThrough,
    ProbeEntry {
        geometry: PortalGeometry,
        at: Point,
    },
    Route {
        target: Point,
        surrogate: Point,
        held: bool,
    },
    Hold {
        target: Point,
    },
    Exit {
        to: Point,
        rewrite: bool,
    },
    DeliverThenExit {
        target: Point,
        exit_to: Point,
        held: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Primary {
    Idle,
    Pressed(Point),
    Dragging,
}

#[derive(Clone, Debug)]
struct ActivePortal {
    geometry: PortalGeometry,
    virtual_pos: Point,
    entered_at: Stamp,
    origin: motion::Origin,
    motion_mode: MotionMode,
    last_target: Point,
    projection_dirty: bool,
    primary: Primary,
    other_buttons: u32,
    window_drag: Option<motion::WindowDrag>,
    occluders: Vec<Rect>,
    origin_screen: Option<Rect>,
}

impl ActivePortal {
    fn held(&self) -> bool {
        self.primary != Primary::Idle || self.other_buttons != 0
    }

    fn surrogate(&self) -> Point {
        let at = match self.primary {
            Primary::Pressed(start) => start,
            _ => self.virtual_pos,
        };
        clamp_to_entry(at, self.geometry.entry)
    }

    fn is_occluded(&self, at: Point) -> bool {
        self.occluders.iter().any(|r| r.contains(at))
    }
}

#[derive(Clone, Debug, Default)]
pub struct ViewerPortal {
    geometry: Option<PortalGeometry>,
    active: Option<ActivePortal>,
}

impl ViewerPortal {
    pub const fn new() -> Self {
        Self {
            geometry: None,
            active: None,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn geometry(&self) -> Option<PortalGeometry> {
        self.geometry
    }

    pub fn active_display(&self) -> Option<u32> {
        self.active.as_ref().map(|a| a.geometry.display)
    }

    pub fn active_window(&self) -> Option<u32> {
        self.active.as_ref().map(|a| a.geometry.window)
    }

    pub fn surrogate(&self) -> Option<Point> {
        self.active.as_ref().map(ActivePortal::surrogate)
    }

    pub fn grab_window(&mut self, frame: Rect, from: Point) {
        if let Some(active) = &mut self.active
            && active.primary != Primary::Idle
            && is_valid_rect(frame)
            && frame.contains(from)
        {
            active.projection_dirty |= active.primary == Primary::Dragging;
            active.window_drag = Some(motion::WindowDrag::new(frame, from, active));
        }
    }

    pub fn release_window(&mut self) {
        if let Some(a) = &mut self.active
            && let Some(drag) = a.window_drag.take()
            && a.primary == Primary::Dragging
        {
            a.projection_dirty = true;
            a.virtual_pos = if a.motion_mode == MotionMode::Absolute {
                drag.unconstrained
            } else {
                clamp_to_entry(drag.unconstrained, a.geometry.entry)
            };
        }
    }

    pub fn dragging_window(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| a.window_drag.is_some())
    }

    /// Last delivered Agent Display point, excluding swallowed drag samples.
    pub fn target(&self) -> Option<Point> {
        self.active.as_ref().map(|a| a.last_target)
    }

    /// Start the in-flight packet grace interval when the system cursor
    /// actually moves. A queued button-up can predate that move even when
    /// its hardware timestamp is much later than the original button-down.
    pub fn note_entry_warp(&mut self, completed: Stamp) {
        if let Some(active) = &mut self.active
            && matches!(active.origin, motion::Origin::Entry(_))
        {
            active.entered_at = completed;
        }
    }

    /// Quartz can measure the first movement after a pointer correction
    /// from the pre-warp HID point. Its new origin is in whole points.
    pub fn note_pointer_warp(&mut self, raw: Point, at: Point, completed: Stamp) {
        if let Some(active) = &mut self.active
            && active.motion_mode == MotionMode::Relative
        {
            active.origin = motion::Origin::Corrected {
                old: raw,
                at,
                completed,
            };
        }
    }

    pub fn motion_mode(&self) -> Option<MotionMode> {
        self.active.as_ref().map(|a| a.motion_mode)
    }

    pub fn has_buttons_held(&self) -> bool {
        self.active.as_ref().is_some_and(ActivePortal::held)
    }

    /// Activate the Portal after a [`PortalStep::ProbeEntry`] check passes
    /// visibility and `PointerTurn` reservation. Returns the initial Agent
    /// Display target point, or `None` if geometry changed or `at` is blocked.
    pub fn activate(
        &mut self,
        geometry: PortalGeometry,
        kind: PortalEventKind,
        at: Point,
        timestamp: Stamp,
        users: &[Rect],
        occluders: Vec<Rect>,
    ) -> Option<Point> {
        if self.active.is_some()
            || self.geometry != Some(geometry)
            || !geometry.can_enter()
            || !is_finite_point(at)
            || !geometry.entry.contains(at)
        {
            return None;
        }
        let occluders = filter_occluders(occluders);
        if occluders.iter().any(|r| r.contains(at)) {
            return None;
        }
        let target = viewer_to_agent(at, geometry.picture, geometry.display_bounds);
        let (primary, other_buttons) = match kind {
            PortalEventKind::Down(0) => (Primary::Pressed(at), 0),
            PortalEventKind::Down(button) => (Primary::Idle, button_mask(button)),
            PortalEventKind::Scroll | PortalEventKind::Move => (Primary::Idle, 0),
            PortalEventKind::Up(_) | PortalEventKind::Drag(_) => return None,
        };
        let origin_screen = users.iter().find(|r| r.contains(at)).copied();
        self.active = Some(ActivePortal {
            geometry,
            virtual_pos: at,
            entered_at: timestamp,
            origin: motion::Origin::Entry(target),
            motion_mode: MotionMode::Unknown,
            last_target: target,
            projection_dirty: false,
            primary,
            other_buttons,
            window_drag: None,
            occluders,
            origin_screen,
        });
        Some(target)
    }

    /// Process one HID pointer event against the Portal state machine.
    pub fn step(&mut self, input: PortalInput, users: &[Rect]) -> PortalStep {
        if self.active.is_none() {
            return self.step_inactive(input);
        }
        self.step_active(input, users)
    }

    /// Follow the pointer through a swallowed wallpaper drag without counting
    /// its position as one the application received.
    pub fn step_discarded(&mut self, input: PortalInput, users: &[Rect]) -> PortalStep {
        let previous = self.target();
        let step = self.step(input, users);
        if let (Some(active), Some(target)) = (&mut self.active, previous) {
            active.last_target = target;
            active.projection_dirty = true;
        }
        step
    }

    /// Update live Viewer geometry. Force-exits to `visible(surrogate, users)`
    /// if the Portal becomes ineligible, changes display or window, or has no
    /// held buttons while `virtual_pos` falls outside `next.entry`.
    pub fn set_geometry(&mut self, next: Option<PortalGeometry>, users: &[Rect]) -> Option<Point> {
        self.geometry = next;
        let should_exit = match (&self.active, next) {
            (None, _) => return None,
            (Some(_), None) => true,
            (Some(active), Some(g)) => {
                !g.can_enter()
                    || g.display != active.geometry.display
                    || g.window != active.geometry.window
                    || (!active.held() && !g.entry.contains(active.virtual_pos))
            }
        };
        if should_exit {
            return self.force_exit(users);
        }
        if let (Some(active), Some(g)) = (&mut self.active, next) {
            if active.geometry != g {
                active.projection_dirty = true;
                active.geometry = g;
                if let Some(drag) = &mut active.window_drag {
                    drag.update_geometry(g);
                }
            }
            if active.motion_mode != MotionMode::Absolute
                && active.held()
                && !matches!(active.primary, Primary::Pressed(_))
            {
                active.virtual_pos = clamp_to_entry(active.virtual_pos, g.entry);
            }
            let _ = active.user_screen(users);
        }
        None
    }

    /// Replace the cached occluding window rects above the Viewer. Force-exits
    /// if no button is held and the virtual cursor now sits inside an occluder.
    pub fn set_occluders(&mut self, occluders: Vec<Rect>, users: &[Rect]) -> Option<Point> {
        let occluders = filter_occluders(occluders);
        let should_exit = if let Some(active) = &mut self.active {
            active.occluders = occluders;
            !active.held() && active.is_occluded(active.virtual_pos)
        } else {
            false
        };
        if should_exit {
            return self.force_exit(users);
        }
        None
    }

    /// Unconditionally exit the Portal and return `visible(surrogate, users)`,
    /// falling back to the clamped origin screen or surrogate point if `users`
    /// is transiently empty during display reconfiguration so callers never
    /// leak active Portal ownership.
    pub fn force_exit(&mut self, users: &[Rect]) -> Option<Point> {
        let active = self.active.take()?;
        Some(visible_or_fallback(
            active.surrogate(),
            users,
            active.origin_screen,
        ))
    }

    fn step_inactive(&self, input: PortalInput) -> PortalStep {
        if !is_finite_point(input.raw) {
            return PortalStep::PassThrough;
        }
        let Some(geometry) = self.geometry else {
            return PortalStep::PassThrough;
        };
        if !geometry.can_enter() || !geometry.entry.contains(input.raw) {
            return PortalStep::PassThrough;
        }
        match input.kind {
            PortalEventKind::Drag(_) | PortalEventKind::Up(_) => PortalStep::PassThrough,
            _ if input.any_button_down => PortalStep::PassThrough,
            PortalEventKind::Move | PortalEventKind::Scroll | PortalEventKind::Down(_) => {
                PortalStep::ProbeEntry {
                    geometry,
                    at: input.raw,
                }
            }
        }
    }

    fn step_active(&mut self, input: PortalInput, users: &[Rect]) -> PortalStep {
        let Some(active) = self.active.as_mut() else {
            return PortalStep::PassThrough;
        };
        let geometry = active.geometry;
        if !is_finite_point(input.raw) {
            let to = visible_or_fallback(active.surrogate(), users, active.origin_screen);
            self.active = None;
            return PortalStep::Exit { to, rewrite: true };
        }
        let delta = match input.motion {
            PortalMotion::Relative(d) | PortalMotion::Quartz(d) if is_finite_point(d) => d,
            _ => (0., 0.),
        };
        let relative = matches!(input.motion, PortalMotion::Relative(_));
        let in_grace = matches!(active.origin, motion::Origin::Entry(_))
            && input.timestamp.0 <= active.entered_at.0.saturating_add(ENTRY_WARP_GRACE);
        if input.kind == PortalEventKind::Move && !input.any_button_down {
            active.primary = Primary::Idle;
            active.other_buttons = 0;
            active.window_drag = None;
        }
        let captured = active.primary != Primary::Idle;
        let moving = input.kind.moves_pointer();
        let on_display = geometry.display_bounds.contains(input.raw);
        if relative
            || (captured
                && moving
                && !on_display
                && !in_grace
                && active.motion_mode == MotionMode::Unknown)
        {
            active.motion_mode = MotionMode::Relative;
        }
        let on_agent = relative
            || on_display
            || active.crossed_seam(input.raw, delta)
            || (captured && active.motion_mode == MotionMode::Relative);
        let queued = in_grace && (geometry.entry.contains(input.raw) || active.held());
        if !on_agent && !captured && !queued {
            let on_user = users.iter().any(|r| r.contains(input.raw));
            let to = if on_user {
                input.raw
            } else {
                visible_or_fallback(active.surrogate(), users, active.origin_screen)
            };
            self.active = None;
            return PortalStep::Exit {
                to,
                rewrite: !on_user,
            };
        }
        let next_virtual = if !moving {
            active.virtual_pos
        } else if on_agent {
            active.advance_on_agent(input, delta, users, relative)
        } else {
            input.raw
        };
        let rewrite_on_exit = on_agent || !users.iter().any(|r| r.contains(input.raw));
        let track_unclamped = active.motion_mode == MotionMode::Absolute || !on_agent;
        let step = active.dispatch(input, next_virtual, track_unclamped, rewrite_on_exit, users);
        if matches!(
            step,
            PortalStep::Exit { .. } | PortalStep::DeliverThenExit { .. }
        ) {
            self.active = None;
        }
        step
    }
}

impl ActivePortal {
    fn dispatch(
        &mut self,
        input: PortalInput,
        mut at: Point,
        absolute: bool,
        rewrite: bool,
        users: &[Rect],
    ) -> PortalStep {
        use PortalEventKind::{Down, Drag, Move, Scroll, Up};
        if !self.held()
            && !matches!(input.kind, Drag(_) | Up(_))
            && let Some(to) = self.boundary(&mut at, users)
        {
            return PortalStep::Exit { to, rewrite };
        }

        match input.kind {
            Down(0) => {
                self.window_drag = None;
                self.primary = Primary::Pressed(at);
            }
            Move | Drag(0) => {
                if let Primary::Pressed(start) = self.primary
                    && dist_sq(at, start) < CLICK_SLOP_SQ
                {
                    if let Some(drag) = &mut self.window_drag {
                        drag.unconstrained = at;
                    }
                    self.virtual_pos = at;
                    return PortalStep::Hold {
                        target: self.last_target,
                    };
                }
                if input.kind == Drag(0) || self.primary != Primary::Idle {
                    self.primary = Primary::Dragging;
                }
            }
            Up(0) | Scroll => {}
            Down(b) | Drag(b) => self.other_buttons |= button_mask(b),
            Up(b) => self.other_buttons &= !button_mask(b),
        }

        match self.primary {
            Primary::Pressed(start) if input.kind != Down(0) => {
                if input.kind == Up(0) {
                    at = start;
                }
            }
            _ if input.kind.moves_pointer() || self.projection_dirty => {
                self.projection_dirty = false;
                if self.primary == Primary::Dragging {
                    at = self.constrain_drag(input.kind, at, absolute);
                }
                if !absolute && self.held() {
                    at = clamp_to_entry(at, self.geometry.entry);
                }
                self.last_target =
                    viewer_to_agent(at, self.geometry.picture, self.geometry.display_bounds);
            }
            _ => {}
        }
        if input.kind == Up(0) {
            if let Some(drag) = self.window_drag.take()
                && self.motion_mode == MotionMode::Absolute
                && self.primary == Primary::Dragging
                && self.other_buttons == 0
                && (!self.geometry.entry.contains(drag.unconstrained)
                    || self.is_occluded(drag.unconstrained))
            {
                at = drag.unconstrained;
            }
            self.primary = Primary::Idle;
        }
        if matches!(input.kind, Up(_))
            && !self.held()
            && let Some(exit_to) = self.boundary(&mut at, users)
        {
            return PortalStep::DeliverThenExit {
                target: self.last_target,
                exit_to,
                held: false,
            };
        }
        self.virtual_pos = at;
        PortalStep::Route {
            target: self.last_target,
            surrogate: self.surrogate(),
            held: self.held(),
        }
    }

    fn boundary(&self, at: &mut Point, users: &[Rect]) -> Option<Point> {
        if self.is_occluded(*at) {
            return Some(visible_or_fallback(*at, users, self.origin_screen));
        }
        if !self.geometry.entry.contains(*at) {
            let visible = visible_or_fallback(*at, users, self.origin_screen);
            if !self.geometry.entry.contains(visible) || self.is_occluded(visible) {
                return Some(visible);
            }
            *at = visible;
        }
        None
    }
}

fn is_valid_rect(r: Rect) -> bool {
    r.x.is_finite()
        && r.y.is_finite()
        && r.width.is_finite()
        && r.height.is_finite()
        && r.width >= 1.0
        && r.height >= 1.0
}

fn is_valid_occluder(r: Rect) -> bool {
    r.x.is_finite()
        && r.y.is_finite()
        && r.width.is_finite()
        && r.height.is_finite()
        && r.width > 0.0
        && r.height > 0.0
}

fn filter_occluders(occluders: Vec<Rect>) -> Vec<Rect> {
    occluders
        .into_iter()
        .filter(|r| is_valid_occluder(*r))
        .collect()
}

fn is_finite_point((x, y): Point) -> bool {
    x.is_finite() && y.is_finite()
}

fn button_mask(button: u8) -> u32 {
    1u32.checked_shl(u32::from(button)).unwrap_or(0)
}

fn dist_sq(a: Point, b: Point) -> f64 {
    let (dx, dy) = (a.0 - b.0, a.1 - b.1);
    dx * dx + dy * dy
}

fn close_pt(a: Point, b: Point, tol: f64) -> bool {
    (a.0 - b.0).abs() <= tol && (a.1 - b.1).abs() <= tol
}

fn project_to_screen(at: Point, from: Rect, to: Rect) -> Point {
    (
        to.x + (at.0 - from.x) * to.width / from.width,
        to.y + (at.1 - from.y) * to.height / from.height,
    )
}

fn clamp_to_rect(at: Point, rect: Rect) -> Point {
    (
        at.0.clamp(rect.x, rect.max_x() - 1.),
        at.1.clamp(rect.y, rect.max_y() - 1.),
    )
}

fn clamp_to_entry(at: Point, entry: Rect) -> Point {
    (
        at.0.clamp(entry.x, entry.max_x().next_down()),
        at.1.clamp(entry.y, entry.max_y().next_down()),
    )
}

fn visible_or_fallback(at: Point, users: &[Rect], origin_screen: Option<Rect>) -> Point {
    visible(at, users)
        .or_else(|| origin_screen.and_then(|s| visible(at, &[s])))
        .unwrap_or(at)
}
