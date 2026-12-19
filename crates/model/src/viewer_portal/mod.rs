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

/// Map a global Viewer point onto the Agent Display, staying strictly inside
/// `bounds.contains` by scaling against `(bounds.width - 1.0, bounds.height - 1.0)`.
pub fn viewer_to_agent(at: Point, picture: Rect, bounds: Rect) -> Point {
    if !is_valid_rect(picture) || !is_valid_rect(bounds) || !is_finite_point(at) {
        return (bounds.x, bounds.y);
    }
    let nx = ((at.0 - picture.x) / picture.width).clamp(0.0, 1.0);
    let ny = ((at.1 - picture.y) / picture.height).clamp(0.0, 1.0);
    (
        bounds.x + nx * (bounds.width - 1.0),
        bounds.y + ny * (bounds.height - 1.0),
    )
}

/// Inverse of [`viewer_to_agent`]: map an Agent Display point back to the
/// Viewer's picture coordinates.
pub fn agent_to_viewer(at: Point, bounds: Rect, picture: Rect) -> Point {
    if !is_valid_rect(bounds) || !is_valid_rect(picture) || !is_finite_point(at) {
        return (picture.x, picture.y);
    }
    let nx = if bounds.width > 1.0 {
        ((at.0 - bounds.x) / (bounds.width - 1.0)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let ny = if bounds.height > 1.0 {
        ((at.1 - bounds.y) / (bounds.height - 1.0)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (
        picture.x + nx * picture.width,
        picture.y + ny * picture.height,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortalEventKind {
    Move,
    Down(u8),
    Drag(u8),
    Up(u8),
    Scroll,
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
        takes_over: bool,
        held: bool,
    },
    Swallow {
        surrogate: Point,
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

#[derive(Clone, Debug)]
struct ActivePortal {
    geometry: PortalGeometry,
    virtual_pos: Point,
    entered_at: Stamp,
    origin: motion::Origin,
    motion_mode: MotionMode,
    last_target: Point,
    buttons: u32,
    pending_click: Option<Point>,
    window_drag: Option<(Rect, Point)>,
    occluders: Vec<Rect>,
    origin_screen: Option<Rect>,
}

impl ActivePortal {
    fn mapped_target(&self) -> Point {
        if self.pending_click.is_some() {
            return self.last_target;
        }
        viewer_to_agent(
            self.virtual_pos,
            self.geometry.picture,
            self.geometry.display_bounds,
        )
    }

    fn surrogate(&self) -> Point {
        clamp_to_rect(
            self.pending_click.unwrap_or(self.virtual_pos),
            self.geometry.entry,
        )
    }

    fn is_occluded(&self, at: Point) -> bool {
        self.occluders.iter().any(|r| r.contains(at))
    }

    fn user_screen(&mut self, users: &[Rect]) -> Option<Rect> {
        let screen = users
            .iter()
            .find(|r| r.contains(self.virtual_pos))
            .or_else(|| users.iter().find(|r| r.contains(self.geometry.entry.mid())))
            .copied()
            .or(self.origin_screen);
        if screen.is_some() {
            self.origin_screen = screen;
        }
        screen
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
            && active.buttons & 1 != 0
            && is_valid_rect(frame)
            && frame.contains(from)
        {
            active.window_drag = Some((frame, from));
        }
    }

    pub fn release_window(&mut self) {
        if let Some(a) = &mut self.active {
            a.window_drag = None;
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
    pub fn note_pointer_warp(&mut self, raw: Point) {
        if let Some(active) = &mut self.active
            && active.motion_mode == MotionMode::Relative
        {
            let (x, y) = active.last_target;
            active.origin = motion::Origin::Reposted {
                old: raw,
                at: (x.trunc(), y.trunc()),
            };
        }
    }

    pub fn motion_mode(&self) -> Option<MotionMode> {
        self.active.as_ref().map(|a| a.motion_mode)
    }

    pub fn has_buttons_held(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.buttons != 0)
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
        let buttons = match kind {
            PortalEventKind::Down(button) => button_mask(button),
            PortalEventKind::Scroll | PortalEventKind::Move => 0,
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
            buttons,
            window_drag: None,
            pending_click: (kind == PortalEventKind::Down(0)).then_some(at),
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
                    || (active.buttons == 0 && !g.entry.contains(active.virtual_pos))
            }
        };
        if should_exit {
            return self.force_exit(users);
        }
        if let (Some(active), Some(g)) = (&mut self.active, next) {
            active.geometry = g;
            if active.motion_mode != MotionMode::Absolute
                && active.buttons != 0
                && active.pending_click.is_none()
            {
                active.virtual_pos = clamp_to_rect(active.virtual_pos, g.entry);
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
            active.buttons == 0 && active.is_occluded(active.virtual_pos)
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
        if relative {
            active.motion_mode = MotionMode::Relative;
        }
        let on_agent = relative
            || geometry.display_bounds.contains(input.raw)
            || active.crossed_seam(input.raw, delta);
        let (next_virtual, rewrite_on_exit) = if on_agent {
            (active.advance_on_agent(input, delta, users, relative), true)
        } else {
            let on_user = users.iter().any(|r| r.contains(input.raw));
            let in_grace = matches!(active.origin, motion::Origin::Entry(_))
                && input.timestamp.0 <= active.entered_at.0.saturating_add(ENTRY_WARP_GRACE);
            if (active.window_drag.is_some() && active.buttons & 1 != 0)
                || (in_grace && (geometry.entry.contains(input.raw) || active.buttons != 0))
            {
                (input.raw, !on_user)
            } else {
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
        };
        self.dispatch_active(input, next_virtual, on_agent, rewrite_on_exit, users)
    }

    fn dispatch_active(
        &mut self,
        input: PortalInput,
        mut next_virtual: Point,
        on_agent: bool,
        rewrite_on_exit: bool,
        users: &[Rect],
    ) -> PortalStep {
        let Some(active) = self.active.as_mut() else {
            return PortalStep::PassThrough;
        };
        if matches!(input.kind, PortalEventKind::Move) && !input.any_button_down {
            active.buttons = 0;
            active.window_drag = None;
            active.pending_click = None;
        }
        if active.buttons == 0
            && !matches!(
                input.kind,
                PortalEventKind::Drag(_) | PortalEventKind::Up(_)
            )
            && let Some(exit) =
                check_hover_boundary(active, &mut next_virtual, rewrite_on_exit, users)
        {
            self.active = None;
            return exit;
        }
        if input.kind == PortalEventKind::Down(0) {
            active.window_drag = None;
        }
        if let Some((frame, from)) = active.window_drag {
            if active
                .pending_click
                .is_none_or(|start| dist_sq(next_virtual, start) >= CLICK_SLOP_SQ)
            {
                next_virtual = motion::constrain_window(active.geometry, frame, from, next_virtual);
            }
            if input.kind == PortalEventKind::Up(0) {
                active.window_drag = None;
            }
        }
        let track_unclamped = active.motion_mode == MotionMode::Absolute || !on_agent;
        if let PortalEventKind::Up(button) = input.kind {
            let step = route_up(active, button, next_virtual, track_unclamped, users);
            if matches!(step, PortalStep::DeliverThenExit { .. }) {
                self.active = None;
            }
            return step;
        }
        let surrogate = clamp_to_rect(next_virtual, active.geometry.entry);
        let pos = if track_unclamped {
            next_virtual
        } else {
            surrogate
        };
        active.virtual_pos = pos;
        if let PortalEventKind::Down(button) | PortalEventKind::Drag(button) = input.kind {
            active.buttons |= button_mask(button);
        }
        let press = input.kind == PortalEventKind::Down(0);
        if press {
            active.pending_click = None;
        } else if let Some(start) = active.pending_click {
            if dist_sq(next_virtual, start) >= CLICK_SLOP_SQ {
                active.pending_click = None;
            } else {
                active.virtual_pos = next_virtual;
                if matches!(input.kind, PortalEventKind::Move | PortalEventKind::Drag(0)) {
                    return PortalStep::Swallow {
                        surrogate: active.surrogate(),
                    };
                }
            }
        }
        let target = active.mapped_target();
        active.last_target = target;
        if press {
            active.pending_click = Some(pos);
        }
        let surrogate = active
            .pending_click
            .map_or(surrogate, |_| active.surrogate());
        PortalStep::Route {
            target,
            surrogate,
            takes_over: matches!(
                input.kind,
                PortalEventKind::Down(_) | PortalEventKind::Scroll
            ),
            held: active.buttons != 0,
        }
    }
}

fn check_hover_boundary(
    active: &ActivePortal,
    next_virtual: &mut Point,
    rewrite: bool,
    users: &[Rect],
) -> Option<PortalStep> {
    let geometry = active.geometry;
    if active.is_occluded(*next_virtual) {
        let to = visible_or_fallback(*next_virtual, users, active.origin_screen);
        return Some(PortalStep::Exit { to, rewrite });
    }
    if !geometry.entry.contains(*next_virtual) {
        let desired = visible_or_fallback(*next_virtual, users, active.origin_screen);
        if geometry.entry.contains(desired) && !active.is_occluded(desired) {
            *next_virtual = desired;
            return None;
        }
        return Some(PortalStep::Exit {
            to: desired,
            rewrite,
        });
    }
    None
}

fn route_up(
    active: &mut ActivePortal,
    button: u8,
    next_virtual: Point,
    track_unclamped: bool,
    users: &[Rect],
) -> PortalStep {
    let geometry = active.geometry;
    active.buttons &= !button_mask(button);
    let mut pos = if track_unclamped || active.buttons == 0 {
        next_virtual
    } else {
        clamp_to_rect(next_virtual, geometry.entry)
    };
    if let Some(start) = active.pending_click {
        if dist_sq(next_virtual, start) >= CLICK_SLOP_SQ {
            active.pending_click = None;
        } else {
            pos = if button == 0 { start } else { next_virtual };
        }
    }
    active.virtual_pos = pos;
    let target = active.mapped_target();
    if button == 0 {
        active.pending_click = None;
    }
    if active.buttons == 0 {
        if active.is_occluded(pos) {
            let exit_to = visible_or_fallback(pos, users, active.origin_screen);
            return PortalStep::DeliverThenExit {
                target,
                exit_to,
                held: false,
            };
        }
        if !geometry.entry.contains(pos) {
            let desired = visible_or_fallback(pos, users, active.origin_screen);
            if geometry.entry.contains(desired) && !active.is_occluded(desired) {
                active.virtual_pos = desired;
                active.last_target = target;
                return PortalStep::Route {
                    target,
                    surrogate: desired,
                    takes_over: false,
                    held: false,
                };
            }
            return PortalStep::DeliverThenExit {
                target,
                exit_to: desired,
                held: false,
            };
        }
    }
    let surrogate = active.surrogate();
    if !track_unclamped && active.pending_click.is_none() {
        active.virtual_pos = surrogate;
    }
    active.last_target = target;
    PortalStep::Route {
        target,
        surrogate,
        takes_over: false,
        held: active.buttons != 0,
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
    let x = if at.0 < rect.x {
        rect.x
    } else if at.0 >= rect.max_x() {
        rect.max_x() - 1.0
    } else {
        at.0
    };
    let y = if at.1 < rect.y {
        rect.y
    } else if at.1 >= rect.max_y() {
        rect.max_y() - 1.0
    } else {
        at.1
    };
    (x, y)
}

fn visible_or_fallback(at: Point, users: &[Rect], origin_screen: Option<Rect>) -> Point {
    visible(at, users)
        .or_else(|| origin_screen.and_then(|s| visible(at, &[s])))
        .unwrap_or(at)
}
