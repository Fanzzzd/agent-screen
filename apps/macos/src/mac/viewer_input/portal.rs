//! macOS runtime adapter for the Single-Entry Viewer Pointer Portal.
//!
//! Strictly enforces the global lock order:
//! `STATE (main RefCell) -> GESTURE -> PORTAL -> TURN -> SHARED (cursor_guard) -> activation_hold::STATE`.
//! Never holds `PORTAL` or `TURN` across `CGWindowList` (`cg::above_with_occluders`),
//! `AppKit`, or `portal_focus` IPC calls.

use super::portal_events::{
    apply_route_event, menubar_from_geom, notify_main_input, portal_event_kind,
    rebase_geometry_to_window, record_hid_user_event,
};
use super::{portal_cursor, portal_focus};
use crate::mac::{
    activity, cg,
    clock::{Capture, Stamp, now},
    cursor_guard::with_pointer_layout,
    native,
    real_input::{self, TurnGuard},
};
use agent_screen_model::{
    model::{DisplayRole, Rect},
    pointer_turn::{PointerTurn, ReleasePointer, visible},
    viewer_portal::{
        MotionMode, Point, PortalEventKind, PortalGeometry, PortalInput, PortalStep, ViewerPortal,
        viewer_to_agent,
    },
};
use dispatch2::{DispatchQueue, DispatchQueueGlobalPriority, DispatchTime, GlobalQueueIdentifier};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags, CGEventType};
use parking_lot::Mutex;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const OCCLUDER_REFRESH: Duration = Duration::from_millis(120);
const DELIVER_EXIT_DELAY: Duration = Duration::from_millis(16);

struct PortalRuntime {
    model: ViewerPortal,
    serial: Option<ReleasePointer>,
    pending_exit: Option<(ReleasePointer, Point)>,
    last_occluder_refresh: Option<Instant>,
    last_motion_report: Option<Instant>,
}

impl PortalRuntime {
    const fn new() -> Self {
        Self {
            model: ViewerPortal::new(),
            serial: None,
            pending_exit: None,
            last_occluder_refresh: None,
            last_motion_report: None,
        }
    }
}

static PORTAL: LazyLock<Mutex<PortalRuntime>> = LazyLock::new(|| Mutex::new(PortalRuntime::new()));

/// Lock-free flags for hot-path checks (`monitors.rs`, `viewer.rs`, panic hook).
static ACTIVE: AtomicBool = AtomicBool::new(false);
static ACTIVE_DISPLAY: AtomicU32 = AtomicU32::new(0);
static OCCLUDER_SCAN_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// Lock-free panic recovery return coordinates on a User Display.
static PANIC_ACTIVE: AtomicBool = AtomicBool::new(false);
static PANIC_X: AtomicU64 = AtomicU64::new(0);
static PANIC_Y: AtomicU64 = AtomicU64::new(0);

fn enabled() -> bool {
    static ENABLED: LazyLock<bool> =
        LazyLock::new(|| std::env::var("AGENTSCREEN_NO_VIEWER_PORTAL").as_deref() != Ok("1"));
    *ENABLED
}

/// Lock-free check whether the Viewer Pointer Portal currently owns the pointer.
pub(crate) fn is_active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Lock-free active Agent Display ID while the Portal owns the pointer.
pub(crate) fn active_display() -> Option<u32> {
    let id = ACTIVE_DISPLAY.load(Ordering::Acquire);
    (id != 0).then_some(id)
}

/// Read-only snapshot for `debugViewer`.
pub(crate) fn debug_state() -> (bool, Option<u32>, Option<&'static str>, Option<[f64; 2]>) {
    let rt = PORTAL.lock();
    let active = rt.model.is_active();
    let display = rt.model.active_display();
    let mode = rt.model.motion_mode().map(|m| match m {
        MotionMode::Unknown => "unknown",
        MotionMode::Relative => "relative",
        MotionMode::Absolute => "absolute",
    });
    let surrogate = rt.model.surrogate().map(|(x, y)| [x, y]);
    (active, display, mode, surrogate)
}

fn publish_panic_home(active: bool, home: Point) {
    if active && home.0.is_finite() && home.1.is_finite() {
        PANIC_X.store(home.0.to_bits(), Ordering::Relaxed);
        PANIC_Y.store(home.1.to_bits(), Ordering::Relaxed);
        PANIC_ACTIVE.store(true, Ordering::Release);
    } else {
        PANIC_ACTIVE.store(false, Ordering::Release);
    }
}

/// Best-effort lock-free cursor return from the panic hook.
pub(crate) fn restore_after_panic() {
    if !PANIC_ACTIVE.swap(false, Ordering::AcqRel) {
        return;
    }
    let x = f64::from_bits(PANIC_X.load(Ordering::Relaxed));
    let y = f64::from_bits(PANIC_Y.load(Ordering::Relaxed));
    if x.is_finite() && y.is_finite() {
        let _ = real_input::warp_cursor_raw((x, y));
    }
}

fn current_user_displays() -> Vec<Rect> {
    let cached = with_pointer_layout(|layout| layout.users.to_vec());
    if !cached.is_empty() {
        return cached;
    }
    cg::physical_displays()
        .into_iter()
        .map(cg::display_bounds)
        .filter(|r| r.width >= 1.0 && r.height >= 1.0)
        .collect()
}

fn clear_active_flags() {
    ACTIVE.store(false, Ordering::Release);
    ACTIVE_DISPLAY.store(0, Ordering::Release);
    publish_panic_home(false, (0.0, 0.0));
    native::set_portal_mouse_window(None);
}

fn finish_exit_after_locks(exit_to: Point) {
    portal_cursor::hide();
    native::main_async(move || {
        super::ensure_viewer_mouse_at(exit_to);
    });
}

fn complete_exit_locked(
    rt: &mut PortalRuntime,
    turn: &mut PointerTurn,
    exit_to: Point,
    warp_now: bool,
    reason: &str,
) -> Point {
    let serial = rt
        .serial
        .take()
        .or_else(|| rt.pending_exit.take().map(|(s, _)| s));
    rt.pending_exit = None;
    rt.last_occluder_refresh = None;
    clear_active_flags();
    let users = current_user_displays();
    let target = visible(exit_to, &users).unwrap_or(exit_to);
    if let Some(serial) = serial {
        turn.update_portal_return(serial, target);
        if warp_now {
            let _ = real_input::warp_cursor_raw(target);
        }
        turn.released(serial, Some(now()));
    } else if warp_now {
        let _ = real_input::warp_cursor_raw(target);
    }
    tracing::debug!(
        "viewer portal: exit ({reason}) -> ({:.1}, {:.1})",
        target.0,
        target.1
    );
    target
}

/// Update live Viewer screen-space geometry. Must be called outside `STATE`.
pub(crate) fn publish_geometry(next: Option<PortalGeometry>) {
    let users = current_user_displays();
    let exited = {
        let mut rt = PORTAL.lock();
        if let Some(exit_to) = rt.model.set_geometry(next, &users) {
            let mut turn = real_input::lock_turn_for_portal();
            Some(complete_exit_locked(
                &mut rt,
                &mut turn,
                exit_to,
                true,
                "geometry_changed",
            ))
        } else {
            if let Some(surrogate) = rt.model.surrogate() {
                publish_panic_home(true, surrogate);
                if let Some(serial) = rt.serial {
                    let mut turn = real_input::lock_turn_for_portal();
                    turn.update_portal_return(serial, surrogate);
                }
            }
            None
        }
    };
    if let Some(to) = exited {
        finish_exit_after_locks(to);
    }
}

/// Force-exit any active Portal visit and warp the real cursor back to the
/// matching User Display point. Respects `PORTAL -> TURN` lock order.
pub(crate) fn force_exit(reason: &'static str) -> Option<Point> {
    let exited = {
        let mut rt = PORTAL.lock();
        let users = current_user_displays();
        if let Some(exit_to) = rt.model.force_exit(&users) {
            let mut turn = real_input::lock_turn_for_portal();
            Some(complete_exit_locked(
                &mut rt, &mut turn, exit_to, true, reason,
            ))
        } else if let Some((_, exit_to)) = rt.pending_exit {
            let mut turn = real_input::lock_turn_for_portal();
            Some(complete_exit_locked(
                &mut rt, &mut turn, exit_to, true, reason,
            ))
        } else {
            None
        }
    };
    if let Some(to) = exited {
        finish_exit_after_locks(to);
    }
    exited
}

/// Called from `real_input::placement::{for_loan, session_pause}` while
/// `GESTURE` is held. Strictly enforces `GESTURE -> PORTAL -> TURN` order,
/// exits any active Portal atomically, and returns the locked `TurnGuard`
/// together with any exited User Display return point.
pub(in crate::mac) fn preempt_and_lock_turn(
    lock_turn: impl FnOnce() -> TurnGuard,
) -> (TurnGuard, Option<Point>) {
    let (exited, turn) = {
        let mut rt = PORTAL.lock();
        let mut turn = lock_turn();
        let users = current_user_displays();
        let exited = if let Some(exit_to) = rt.model.force_exit(&users) {
            Some(complete_exit_locked(
                &mut rt,
                &mut turn,
                exit_to,
                true,
                "preempted",
            ))
        } else if let Some((_, exit_to)) = rt.pending_exit {
            Some(complete_exit_locked(
                &mut rt,
                &mut turn,
                exit_to,
                true,
                "preempted",
            ))
        } else {
            None
        };
        (exited, turn)
    };
    if let Some(to) = exited {
        finish_exit_after_locks(to);
    }
    (turn, exited)
}

/// Called from `cg::display_changed` on `kCGDisplayBeginConfigurationFlag`.
pub(crate) fn on_display_reconfiguring() {
    if is_active() {
        let _ = force_exit("display_reconfiguring");
    }
}

/// Called from `private_tap` on `TapDisabledByTimeout | TapDisabledByUserInput`.
pub(crate) fn on_tap_disabled() {
    let _ = force_exit("tap_disabled");
}

/// Handle a `KeyDown` event on the HID tap while Portal or Portal focus is live.
pub(super) fn on_hid_key_down(cg: &CGEvent) {
    let code = CGEvent::integer_value_field(Some(cg), CGEventField::KeyboardEventKeycode);
    let flags = CGEvent::flags(Some(cg));
    let cmd = flags.contains(CGEventFlags::MaskCommand);
    let ctrl = flags.contains(CGEventFlags::MaskControl);
    let alt = flags.contains(CGEventFlags::MaskAlternate);

    // Emergency escape chords: `Cmd+Tab` (48) or Stop chord `⌃⌥⌘.` (47).
    if is_active() && ((cmd && code == 48) || (cmd && ctrl && alt && code == 47)) {
        let _ = force_exit("escape_chord");
        return;
    }

    // Keep Takeover Done Signal alive while the user types into an app on the
    // Portal-focused Agent Display.
    if let Some(display) = active_display().or_else(portal_focus::active_display) {
        notify_main_input(display, false, false);
    }
}

/// Handle one mouse/scroll event on the HID tap thread.
/// - `None`: Portal inactive / did not enter -> fall through to existing tap logic.
/// - `Some(true)`: Swallow event (e.g. `< 3pt` left-click micro-tremor drag).
/// - `Some(false)`: Pass event natively to WindowServer (with location rewritten).
pub(super) fn handle_hid_event(kind: CGEventType, cg: &CGEvent, capture: Capture) -> Option<bool> {
    if !enabled() {
        return None;
    }
    let event_kind = portal_event_kind(kind, cg)?;
    let timestamp = capture.decoded.unwrap_or(Stamp(Duration::ZERO));
    let loc = CGEvent::location(Some(cg));
    let mut raw = (loc.x, loc.y);
    let delta = match event_kind {
        PortalEventKind::Move | PortalEventKind::Drag(_) => (
            CGEvent::double_value_field(Some(cg), CGEventField::MouseEventDeltaX),
            CGEvent::double_value_field(Some(cg), CGEventField::MouseEventDeltaY),
        ),
        _ => (0.0, 0.0),
    };

    // Flush any deferred post-Up exit before processing the next event. If the
    // event arrived in the 16 ms post-Up window with stale Agent Display coords,
    // rewrite it to the returned User Display coordinate before stepping.
    let users = with_pointer_layout(|layout| layout.users.to_vec());
    if let Some(exit_to) = flush_pending_exit()
        && !users.iter().any(|r| r.contains(raw))
    {
        raw = exit_to;
        CGEvent::set_location(Some(cg), CGPoint::new(exit_to.0, exit_to.1));
    }

    let input = PortalInput {
        kind: event_kind,
        raw,
        delta,
        timestamp,
        any_button_down: real_input::user_button_down(),
    };

    let mut rt = PORTAL.lock();
    let prev_display = rt.model.active_display().unwrap_or(0);
    let step = rt.model.step(input, &users);
    match step {
        PortalStep::PassThrough => None,
        PortalStep::ProbeEntry { geometry, at } => {
            // Drop PORTAL lock before calling `cg::above_with_occluders`.
            drop(rt);
            try_enter_and_route(kind, event_kind, cg, capture, geometry, at, timestamp)
        }
        PortalStep::Route {
            target,
            surrogate,
            takes_over,
            held,
        } => {
            let info =
                prepare_route_locked(&mut rt, event_kind, raw, target, surrogate, takes_over);
            drop(rt);
            finish_route_unlocked(
                cg,
                kind,
                capture,
                RouteOutcome {
                    target,
                    surrogate,
                    takes_over,
                    held,
                },
                info,
            );
            Some(false)
        }
        PortalStep::Swallow { surrogate } => {
            if let Some(serial) = rt.serial {
                let mut turn = real_input::lock_turn_for_portal();
                turn.update_portal_return(serial, surrogate);
            }
            publish_panic_home(true, surrogate);
            drop(rt);
            portal_cursor::show_at(surrogate);
            Some(true)
        }
        PortalStep::Exit { to, rewrite } => {
            let mut turn = real_input::lock_turn_for_portal();
            let final_to = complete_exit_locked(&mut rt, &mut turn, to, rewrite, "boundary");
            drop(turn);
            drop(rt);
            finish_exit_after_locks(final_to);
            if rewrite {
                CGEvent::set_location(Some(cg), CGPoint::new(final_to.0, final_to.1));
            }
            Some(false)
        }
        PortalStep::DeliverThenExit {
            target,
            exit_to,
            held,
        } => {
            if let Some(serial) = rt.serial.take() {
                rt.pending_exit = Some((serial, exit_to));
                let mut turn = real_input::lock_turn_for_portal();
                turn.update_portal_return(serial, exit_to);
            }
            publish_panic_home(true, exit_to);
            drop(rt);
            CGEvent::set_location(Some(cg), CGPoint::new(target.0, target.1));
            record_hid_user_event(kind, cg, capture);
            if prev_display != 0 {
                notify_main_input(prev_display, false, held);
            }
            schedule_deferred_exit();
            Some(false)
        }
    }
}

#[derive(Clone, Copy)]
struct RouteMeta {
    geom: Option<PortalGeometry>,
    mode: Option<MotionMode>,
    display: u32,
    need_occluder_scan: bool,
    report_motion: bool,
}

fn prepare_route_locked(
    rt: &mut PortalRuntime,
    event_kind: PortalEventKind,
    raw: Point,
    target: Point,
    surrogate: Point,
    takes_over: bool,
) -> RouteMeta {
    let geom = rt.model.geometry();
    let mode = rt.model.motion_mode();
    let display = rt.model.active_display().unwrap_or(0);
    let need_occluder_scan = matches!(event_kind, PortalEventKind::Move)
        && rt
            .last_occluder_refresh
            .is_none_or(|t| t.elapsed() >= OCCLUDER_REFRESH);
    if need_occluder_scan {
        rt.last_occluder_refresh = Some(Instant::now());
    }
    let report_motion = !takes_over
        && (matches!(event_kind, PortalEventKind::Up(_))
            || rt
                .last_motion_report
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(200)));
    if report_motion || takes_over {
        rt.last_motion_report = Some(Instant::now());
    }
    if let Some(serial) = rt.serial {
        let mut turn = real_input::lock_turn_for_portal();
        turn.update_portal_return(serial, surrogate);
        // Keep WindowServer's internal cursor synced with scaled targets while
        // holding `TURN` so an Input Loan `Detached` cannot race.
        let off_target = (raw.0 - target.0).abs() > 0.5 || (raw.1 - target.1).abs() > 0.5;
        if geom.is_some_and(|g| !g.display_bounds.contains(raw)) || off_target {
            let _ = real_input::warp_cursor_raw(target);
        }
    }
    publish_panic_home(true, surrogate);
    RouteMeta {
        geom,
        mode,
        display,
        need_occluder_scan,
        report_motion,
    }
}

#[derive(Clone, Copy)]
struct RouteOutcome {
    target: Point,
    surrogate: Point,
    takes_over: bool,
    held: bool,
}

fn finish_route_unlocked(
    cg: &CGEvent,
    kind: CGEventType,
    capture: Capture,
    out: RouteOutcome,
    meta: RouteMeta,
) {
    apply_route_event(cg, kind, out.target, meta.geom, meta.mode);
    record_hid_user_event(kind, cg, capture);
    portal_cursor::show_at(out.surrogate);

    if out.takes_over && meta.display != 0 {
        portal_focus::note_portal_interaction(meta.display, crate::mac::input::front());
        notify_main_input(meta.display, true, out.held);
    } else if meta.report_motion && meta.display != 0 {
        notify_main_input(meta.display, false, out.held);
    }
    if meta.need_occluder_scan
        && let Some(g) = meta.geom
    {
        spawn_occluder_refresh(g.window, out.surrogate);
    }
}

fn try_enter_and_route(
    kind: CGEventType,
    event_kind: PortalEventKind,
    cg: &CGEvent,
    capture: Capture,
    geometry: PortalGeometry,
    at: Point,
    timestamp: Stamp,
) -> Option<bool> {
    if activity::session_pause().is_some()
        || cg::window_display_role(geometry.display) != DisplayRole::Agent
    {
        return None;
    }
    let (live_window_bounds, covered, menu, occluders) =
        cg::above_with_occluders(geometry.window, at)?;
    if covered || menu {
        return None;
    }
    // Rebase picture/entry against live CG window origin if it moved slightly
    // ahead of AppKit's notification.
    let live_geom = rebase_geometry_to_window(geometry, live_window_bounds);
    if !live_geom.can_enter() || !live_geom.entry.contains(at) {
        return None;
    }

    let change = cg::display_change_state();
    if change.reconfiguring {
        return None;
    }
    let live_bounds = cg::display_bounds(live_geom.display);
    // Avoid float round-trip drift in `entry` when `live_bounds` is unchanged.
    let live_geom = if live_bounds == live_geom.display_bounds {
        live_geom
    } else {
        PortalGeometry::new(
            live_geom.window,
            live_geom.display,
            live_geom.picture,
            live_bounds,
            menubar_from_geom(live_geom),
            live_geom.eligible,
        )
    };
    if !live_geom.can_enter() || !live_geom.entry.contains(at) {
        return None;
    }

    let target = viewer_to_agent(at, live_geom.picture, live_geom.display_bounds);
    let (target, follow) = activate_portal_locked(
        &EntryParams {
            geometry,
            live_geom,
            at,
            target,
            event_kind,
            timestamp,
            generation: change.generation,
        },
        occluders,
    )?;
    portal_cursor::show_at(at);
    CGEvent::set_location(Some(cg), CGPoint::new(target.0, target.1));
    record_hid_user_event(kind, cg, capture);
    if let Some(PortalStep::Route {
        takes_over, held, ..
    }) = follow
    {
        if takes_over {
            portal_focus::note_portal_interaction(live_geom.display, crate::mac::input::front());
        }
        notify_main_input(live_geom.display, takes_over, held);
    } else {
        notify_main_input(live_geom.display, false, false);
    }
    Some(false)
}

#[derive(Clone, Copy)]
struct EntryParams {
    geometry: PortalGeometry,
    live_geom: PortalGeometry,
    at: Point,
    target: Point,
    event_kind: PortalEventKind,
    timestamp: Stamp,
    generation: u64,
}

fn activate_portal_locked(
    p: &EntryParams,
    occluders: Vec<Rect>,
) -> Option<(Point, Option<PortalStep>)> {
    let mut rt = PORTAL.lock();
    if rt.model.is_active() || rt.model.geometry() != Some(p.geometry) {
        return None;
    }
    let mut turn = real_input::lock_turn_for_portal();
    let (serial, users) = with_pointer_layout(|layout| {
        if p.generation != layout.generation || layout.users.is_empty() {
            return None;
        }
        let serial = turn.enter_portal(p.live_geom.display_bounds, p.at, p.timestamp, layout)?;
        if !turn.can_warp(
            serial,
            p.live_geom.display_bounds,
            DisplayRole::Agent,
            p.target,
            layout,
        ) {
            turn.released(serial, None);
            return None;
        }
        Some((serial, layout.users.to_vec()))
    })?;
    if p.live_geom != p.geometry {
        let _ = rt.model.set_geometry(Some(p.live_geom), &users);
    }
    if !real_input::warp_cursor_raw(p.target) {
        turn.released(serial, None);
        return None;
    }
    let Some(activated_target) =
        rt.model
            .activate(p.live_geom, p.at, p.timestamp, &users, occluders)
    else {
        let _ = real_input::warp_cursor_raw(p.at);
        turn.released(serial, None);
        return None;
    };
    rt.serial = Some(serial);
    rt.last_occluder_refresh = Some(Instant::now());
    ACTIVE.store(true, Ordering::Release);
    ACTIVE_DISPLAY.store(p.live_geom.display, Ordering::Release);
    publish_panic_home(true, p.at);
    native::set_portal_mouse_window(Some(p.live_geom.window));
    turn.sync_busy();
    tracing::debug!(
        "viewer portal: enter display={} at=({:.1},{:.1}) -> target=({:.1},{:.1})",
        p.live_geom.display,
        p.at.0,
        p.at.1,
        activated_target.0,
        activated_target.1,
    );
    // If entry happened directly on a Down or Scroll (no prior Move), step
    // it with the original User Display `at` so `ENTRY_WARP_GRACE` stays
    // intact until WindowServer emits events on the Agent Display.
    let follow = if matches!(
        p.event_kind,
        PortalEventKind::Down(_) | PortalEventKind::Scroll
    ) {
        Some(rt.model.step(
            PortalInput {
                kind: p.event_kind,
                raw: p.at,
                delta: (0.0, 0.0),
                timestamp: p.timestamp,
                any_button_down: matches!(p.event_kind, PortalEventKind::Down(_)),
            },
            &users,
        ))
    } else {
        None
    };
    Some((activated_target, follow))
}

fn schedule_deferred_exit() {
    let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
        DispatchQueueGlobalPriority::High,
    ));
    let when = DispatchTime::try_from(DELIVER_EXIT_DELAY).unwrap_or(DispatchTime::NOW);
    if queue
        .after(when, || {
            let _ = flush_pending_exit();
        })
        .is_err()
    {
        let _ = flush_pending_exit();
    }
}

fn flush_pending_exit() -> Option<Point> {
    let exited = {
        let mut rt = PORTAL.lock();
        let (_, exit_to) = rt.pending_exit?;
        let mut turn = real_input::lock_turn_for_portal();
        complete_exit_locked(&mut rt, &mut turn, exit_to, true, "post_up_exit")
    };
    finish_exit_after_locks(exited);
    Some(exited)
}

fn spawn_occluder_refresh(window: u32, surrogate: Point) {
    if OCCLUDER_SCAN_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return;
    }
    let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
        DispatchQueueGlobalPriority::Default,
    ));
    queue.exec_async(move || {
        let result = cg::above_with_occluders(window, surrogate);
        OCCLUDER_SCAN_IN_FLIGHT.store(false, Ordering::Release);
        let exited = {
            let mut rt = PORTAL.lock();
            if rt.model.active_window() != Some(window) {
                return;
            }
            let users = current_user_displays();
            let exit_to = match result {
                None => rt.model.force_exit(&users),
                Some((_, covered, menu, occluders)) => {
                    let still_at_sample = rt.model.surrogate().is_some_and(|cur| {
                        (cur.0 - surrogate.0).abs() <= 2.0 && (cur.1 - surrogate.1).abs() <= 2.0
                    });
                    if menu || (covered && still_at_sample && !rt.model.has_buttons_held()) {
                        rt.model.force_exit(&users)
                    } else {
                        rt.model.set_occluders(occluders, &users)
                    }
                }
            };
            if let Some(to) = exit_to {
                let mut turn = real_input::lock_turn_for_portal();
                Some(complete_exit_locked(
                    &mut rt, &mut turn, to, true, "occluded",
                ))
            } else {
                None
            }
        };
        if let Some(to) = exited {
            finish_exit_after_locks(to);
        }
    });
}
