//! HID event routing, entry activation, and occlusion refresh for the Viewer Pointer Portal.

use super::events::{
    MotionDeltas, menubar_from_geom, notify_main_input, portal_event_kind,
    rebase_geometry_to_window, record_hid_user_event,
};
use super::{
    ACTIVE, ACTIVE_DISPLAY, ACTIVE_VISIT, NEXT_VISIT, PORTAL, PortalRuntime, active_display,
    complete_exit_locked, current_user_displays, finish_exit_after_locks, flush_pending_exit,
    force_exit, is_active, last_exit_point, publish_panic_home, schedule_deferred_exit,
};
use crate::mac::{
    activity, cg,
    clock::{Capture, Stamp},
    cursor_guard::with_pointer_layout,
    native, real_input,
    viewer_input::{portal_cursor, portal_focus, portal_tap::HitTest},
};
use agent_screen_model::{
    model::DisplayRole,
    viewer_portal::{
        Point, PortalEventKind, PortalGeometry, PortalInput, PortalMotion, PortalStep,
    },
};
use dispatch2::{DispatchQueue, DispatchQueueGlobalPriority, GlobalQueueIdentifier};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags, CGEventType};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const OCCLUDER_REFRESH: Duration = Duration::from_millis(120);

/// Handle a `KeyDown` event on the HID tap while Portal or Portal focus is live.
pub(in crate::mac::viewer_input) fn on_hid_key_down(cg: &CGEvent) {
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
        let rt = PORTAL.lock();
        notify_main_input(display, false, rt.held_display == Some(display), None);
    }
}

#[cfg(test)]
mod replay;

fn read_motion(event_kind: PortalEventKind, cg: &CGEvent, active: bool) -> PortalMotion {
    if !active || !event_kind.moves_pointer() {
        return PortalMotion::Quartz((0., 0.));
    }
    super::motion::accelerated_delta(cg).map_or_else(
        || {
            PortalMotion::Quartz((
                CGEvent::double_value_field(Some(cg), CGEventField::MouseEventDeltaX),
                CGEvent::double_value_field(Some(cg), CGEventField::MouseEventDeltaY),
            ))
        },
        PortalMotion::Relative,
    )
}

fn step_pointer(
    rt: &mut PortalRuntime,
    kind: PortalEventKind,
    raw: Point,
    motion: PortalMotion,
    timestamp: Stamp,
    discarded: bool,
) -> PortalStep {
    let active = rt.model.is_active();
    if !active && !rt.model.geometry().is_some_and(|g| g.entry.contains(raw)) {
        return PortalStep::PassThrough;
    }
    let input = PortalInput {
        kind,
        raw,
        motion,
        timestamp,
        any_button_down: match kind {
            PortalEventKind::Down(button) if !active => {
                real_input::button_down_except(Some(button))
            }
            PortalEventKind::Move | PortalEventKind::Scroll
                if !active || rt.model.has_buttons_held() =>
            {
                real_input::user_button_down()
            }
            _ => false,
        },
    };
    if active {
        with_pointer_layout(|layout| {
            if discarded {
                rt.model.step_discarded(input, layout.users)
            } else {
                rt.model.step(input, layout.users)
            }
        })
    } else {
        rt.model.step(input, &[])
    }
}

/// Handle one mouse/scroll event on the HID tap thread.
/// - `None`: No Portal route. Only queued events from a recent exit may need remapping.
/// - `Some(true)`: Swallow event.
/// - `Some(false)`: Pass event natively to WindowServer (with location rewritten).
pub(in crate::mac::viewer_input) fn handle_hid_event(
    kind: CGEventType,
    cg: &CGEvent,
    capture: Capture,
    probe: &mut HitTest,
) -> Option<bool> {
    if super::reconcile_after_panic() {
        return Some(true);
    }
    let event_kind = portal_event_kind(kind, cg)?;
    let rejected = super::desktop::rejected_tail(event_kind);
    let routed = route_event(kind, event_kind, cg, capture, probe, rejected);
    if matches!(event_kind, PortalEventKind::Down(_)) && !is_active() {
        portal_focus::revoke_activation(None);
    }
    if rejected {
        if routed.is_none() {
            record_hid_user_event(kind, event_kind, capture);
        }
        return Some(true);
    }
    routed
}

fn route_event(
    kind: CGEventType,
    event_kind: PortalEventKind,
    cg: &CGEvent,
    capture: Capture,
    probe: &mut HitTest,
    discarded: bool,
) -> Option<bool> {
    let timestamp = capture.decoded.unwrap_or(Stamp(Duration::ZERO));
    let loc = CGEvent::location(Some(cg));
    let mut raw = (loc.x, loc.y);
    let motion = read_motion(event_kind, cg, is_active());

    let mut rt = PORTAL.lock();
    if rt.pending_exit.is_some() {
        let visit = rt.visit;
        drop(rt);
        if let Some(exit_to) = flush_pending_exit(visit)
            && !with_pointer_layout(|layout| layout.users.iter().any(|r| r.contains(raw)))
        {
            raw = exit_to;
            CGEvent::set_location(Some(cg), CGPoint::new(exit_to.0, exit_to.1));
        }
        rt = PORTAL.lock();
    }
    if (matches!(event_kind, PortalEventKind::Down(_))
        || (event_kind == PortalEventKind::Scroll && rt.last_occluder_refresh.is_none()))
        && !rt.model.has_buttons_held()
        && let (Some(window), Some(at)) = (rt.model.active_window(), rt.model.surrogate())
    {
        let visit = rt.visit;
        drop(rt);
        if let Some(handled) = revalidate_occlusion(cg, visit, window, at, probe) {
            return Some(handled);
        }
        rt = PORTAL.lock();
        if rt.visit != visit || rt.model.surrogate() != Some(at) {
            return Some(true);
        }
    }
    if let Some((exited, swallow)) = recover_retry_on_hid_locked(&mut rt, cg, raw) {
        drop(rt);
        if let Some(target) = exited {
            finish_exit_after_locks(target, false);
        }
        return Some(swallow);
    }
    let step = step_pointer(&mut rt, event_kind, raw, motion, timestamp, discarded);
    if rt.press.is_some() {
        rt.track_window(event_kind, &step);
    }
    match step {
        PortalStep::PassThrough => None,
        PortalStep::ProbeEntry { geometry, at } => {
            drop(rt);
            try_enter_and_route(kind, event_kind, cg, capture, geometry, at, probe)
        }
        PortalStep::Route {
            target,
            surrogate,
            held,
        } => {
            if discarded {
                publish_panic_home(true, surrogate);
                portal_cursor::show_at_visit(rt.visit, surrogate, None);
                record_hid_user_event(kind, event_kind, capture);
                return Some(true);
            }
            let route = Route {
                motion,
                target,
                surrogate,
                held,
            };
            let meta = prepare_route_locked(&mut rt, cg, event_kind, raw, &route);
            drop(rt);
            Some(finish_route_unlocked(
                cg, kind, event_kind, capture, &route, &meta,
            ))
        }
        PortalStep::Hold { target } => {
            if discarded {
                return Some(true);
            }
            // Dropping a drag packet leaves WindowServer's live pointer at
            // the raw position, even while AppKit tracks a stationary click.
            CGEvent::set_type(Some(cg), CGEventType::MouseMoved);
            rt.deltas.write(cg, PortalEventKind::Move, target);
            let visit = rt.visit;
            drop(rt);
            Some(swallow_if_preempted(visit, cg, PortalEventKind::Move))
        }
        PortalStep::Exit { to, rewrite } => {
            let mut turn = real_input::lock_turn_for_portal();
            let (final_to, retry) =
                complete_exit_locked(&mut rt, &mut turn, to, rewrite, false, "boundary");
            if rewrite {
                CGEvent::set_location(Some(cg), CGPoint::new(final_to.0, final_to.1));
            }
            drop(turn);
            drop(rt);
            finish_exit_after_locks(final_to, retry);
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
            CGEvent::set_location(Some(cg), CGPoint::new(target.0, target.1));
            let visit = rt.visit;
            if !discarded && let Some(g) = rt.model.geometry() {
                rt.report(g.display, false, held, None);
            }
            drop(rt);
            record_hid_user_event(kind, event_kind, capture);
            schedule_deferred_exit(visit);
            Some(false)
        }
    }
}

/// While a failed return warp is still retrying, never let HID events reach the
/// hidden Agent Display: finish recovery under `TURN` if the pointer is back or
/// the warp succeeds, otherwise swallow without resetting the retry timer.
fn recover_retry_on_hid_locked(
    rt: &mut PortalRuntime,
    cg: &CGEvent,
    raw: Point,
) -> Option<(Option<Point>, bool)> {
    let retry = rt.retry_exit?;
    let users = current_user_displays();
    let on_user = users.iter().any(|r| r.contains(raw));
    let desired = if on_user { raw } else { retry.target };
    let target = agent_screen_model::pointer_turn::visible(desired, &users).unwrap_or(desired);
    let mut turn = real_input::lock_turn_for_portal();
    if on_user || real_input::warp_cursor_raw(target) {
        rt.retry_exit = None;
        publish_panic_home(false, (0.0, 0.0));
        if let Some(serial) = retry.serial {
            turn.update_portal_return(serial, target);
            turn.released(serial, Some(crate::mac::clock::now()));
        }
        if !on_user {
            CGEvent::set_location(Some(cg), CGPoint::new(target.0, target.1));
        }
        return Some((Some(target), false));
    }
    Some((None, true))
}

fn revalidate_occlusion(
    cg: &CGEvent,
    visit: u64,
    window: u32,
    surrogate: Point,
    probe: &mut HitTest,
) -> Option<bool> {
    // A native menu anywhere on the user's screens takes the dismissal
    // press even when WindowServer still hits the Viewer at this point.
    if probe.unobstructed(window, surrogate).is_some() {
        return None;
    }
    let users = &current_user_displays();
    let exited = {
        let mut rt = PORTAL.lock();
        if rt.visit != visit
            || rt.model.active_window() != Some(window)
            || rt.model.has_buttons_held()
        {
            return None;
        }
        if let Some(to) = rt.model.force_exit(users) {
            let mut turn = real_input::lock_turn_for_portal();
            let (final_to, retry) =
                complete_exit_locked(&mut rt, &mut turn, to, true, false, "input_occluded");
            CGEvent::set_location(Some(cg), CGPoint::new(final_to.0, final_to.1));
            Some((final_to, retry))
        } else {
            None
        }
    };
    let (to, retry) = exited?;
    finish_exit_after_locks(to, retry);
    Some(false)
}

struct RouteMeta {
    visit: u64,
    report_display: Option<u32>,
    scan_window: Option<u32>,
}

struct Route {
    motion: PortalMotion,
    target: Point,
    surrogate: Point,
    held: bool,
}

fn needs_warp(
    kind: PortalEventKind,
    motion: PortalMotion,
    g: &PortalGeometry,
    raw: Point,
    target: Point,
    live: impl FnOnce() -> Option<Point>,
) -> bool {
    let aligned = |p: Point| {
        g.display_bounds.contains(p) && (p.0 - target.0).abs() < 1. && (p.1 - target.1).abs() < 1.
    };
    match kind {
        PortalEventKind::Move => !g.display_bounds.contains(raw) && !g.entry.contains(raw),
        // A native drag can track the unscaled hardware position between
        // deliveries of the rewritten event. Absolute devices own their origin.
        PortalEventKind::Drag(_) => match motion {
            PortalMotion::Relative(_) => !aligned(raw),
            PortalMotion::Quartz(_) => !g.display_bounds.contains(raw),
        },
        // CGEventCreate reports the last delivered point even when the HID
        // device still measures the next drag from the unscaled position.
        PortalEventKind::Down(_) | PortalEventKind::Up(_) => !aligned(raw),
        PortalEventKind::Scroll => !aligned(raw) && !live().is_some_and(aligned),
    }
}

fn prepare_route_locked(
    rt: &mut PortalRuntime,
    cg: &CGEvent,
    kind: PortalEventKind,
    raw: Point,
    route: &Route,
) -> RouteMeta {
    let visit = rt.visit;
    let now = Instant::now();
    let scan_window = if kind == PortalEventKind::Move
        && rt
            .last_occluder_refresh
            .is_some_and(|t| now.duration_since(t) >= OCCLUDER_REFRESH)
    {
        rt.last_occluder_refresh = None;
        rt.model.active_window()
    } else {
        None
    };
    let report_display = if !kind.moves_pointer()
        || rt
            .last_motion_report
            .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(200))
    {
        rt.model.active_display()
    } else {
        None
    };
    if rt.model.geometry().is_some_and(|g| {
        (kind == PortalEventKind::Drag(0)
            && rt.model.dragging_window()
            && matches!(route.motion, PortalMotion::Quartz(_))
            && raw != route.target)
            || needs_warp(
                kind,
                route.motion,
                &g,
                raw,
                route.target,
                real_input::cursor_location,
            )
    }) {
        let _turn = real_input::lock_turn_for_portal();
        // CGWarpMouseCursorPosition truncates global coordinates, including
        // negative ones. Round only the hardware correction, never the event.
        let at = (route.target.0.round(), route.target.1.round());
        if real_input::warp_cursor_raw(at) && kind != PortalEventKind::Move {
            rt.model
                .note_pointer_warp(raw, at, crate::mac::clock::now());
        }
    }
    publish_panic_home(true, route.surrogate);
    rt.deltas.write(cg, kind, route.target);
    let hover = (kind == PortalEventKind::Move && !route.held).then_some(route.target);
    portal_cursor::show_at_visit(visit, route.surrogate, hover);
    RouteMeta {
        visit,
        report_display,
        scan_window,
    }
}

fn report_route(
    visit: u64,
    display: u32,
    kind: PortalEventKind,
    target: Point,
    held: bool,
) -> bool {
    let takes_over = kind.takes_over();
    let recipient = if takes_over {
        let Ok(pid) = super::desktop::recipient(visit, display, kind, target) else {
            return false;
        };
        pid
    } else {
        None
    };
    let mut rt = PORTAL.lock();
    if rt.visit != visit {
        return false;
    }
    if held != rt.held_display.is_some() {
        rt.deltas = MotionDeltas::new(target);
    }
    if let Some((pid, frame)) = recipient {
        if let Some(window) = frame {
            rt.press_window(window, target);
        }
        portal_focus::note_portal_interaction(display, pid);
    }
    rt.report(
        display,
        takes_over,
        held,
        matches!(kind, PortalEventKind::Down(_)).then_some(target),
    );
    true
}

fn finish_route_unlocked(
    cg: &CGEvent,
    kind: CGEventType,
    event_kind: PortalEventKind,
    capture: Capture,
    out: &Route,
    meta: &RouteMeta,
) -> bool {
    if ACTIVE_VISIT.load(Ordering::Acquire) != meta.visit {
        return reconcile_preempted_event(cg, event_kind);
    }
    record_hid_user_event(kind, event_kind, capture);
    if let Some(display) = meta.report_display
        && !report_route(meta.visit, display, event_kind, out.target, out.held)
    {
        return true;
    }
    if let Some(window) = meta.scan_window {
        spawn_occluder_refresh(meta.visit, window, out.surrogate, None);
    }
    swallow_if_preempted(meta.visit, cg, event_kind)
}

fn swallow_if_preempted(visit: u64, cg: &CGEvent, kind: PortalEventKind) -> bool {
    ACTIVE_VISIT.load(Ordering::Acquire) != visit && reconcile_preempted_event(cg, kind)
}

fn reconcile_preempted_event(cg: &CGEvent, event_kind: PortalEventKind) -> bool {
    if event_kind.moves_pointer() {
        return true;
    }
    let to = last_exit_point();
    if to.0.is_finite() && to.1.is_finite() {
        CGEvent::set_location(Some(cg), CGPoint::new(to.0, to.1));
    }
    false
}

fn try_enter_and_route(
    kind: CGEventType,
    event_kind: PortalEventKind,
    cg: &CGEvent,
    capture: Capture,
    geometry: PortalGeometry,
    at: Point,
    probe: &mut HitTest,
) -> Option<bool> {
    if activity::session_pause().is_some()
        || cg::window_display_role(geometry.display) != DisplayRole::Agent
    {
        return None;
    }
    let live_geom =
        if event_kind == PortalEventKind::Move && cg::hit_window_at(at) == Some(geometry.window) {
            geometry
        } else {
            let bounds = probe.unobstructed(geometry.window, at)?;
            rebase_geometry_to_window(geometry, bounds)
        };
    let change = cg::display_change_state();
    if change.reconfiguring {
        return None;
    }
    let live_bounds = cg::display_bounds(live_geom.display);
    let live_geom = if live_bounds == live_geom.display_bounds {
        live_geom
    } else {
        let mut updated = PortalGeometry::new(
            live_geom.window,
            live_geom.display,
            live_geom.picture,
            live_bounds,
            menubar_from_geom(live_geom),
            live_geom.eligible,
        );
        updated.window_origin = live_geom.window_origin;
        updated
    };
    if !live_geom.can_enter() || !live_geom.entry.contains(at) {
        return None;
    }
    let (visit, target) = activate_portal_locked(
        &EntryParams {
            geometry,
            live_geom,
            at,
            event_kind,
            timestamp: capture.decoded.unwrap_or(Stamp(Duration::ZERO)),
            generation: change.generation,
        },
        cg,
    )?;
    if ACTIVE_VISIT.load(Ordering::Acquire) != visit {
        return Some(reconcile_preempted_event(cg, event_kind));
    }
    record_hid_user_event(kind, event_kind, capture);
    spawn_occluder_refresh(visit, live_geom.window, at, probe.take());
    if !report_route(
        visit,
        live_geom.display,
        event_kind,
        target,
        matches!(event_kind, PortalEventKind::Down(_)),
    ) {
        return Some(true);
    }
    Some(swallow_if_preempted(visit, cg, event_kind))
}

#[derive(Clone, Copy)]
struct EntryParams {
    geometry: PortalGeometry,
    live_geom: PortalGeometry,
    at: Point,
    event_kind: PortalEventKind,
    timestamp: Stamp,
    generation: u64,
}

fn activate_portal_locked(p: &EntryParams, cg: &CGEvent) -> Option<(u64, Point)> {
    let mut rt = PORTAL.lock();
    if super::SHUTTING_DOWN.load(Ordering::Acquire)
        || rt.model.is_active()
        || rt.retry_exit.is_some()
        || rt.model.geometry() != Some(p.geometry)
    {
        return None;
    }
    let mut turn = real_input::lock_turn_for_portal();
    let (serial, target) = with_pointer_layout(|layout| {
        if p.generation != layout.generation || layout.users.is_empty() {
            return None;
        }
        let serial = turn.enter_portal(p.live_geom.display_bounds, p.at, p.timestamp, layout)?;
        if p.live_geom != p.geometry {
            let _ = rt.model.set_geometry(Some(p.live_geom), layout.users);
        }
        let target = rt.model.activate(
            p.live_geom,
            p.event_kind,
            p.at,
            p.timestamp,
            layout.users,
            Vec::new(),
        );
        if let Some(target) = target
            && turn.can_warp(
                serial,
                p.live_geom.display_bounds,
                DisplayRole::Agent,
                target,
                layout,
            )
        {
            return Some((serial, target));
        }
        rt.model.force_exit(layout.users);
        turn.released(serial, None);
        None
    })?;
    // The hardware cursor leaves the Viewer as soon as Quartz warps it.
    // Queue the layer change first so AppKit can commit it concurrently.
    let visit = NEXT_VISIT.fetch_add(1, Ordering::Relaxed) + 1;
    portal_cursor::begin_visit(
        visit,
        p.at,
        (p.event_kind == PortalEventKind::Move).then_some(target),
    );
    if !real_input::warp_cursor_raw(target) {
        portal_cursor::end_visit(visit);
        rt.model.force_exit(&[]);
        turn.released(serial, None);
        return None;
    }
    rt.model.note_entry_warp(crate::mac::clock::now());
    rt.deltas = MotionDeltas::new(target);
    rt.visit = visit;
    rt.serial = Some(serial);
    rt.last_occluder_refresh = None;
    ACTIVE.store(true, Ordering::Release);
    ACTIVE_DISPLAY.store(p.live_geom.display, Ordering::Release);
    ACTIVE_VISIT.store(visit, Ordering::Release);
    publish_panic_home(true, p.at);
    native::set_portal_mouse_window(Some(p.live_geom.window));
    turn.sync_busy();
    rt.deltas.write(cg, p.event_kind, target);
    tracing::debug!(
        "viewer portal: enter display={} at=({:.1},{:.1}) -> target=({:.1},{:.1})",
        p.live_geom.display,
        p.at.0,
        p.at.1,
        target.0,
        target.1,
    );
    Some((visit, target))
}

fn spawn_occluder_refresh(
    visit: u64,
    window: u32,
    surrogate: Point,
    initial: Option<cg::WindowProbe>,
) {
    let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
        DispatchQueueGlobalPriority::Default,
    ));
    queue.exec_async(move || {
        if ACTIVE_VISIT.load(Ordering::Acquire) != visit {
            return;
        }
        let result = initial.or_else(|| cg::above(window, surrogate)).map(|p| {
            (
                p.covered,
                p.menu,
                if p.menu { Vec::new() } else { p.occluders() },
            )
        });
        let exited = {
            let mut rt = PORTAL.lock();
            if rt.visit != visit || rt.model.active_window() != Some(window) {
                return;
            }
            rt.last_occluder_refresh = Some(Instant::now());
            let users = current_user_displays();
            let exit_to = match result {
                None => rt.model.force_exit(&users),
                Some((covered, menu, occluders)) => {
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
                    &mut rt, &mut turn, to, true, false, "occluded",
                ))
            } else {
                None
            }
        };
        if let Some((to, retry)) = exited {
            finish_exit_after_locks(to, retry);
        }
    });
}
