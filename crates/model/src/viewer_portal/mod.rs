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

mod history;
mod motion;
mod window;

pub use history::{DeviceDirection, PointerDelivery};
pub use window::{WindowHit, WindowPress};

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
    /// Bounds of the display(s) currently showing `window` when macOS assigns
    /// separate Spaces per display, clipping any part of `entry` that overhangs
    /// onto another display whose Space does not hold `window`.
    pub visible_clip: Option<Rect>,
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
            visible_clip: None,
            display_bounds,
            eligible,
        }
    }

    /// Restrict the active portal region to `clip` (e.g. the display showing
    /// `window`'s Space) without distorting `picture` projection.
    #[must_use]
    pub fn with_visible_clip(self, clip: Option<Rect>) -> Self {
        Self {
            visible_clip: clip,
            ..self
        }
    }

    /// Portion of `entry` that is actually visible on screen.
    pub fn active_entry(&self) -> Rect {
        match self.visible_clip {
            Some(clip) => intersect_rect(self.entry, clip),
            None => self.entry,
        }
    }

    fn menu_height(self) -> f64 {
        (self.entry.y - self.picture.y).max(0.) * self.display_bounds.height / self.picture.height
    }

    /// Preserve the menu height in display points when the Agent Display resizes.
    #[must_use]
    pub fn with_display_bounds(self, bounds: Rect) -> Self {
        if self.display_bounds == bounds {
            return self;
        }
        Self {
            display_bounds: bounds,
            entry: Self::entry_rect(self.picture, bounds, self.menu_height()),
            ..self
        }
    }

    /// True when `picture`, `active_entry()`, and `display_bounds` are finite and at least 1 pt in each axis.
    pub fn is_valid(&self) -> bool {
        is_valid_rect(self.picture)
            && is_valid_rect(self.active_entry())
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

/// Whether the location can reflect motion merged after the event was stamped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragTiming {
    Single,
    MayCoalesce,
}

/// Absolute devices own the location. Accelerated relative samples exclude
/// cursor warps. Quartz deltas alone do not identify the device.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PortalMotion {
    Absolute,
    Relative(Point),
    Quartz(Point),
    /// A drag with a separate unaccelerated direction signal.
    QuartzDrag {
        delta: Point,
        direction: DeviceDirection,
        timing: DragTiming,
    },
}

impl PortalMotion {
    /// Only the direction of unaccelerated device counts is meaningful in screen space.
    pub fn quartz_drag(delta: Point, counts: Point, timing: DragTiming) -> Self {
        DeviceDirection::from_counts(counts).map_or(Self::Quartz(delta), |direction| {
            Self::QuartzDrag {
                delta,
                direction,
                timing,
            }
        })
    }

    fn delta(self) -> Point {
        match self {
            Self::Relative(d) | Self::Quartz(d) | Self::QuartzDrag { delta: d, .. }
                if is_finite_point(d) =>
            {
                d
            }
            _ => (0., 0.),
        }
    }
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
    history: history::MotionHistory,
    motion_mode: MotionMode,
    last_target: Point,
    projection_dirty: bool,
    primary: Primary,
    other_buttons: u32,
    window_drag: Option<window::WindowDrag>,
    occluders: Vec<Rect>,
    origin_screen: Option<Rect>,
    /// No part of the picture shows any more; the visit lasts until the
    /// buttons are up, projecting as it last did.
    hidden: bool,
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
        clamp_to_entry(at, self.geometry.active_entry())
    }

    fn is_occluded(&self, at: Point) -> bool {
        self.occluders.iter().any(|r| r.contains(at))
    }
}

#[derive(Clone, Debug, Default)]
pub struct ViewerPortal {
    geometry: Option<PortalGeometry>,
    active: Option<ActivePortal>,
    tracking: Option<window::Tracking>,
    next_press: u64,
}

impl ViewerPortal {
    pub const fn new() -> Self {
        Self {
            geometry: None,
            active: None,
            tracking: None,
            next_press: 0,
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

    /// Last delivered Agent Display point, excluding swallowed drag samples.
    pub fn target(&self) -> Option<Point> {
        self.active.as_ref().map(|a| a.last_target)
    }

    /// Start the in-flight packet grace interval when the system cursor
    /// actually moves. A queued button-up can predate that move even when
    /// its hardware timestamp is much later than the original button-down.
    /// `WindowServer` can omit HID metadata from a whole drag after entry.
    pub fn note_entry_warp(&mut self, completed: Stamp, motion: PortalMotion) {
        if let Some(active) = &mut self.active {
            active.history.entry_completed(completed);
            if motion == PortalMotion::Absolute {
                active.motion_mode = MotionMode::Absolute;
            }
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
            || !geometry.active_entry().contains(at)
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
        if matches!(kind, PortalEventKind::Down(_)) {
            self.tracking = None;
        }
        self.active = Some(ActivePortal {
            geometry,
            virtual_pos: at,
            history: history::MotionHistory::new(target, timestamp),
            motion_mode: MotionMode::Unknown,
            last_target: target,
            projection_dirty: false,
            primary,
            other_buttons,
            window_drag: None,
            occluders,
            origin_screen,
            hidden: false,
        });
        Some(target)
    }

    /// Process one HID pointer event against the Portal state machine.
    fn step(&mut self, input: PortalInput, users: &[Rect]) -> PortalStep {
        let step = match &mut self.active {
            Some(active) => active.step(input, users),
            None => self.step_inactive(input),
        };
        self.track_press(input.kind, &step);
        if matches!(
            step,
            PortalStep::Exit { .. } | PortalStep::DeliverThenExit { .. }
        ) {
            self.active = None;
        }
        step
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
    /// held buttons while `virtual_pos` falls outside `next.active_entry()`.
    /// A visit with a button held outlasts a clip that hides the whole picture,
    /// so the Agent Display still gets the release.
    pub fn set_geometry(&mut self, next: Option<PortalGeometry>, users: &[Rect]) -> Option<Point> {
        self.geometry = next;
        let active = self.active.as_mut()?;
        let Some(g) = next.filter(|g| {
            g.with_visible_clip(None).can_enter()
                && g.display == active.geometry.display
                && g.window == active.geometry.window
                && (active.held() || g.active_entry().contains(active.virtual_pos))
        }) else {
            return self.force_exit(users);
        };
        active.hidden = !g.is_valid();
        let g = if active.hidden {
            active.geometry.with_display_bounds(g.display_bounds)
        } else {
            g
        };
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
            active.virtual_pos = clamp_to_entry(active.virtual_pos, g.active_entry());
        }
        active.user_screen(users);
        None
    }

    /// Replace the cached occluding window rects above the Viewer. Force-exits
    /// if no button is held and the virtual cursor now sits inside an occluder.
    pub fn set_occluders(&mut self, occluders: Vec<Rect>, users: &[Rect]) -> Option<Point> {
        let active = self.active.as_mut()?;
        active.occluders = filter_occluders(occluders);
        if !active.held() && active.is_occluded(active.virtual_pos) {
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
        if !self.window_press().is_some_and(|p| p.released(self)) {
            self.tracking = None;
        }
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
        if !geometry.can_enter() || !geometry.active_entry().contains(input.raw) {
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
}

impl ActivePortal {
    fn step(&mut self, input: PortalInput, users: &[Rect]) -> PortalStep {
        let geometry = self.geometry;
        if !is_finite_point(input.raw) {
            let to = visible_or_fallback(self.surrogate(), users, self.origin_screen);
            return PortalStep::Exit { to, rewrite: true };
        }
        let relative = matches!(input.motion, PortalMotion::Relative(_));
        let in_grace = self.history.in_entry_grace(input.timestamp);
        if input.kind == PortalEventKind::Move && !input.any_button_down {
            self.primary = Primary::Idle;
            self.other_buttons = 0;
            self.window_drag = None;
        }
        let captured = self.primary != Primary::Idle;
        let moving = input.kind.moves_pointer();
        let on_display = geometry.display_bounds.contains(input.raw);
        if input.motion == PortalMotion::Absolute {
            self.motion_mode = MotionMode::Absolute;
        } else if relative
            || (captured
                && moving
                && !on_display
                && !in_grace
                && self.motion_mode == MotionMode::Unknown)
        {
            self.motion_mode = MotionMode::Relative;
        }
        let on_agent = relative
            || on_display
            || self.crossed_seam(input.raw, input.motion.delta())
            || (captured && self.motion_mode == MotionMode::Relative);
        let queued = in_grace && (geometry.active_entry().contains(input.raw) || self.held());
        if !on_agent && !captured && !queued {
            let on_user = users.iter().any(|r| r.contains(input.raw));
            let to = if on_user {
                input.raw
            } else {
                visible_or_fallback(self.surrogate(), users, self.origin_screen)
            };
            return PortalStep::Exit {
                to,
                rewrite: !on_user,
            };
        }
        let next_virtual = self.advance(input, users, on_agent);
        let rewrite_on_exit = on_agent || !users.iter().any(|r| r.contains(input.raw));
        let track_unclamped = self.motion_mode == MotionMode::Absolute || !on_agent;
        self.dispatch(input, next_virtual, track_unclamped, rewrite_on_exit, users)
    }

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
                    at = clamp_to_entry(at, self.geometry.active_entry());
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
                && (!self.geometry.active_entry().contains(drag.unconstrained)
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
        if self.hidden || self.is_occluded(*at) {
            return Some(visible_or_fallback(*at, users, self.origin_screen));
        }
        let active_entry = self.geometry.active_entry();
        if !active_entry.contains(*at) {
            let visible = visible_or_fallback(*at, users, self.origin_screen);
            if !active_entry.contains(visible) || self.is_occluded(visible) {
                return Some(visible);
            }
            *at = visible;
        }
        None
    }
}

fn intersect_rect(a: Rect, b: Rect) -> Rect {
    if !positive_rect(a) || !positive_rect(b) {
        return Rect::default();
    }
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let max_x = a.max_x().min(b.max_x());
    let max_y = a.max_y().min(b.max_y());
    if max_x > x && max_y > y {
        Rect::new(x, y, max_x - x, max_y - y)
    } else {
        Rect::default()
    }
}

fn is_valid_rect(r: Rect) -> bool {
    positive_rect(r) && r.width >= 1. && r.height >= 1.
}

fn positive_rect(r: Rect) -> bool {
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
        .filter(|r| positive_rect(*r))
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
