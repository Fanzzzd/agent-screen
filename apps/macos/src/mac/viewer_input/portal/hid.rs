//! HID event routing, entry activation, and occlusion refresh for the Viewer Pointer Portal.

use super::events::{
    apply_route_event, menubar_from_geom, notify_main_input, portal_event_kind,
    rebase_geometry_to_window, record_hid_user_event,
};
use super::{
    ACTIVE, ACTIVE_DISPLAY, ACTIVE_VISIT, NEXT_VISIT, PORTAL, PortalRuntime, active_display,
    complete_exit_locked, current_user_displays, enabled, finish_exit_after_locks,
    flush_pending_exit, force_exit, is_active, last_exit_point, publish_panic_home,
    schedule_deferred_exit,
};
use crate::mac::{
    activity, cg,
    clock::{Capture, Stamp},
    cursor_guard::with_pointer_layout,
    native, real_input,
    viewer_input::{portal_cursor, portal_focus},
};
use agent_screen_model::{
    model::{DisplayRole, Rect},
    viewer_portal::{
        Point, PortalEventKind, PortalGeometry, PortalInput, PortalMotion, PortalStep,
        viewer_to_agent,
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
        notify_main_input(display, false, false);
    }
}

#[cfg(test)]
mod replay;

fn read_motion(event_kind: PortalEventKind, cg: &CGEvent, active: bool) -> PortalMotion {
    if active
        && matches!(event_kind, PortalEventKind::Move | PortalEventKind::Drag(_))
        && let Some(delta) = super::motion::accelerated_delta(cg)
    {
        return PortalMotion::Relative(delta);
    }
    PortalMotion::Quartz(match event_kind {
        PortalEventKind::Move | PortalEventKind::Drag(_) => (
            CGEvent::double_value_field(Some(cg), CGEventField::MouseEventDeltaX),
            CGEvent::double_value_field(Some(cg), CGEventField::MouseEventDeltaY),
        ),
        _ => (0.0, 0.0),
    })
}

fn step_pointer(
    rt: &mut PortalRuntime,
    kind: PortalEventKind,
    raw: Point,
    motion: PortalMotion,
    timestamp: Stamp,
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
        any_button_down: matches!(kind, PortalEventKind::Move | PortalEventKind::Scroll)
            && real_input::user_button_down(),
    };
    if active {
        with_pointer_layout(|layout| rt.model.step(input, layout.users))
    } else {
        rt.model.step(input, &[])
    }
}

/// Handle one mouse/scroll event on the HID tap thread.
/// - `None`: Portal inactive / did not enter -> fall through to existing tap logic.
/// - `Some(true)`: Swallow event (e.g. `< 3pt` left-click micro-tremor drag).
/// - `Some(false)`: Pass event natively to WindowServer (with location rewritten).
pub(in crate::mac::viewer_input) fn handle_hid_event(
    kind: CGEventType,
    cg: &CGEvent,
    capture: Capture,
) -> Option<bool> {
    if !enabled() {
        return None;
    }
    let event_kind = portal_event_kind(kind, cg)?;
    let timestamp = capture.decoded.unwrap_or(Stamp(Duration::ZERO));
    let loc = CGEvent::location(Some(cg));
    let mut raw = (loc.x, loc.y);
    let motion = read_motion(event_kind, cg, is_active());

    let mut rt = PORTAL.lock();
    if rt.pending_exit.is_some() {
        drop(rt);
        if let Some(exit_to) = flush_pending_exit()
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
        let scanned = rt.last_occluder_refresh.is_some();
        drop(rt);
        if let Some(handled) = revalidate_occlusion(cg, visit, window, at, scanned) {
            return Some(handled);
        }
        rt = PORTAL.lock();
    }
    if let Some((exited, swallow)) = recover_retry_on_hid_locked(&mut rt, cg, raw) {
        drop(rt);
        if let Some(target) = exited {
            finish_exit_after_locks(target, false);
        }
        return Some(swallow);
    }
    let prev_display = rt.model.active_display().unwrap_or(0);
    match step_pointer(&mut rt, event_kind, raw, motion, timestamp) {
        PortalStep::PassThrough => None,
        PortalStep::ProbeEntry { geometry, at } => {
            drop(rt);
            try_enter_and_route(kind, event_kind, cg, capture, geometry, at, timestamp)
        }
        PortalStep::Route {
            target,
            surrogate,
            takes_over,
            held,
        } => {
            let info = prepare_route_locked(
                &mut rt,
                cg,
                &RouteReq {
                    kind,
                    motion,
                    event_kind,
                    raw,
                    target,
                    surrogate,
                    takes_over,
                },
            );
            drop(rt);
            Some(finish_route_unlocked(
                cg,
                kind,
                event_kind,
                capture,
                RouteOutcome {
                    surrogate,
                    takes_over,
                    held,
                },
                info,
            ))
        }
        PortalStep::Swallow { surrogate } => {
            publish_panic_home(true, surrogate);
            portal_cursor::show_at_visit(rt.visit, surrogate);
            Some(true)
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
            drop(rt);
            record_hid_user_event(kind, cg, capture);
            if prev_display != 0 {
                notify_main_input(prev_display, false, held);
            }
            schedule_deferred_exit();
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
    scanned: bool,
) -> Option<bool> {
    if scanned && cg::hit_window_at(surrogate) == Some(window) {
        return None;
    }
    let scan = cg::above_with_occluders(window, surrogate);
    let users = &current_user_displays();
    let exited = {
        let mut rt = PORTAL.lock();
        if rt.visit != visit
            || rt.model.active_window() != Some(window)
            || rt.model.has_buttons_held()
        {
            return None;
        }
        let exit_to = match scan {
            None => rt.model.force_exit(users),
            Some((_, covered, menu, occluders)) => {
                if covered || menu {
                    rt.model.force_exit(users)
                } else {
                    rt.model.set_occluders(occluders, users)
                }
            }
        };
        if let Some(to) = exit_to {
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

#[derive(Clone, Copy)]
struct RouteMeta {
    visit: u64,
    geom: Option<PortalGeometry>,
    display: u32,
    need_occluder_scan: bool,
    report_motion: bool,
}

#[derive(Clone, Copy)]
struct RouteReq {
    kind: CGEventType,
    motion: PortalMotion,
    event_kind: PortalEventKind,
    raw: Point,
    target: Point,
    surrogate: Point,
    takes_over: bool,
}

// WindowServer moves the cursor with a rewritten HID motion event. Buttons
// and scrolls do not move it. Correct display crossings before delivery.
fn needs_warp(kind: PortalEventKind, g: &PortalGeometry, raw: Point, target: Point) -> bool {
    if !g.display_bounds.contains(raw) {
        // A queued move on the Viewer predates the entry warp. Warping again
        // changes the origin of the next hardware delta while it is in flight.
        return kind != PortalEventKind::Move || !g.entry.contains(raw);
    }
    match kind {
        PortalEventKind::Move | PortalEventKind::Drag(_) => false,
        PortalEventKind::Down(_) | PortalEventKind::Up(_) | PortalEventKind::Scroll => {
            (raw.0 - target.0).abs() > 0.5 || (raw.1 - target.1).abs() > 0.5
        }
    }
}

fn prepare_route_locked(rt: &mut PortalRuntime, cg: &CGEvent, req: &RouteReq) -> RouteMeta {
    let visit = rt.visit;
    let geom = rt.model.geometry();
    let mode = rt.model.motion_mode();
    let display = rt.model.active_display().unwrap_or(0);
    let need_occluder_scan = matches!(req.event_kind, PortalEventKind::Move)
        && rt
            .last_occluder_refresh
            .is_some_and(|t| t.elapsed() >= OCCLUDER_REFRESH);
    if need_occluder_scan {
        rt.last_occluder_refresh = None;
    }
    let report_motion = !req.takes_over
        && (matches!(req.event_kind, PortalEventKind::Up(_))
            || rt
                .last_motion_report
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(200)));
    if report_motion || req.takes_over {
        rt.last_motion_report = Some(Instant::now());
    }
    if geom
        .as_ref()
        .is_some_and(|g| needs_warp(req.event_kind, g, req.raw, req.target))
    {
        let _turn = real_input::lock_turn_for_portal();
        let _ = real_input::warp_cursor_raw(req.target);
    }
    publish_panic_home(true, req.surrogate);
    // Serialize CGEvent rewrite and surrogate update while PORTAL is locked so
    // an intervening preemption cannot leave a stale target or ghost cursor.
    apply_route_event(cg, req.kind, req.target, geom, mode, req.motion);
    portal_cursor::show_at_visit(visit, req.surrogate);
    RouteMeta {
        visit,
        geom,
        display,
        need_occluder_scan,
        report_motion,
    }
}

#[derive(Clone, Copy)]
struct RouteOutcome {
    surrogate: Point,
    takes_over: bool,
    held: bool,
}

fn finish_route_unlocked(
    cg: &CGEvent,
    kind: CGEventType,
    event_kind: PortalEventKind,
    capture: Capture,
    out: RouteOutcome,
    meta: RouteMeta,
) -> bool {
    if ACTIVE_VISIT.load(Ordering::Acquire) != meta.visit {
        return reconcile_preempted_event(cg, event_kind);
    }
    record_hid_user_event(kind, cg, capture);
    if out.takes_over && meta.display != 0 {
        portal_focus::note_portal_interaction(meta.display, crate::mac::input::front());
        notify_main_input(meta.display, true, out.held);
    } else if meta.report_motion && meta.display != 0 {
        notify_main_input(meta.display, false, out.held);
    }
    if meta.need_occluder_scan
        && let Some(g) = meta.geom
    {
        spawn_occluder_refresh(meta.visit, g.window, out.surrogate);
    }
    if ACTIVE_VISIT.load(Ordering::Acquire) != meta.visit {
        return reconcile_preempted_event(cg, event_kind);
    }
    false
}

fn reconcile_preempted_event(cg: &CGEvent, event_kind: PortalEventKind) -> bool {
    if matches!(event_kind, PortalEventKind::Move | PortalEventKind::Drag(_)) {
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
    timestamp: Stamp,
) -> Option<bool> {
    if activity::session_pause().is_some()
        || cg::window_display_role(geometry.display) != DisplayRole::Agent
    {
        return None;
    }
    let direct_hover =
        event_kind == PortalEventKind::Move && cg::hit_window_at(at) == Some(geometry.window);
    let (live_geom, occluders) = if direct_hover {
        (geometry, Vec::new())
    } else {
        let (bounds, covered, menu, occluders) = cg::above_with_occluders(geometry.window, at)?;
        if covered || menu {
            return None;
        }
        (rebase_geometry_to_window(geometry, bounds), occluders)
    };
    let change = cg::display_change_state();
    if change.reconfiguring {
        return None;
    }
    let live_bounds = cg::display_bounds(live_geom.display);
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
    let (visit, follow) = activate_portal_locked(
        &EntryParams {
            geometry,
            live_geom,
            at,
            target,
            event_kind,
            timestamp,
            generation: change.generation,
            direct_hover,
        },
        cg,
        occluders,
    )?;
    if ACTIVE_VISIT.load(Ordering::Acquire) != visit {
        return Some(reconcile_preempted_event(cg, event_kind));
    }
    record_hid_user_event(kind, cg, capture);
    if direct_hover {
        spawn_occluder_refresh(visit, live_geom.window, at);
    }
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
    Some(if ACTIVE_VISIT.load(Ordering::Acquire) != visit {
        reconcile_preempted_event(cg, event_kind)
    } else {
        false
    })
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
    direct_hover: bool,
}

fn activate_portal_locked(
    p: &EntryParams,
    cg: &CGEvent,
    occluders: Vec<Rect>,
) -> Option<(u64, Option<PortalStep>)> {
    let mut rt = PORTAL.lock();
    if rt.model.is_active() || rt.retry_exit.is_some() || rt.model.geometry() != Some(p.geometry) {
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
    // The hardware cursor leaves the Viewer as soon as Quartz warps it.
    // Queue the layer change first so AppKit can commit it concurrently.
    let visit = NEXT_VISIT.fetch_add(1, Ordering::Relaxed) + 1;
    portal_cursor::begin_visit(visit, p.at);
    if !real_input::warp_cursor_raw(p.target) {
        portal_cursor::end_visit(visit);
        turn.released(serial, None);
        return None;
    }
    let Some(activated_target) =
        rt.model
            .activate(p.live_geom, p.at, p.timestamp, &users, occluders)
    else {
        portal_cursor::end_visit(visit);
        let _ = real_input::warp_cursor_raw(p.at);
        turn.released(serial, None);
        return None;
    };
    rt.visit = visit;
    rt.serial = Some(serial);
    rt.last_occluder_refresh = (!p.direct_hover).then(Instant::now);
    ACTIVE.store(true, Ordering::Release);
    ACTIVE_DISPLAY.store(p.live_geom.display, Ordering::Release);
    ACTIVE_VISIT.store(visit, Ordering::Release);
    publish_panic_home(true, p.at);
    native::set_portal_mouse_window(Some(p.live_geom.window));
    turn.sync_busy();
    CGEvent::set_location(
        Some(cg),
        CGPoint::new(activated_target.0, activated_target.1),
    );
    tracing::debug!(
        "viewer portal: enter display={} at=({:.1},{:.1}) -> target=({:.1},{:.1})",
        p.live_geom.display,
        p.at.0,
        p.at.1,
        activated_target.0,
        activated_target.1,
    );
    let follow = if matches!(
        p.event_kind,
        PortalEventKind::Down(_) | PortalEventKind::Scroll
    ) {
        Some(rt.model.step(
            PortalInput {
                kind: p.event_kind,
                raw: p.at,
                motion: PortalMotion::Quartz((0.0, 0.0)),
                timestamp: p.timestamp,
                any_button_down: matches!(p.event_kind, PortalEventKind::Down(_)),
            },
            &users,
        ))
    } else {
        None
    };
    Some((visit, follow))
}

fn spawn_occluder_refresh(visit: u64, window: u32, surrogate: Point) {
    let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
        DispatchQueueGlobalPriority::Default,
    ));
    queue.exec_async(move || {
        let result = cg::above_with_occluders(window, surrogate);
        let exited = {
            let mut rt = PORTAL.lock();
            if rt.visit != visit || rt.model.active_window() != Some(window) {
                return;
            }
            rt.last_occluder_refresh = Some(Instant::now());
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
