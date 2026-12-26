//! HID event routing, entry activation, and occlusion refresh for the Viewer Pointer Portal.

use super::events::{notify_main_input, portal_event_kind, rebase_geometry_to_window};
use super::motion::{MotionDeltas, read_motion};
use super::{
    ACTIVE, ACTIVE_DISPLAY, ACTIVE_VISIT, NEXT_VISIT, Outcome, PORTAL, PortalRuntime, Return,
    active_display, complete_exit_locked, current_user_displays, finish_exit_after_locks,
    flush_pending_exit, force_exit, is_active, last_exit_point, publish_panic_home,
    schedule_deferred_exit,
};
use crate::mac::{
    activity, cg,
    clock::{Capture, Stamp},
    cursor_guard::with_pointer_layout,
    native, real_input,
    viewer_input::{portal_cursor, portal_focus, portal_tap::HitTest},
};
use agent_screen_model::{
    model::{DisplayRole, Rect},
    viewer_portal::{Point, PortalEventKind, PortalGeometry, PortalInput, PortalStep},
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

#[derive(Clone, Copy)]
struct PointerEvent<'a> {
    cg: &'a CGEvent,
    native: CGEventType,
    kind: PortalEventKind,
    capture: Capture,
    raw: Point,
}

trait PointerIo {
    fn with_users<R>(&self, f: impl FnOnce(&[Rect]) -> R) -> R;
    fn button_down(&self, except: Option<u8>) -> bool;
    fn live(&self) -> Option<Point>;
    fn warp(&self, at: Point) -> Option<Stamp>;
}

struct SystemPointer;

impl PointerIo for SystemPointer {
    fn with_users<R>(&self, f: impl FnOnce(&[Rect]) -> R) -> R {
        with_pointer_layout(|layout| f(layout.users))
    }

    fn button_down(&self, except: Option<u8>) -> bool {
        real_input::button_down_except(except)
    }

    fn live(&self) -> Option<Point> {
        real_input::cursor_location()
    }

    fn warp(&self, at: Point) -> Option<Stamp> {
        let _turn = real_input::lock_turn_for_portal();
        real_input::warp_cursor_raw(at).then(crate::mac::clock::now)
    }
}

impl<'a> PointerEvent<'a> {
    fn begin(
        rt: &mut PortalRuntime,
        native: CGEventType,
        cg: &'a CGEvent,
        capture: Capture,
    ) -> Option<Self> {
        let kind = portal_event_kind(native, cg)?;
        if matches!(kind, PortalEventKind::Down(_))
            && rt
                .model
                .window_press()
                .is_some_and(|press| press.released(&rt.model))
        {
            rt.end_window_tracking(true);
        }
        let loc = CGEvent::location(Some(cg));
        Some(Self {
            cg,
            native,
            kind,
            capture,
            raw: (loc.x, loc.y),
        })
    }

    fn entered(self, rt: &mut PortalRuntime, target: Point, completed: Stamp) {
        rt.model
            .note_entry_warp(completed, super::motion::entry_motion(self.cg));
        rt.deltas = MotionDeltas::new(target);
        rt.deltas.write(self.cg, self.kind, target);
    }

    fn timestamp(self) -> Stamp {
        self.capture.decoded.unwrap_or(Stamp(Duration::ZERO))
    }

    fn record(self) {
        match self.kind {
            PortalEventKind::Down(button) | PortalEventKind::Up(button) => {
                real_input::user_event_at(
                    self.native,
                    i64::from(button),
                    self.capture.decoded.ok(),
                );
            }
            PortalEventKind::Move | PortalEventKind::Drag(_) | PortalEventKind::Scroll => {
                real_input::note_user_input();
            }
        }
    }

    fn step(self, rt: &mut PortalRuntime, discarded: bool, io: &impl PointerIo) -> PortalStep {
        let Self { cg, kind, raw, .. } = self;
        let active = rt.model.is_active();
        if !active
            && !rt
                .model
                .geometry()
                .is_some_and(|g| g.active_entry().contains(raw))
        {
            return PortalStep::PassThrough;
        }
        let was_held = rt.model.has_buttons_held();
        let input = PortalInput {
            kind,
            raw,
            motion: read_motion(kind, cg, active),
            timestamp: self.timestamp(),
            any_button_down: match kind {
                PortalEventKind::Down(button) if !active => io.button_down(Some(button)),
                PortalEventKind::Move | PortalEventKind::Scroll if !active || was_held => {
                    io.button_down(None)
                }
                _ => false,
            },
        };
        if discarded && active {
            return io.with_users(|users| rt.model.step_discarded(input, users));
        }
        // Drop the cursor guard's layout lock before taking the input turn.
        let delivery = if active {
            io.with_users(|users| rt.model.prepare(input, users))
        } else {
            rt.model.prepare(input, &[])
        };
        let step = delivery.deliver(|| io.live(), |at| io.warp(at));
        match step {
            PortalStep::Route { target, held, .. } => {
                rt.deltas.write(cg, kind, target);
                if held != was_held {
                    rt.deltas = MotionDeltas::new(target);
                }
            }
            PortalStep::Hold { target } => {
                // WindowServer still tracks the hardware point if the tap drops a drag.
                CGEvent::set_type(Some(cg), CGEventType::MouseMoved);
                rt.deltas.write(cg, PortalEventKind::Move, target);
            }
            PortalStep::DeliverThenExit { target, .. } => {
                CGEvent::set_location(Some(cg), CGPoint::new(target.0, target.1));
            }
            PortalStep::PassThrough | PortalStep::ProbeEntry { .. } | PortalStep::Exit { .. } => {}
        }
        step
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
    real_input::note_user_activity();
    if super::reconcile_after_panic() {
        return Some(true);
    }
    let mut rt = PORTAL.lock();
    let event = PointerEvent::begin(&mut rt, kind, cg, capture)?;
    let event_kind = event.kind;
    let rejected = super::desktop::rejected_tail(event_kind);
    let routed = route_event(rt, event, probe, rejected);
    if matches!(event_kind, PortalEventKind::Down(_)) && !is_active() {
        portal_focus::revoke_activation(None);
    }
    if rejected {
        if routed.is_none() {
            event.record();
        }
        return Some(true);
    }
    routed
}

fn route_event(
    mut rt: parking_lot::MutexGuard<'_, PortalRuntime>,
    mut event: PointerEvent<'_>,
    probe: &mut HitTest,
    discarded: bool,
) -> Option<bool> {
    let PointerEvent { cg, kind, .. } = event;

    if rt.pointer.deferred().is_some() {
        let visit = rt.visit;
        drop(rt);
        if let Some(exit_to) = flush_pending_exit(visit)
            && !with_pointer_layout(|layout| layout.users.iter().any(|r| r.contains(event.raw)))
        {
            event.raw = exit_to;
            CGEvent::set_location(Some(cg), CGPoint::new(exit_to.0, exit_to.1));
        }
        rt = PORTAL.lock();
    }
    if (matches!(kind, PortalEventKind::Down(_))
        || (kind == PortalEventKind::Scroll
            && rt
                .last_occluder_refresh
                .is_none_or(|t| t.elapsed() >= OCCLUDER_REFRESH)))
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
        if kind == PortalEventKind::Scroll && rt.last_occluder_refresh.take().is_some() {
            spawn_occluder_refresh(visit, window, at, None);
        }
    }
    if let Some((exited, swallow)) = recover_retry_on_hid_locked(&mut rt, cg, event.raw) {
        drop(rt);
        if let Some(target) = exited {
            finish_exit_after_locks(target, None);
        }
        return Some(swallow);
    }
    let step = event.step(&mut rt, discarded, &SystemPointer);
    rt.track_window(kind, &step);
    match step {
        PortalStep::PassThrough => None,
        PortalStep::ProbeEntry { geometry, at } => {
            drop(rt);
            try_enter_and_route(event, geometry, at, probe)
        }
        PortalStep::Route {
            target,
            surrogate,
            held,
        } => {
            if discarded {
                publish_panic_home(true, surrogate);
                portal_cursor::show_at_visit(rt.visit, surrogate, None);
                event.record();
                return Some(true);
            }
            Some(deliver_route(rt, event, target, surrogate, held))
        }
        PortalStep::Hold { .. } => {
            if discarded {
                return Some(true);
            }
            let visit = rt.visit;
            drop(rt);
            Some(swallow_if_preempted(visit, cg, PortalEventKind::Move))
        }
        PortalStep::Exit { to, rewrite } => {
            let mut turn = real_input::lock_turn_for_portal();
            let cause = if rewrite { Return::Exit } else { Return::Home };
            let (final_to, retry) = complete_exit_locked(&mut rt, &mut turn, to, cause, "boundary");
            if rewrite {
                CGEvent::set_location(Some(cg), CGPoint::new(final_to.0, final_to.1));
            }
            drop(turn);
            drop(rt);
            finish_exit_after_locks(final_to, retry);
            Some(false)
        }
        PortalStep::DeliverThenExit { exit_to, .. } => {
            rt.pointer
                .defer(&mut real_input::lock_turn_for_portal(), exit_to);
            publish_panic_home(true, exit_to);
            let visit = rt.visit;
            if !discarded && let Some(g) = rt.model.geometry() {
                rt.report(g.display, false, false, None);
            }
            drop(rt);
            event.record();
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
    let retry = rt.pointer.retry()?;
    let users = current_user_displays();
    let on_user = users.iter().any(|r| r.contains(raw));
    let desired = if on_user { raw } else { retry.target };
    let target = agent_screen_model::pointer_turn::visible(desired, &users).unwrap_or(desired);
    let mut turn = real_input::lock_turn_for_portal();
    let cause = if on_user { Return::Home } else { Return::Input };
    if rt
        .pointer
        .finish(&mut turn, target, cause, real_input::warp_cursor_raw)
        == Outcome::Returned
    {
        publish_panic_home(false, target);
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
                complete_exit_locked(&mut rt, &mut turn, to, Return::Exit, "input_occluded");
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

fn deliver_route(
    mut rt: parking_lot::MutexGuard<'_, PortalRuntime>,
    event: PointerEvent<'_>,
    target: Point,
    surrogate: Point,
    held: bool,
) -> bool {
    let PointerEvent { cg, kind, .. } = event;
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
    publish_panic_home(true, surrogate);
    let hover = (kind == PortalEventKind::Move && !held).then_some(target);
    portal_cursor::show_at_visit(visit, surrogate, hover);
    drop(rt);

    if ACTIVE_VISIT.load(Ordering::Acquire) != visit {
        return reconcile_preempted_event(cg, kind);
    }
    event.record();
    if let Some(display) = report_display
        && !report_route(visit, display, kind, target, held)
    {
        return true;
    }
    if let Some(window) = scan_window {
        spawn_occluder_refresh(visit, window, surrogate, None);
    }
    swallow_if_preempted(visit, cg, kind)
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
    event: PointerEvent<'_>,
    geometry: PortalGeometry,
    at: Point,
    probe: &mut HitTest,
) -> Option<bool> {
    let PointerEvent { cg, kind, .. } = event;
    if activity::session_pause().is_some()
        || cg::window_display_role(geometry.display) != DisplayRole::Agent
    {
        return None;
    }
    let live_geom =
        if kind == PortalEventKind::Move && cg::hit_window_at(at) == Some(geometry.window) {
            geometry
        } else {
            let bounds = probe.unobstructed(geometry.window, at)?;
            rebase_geometry_to_window(geometry, bounds)
        };
    let change = cg::display_change_state();
    if change.reconfiguring {
        return None;
    }
    let live_geom = live_geom.with_display_bounds(cg::display_bounds(live_geom.display));
    if !live_geom.can_enter() || !live_geom.active_entry().contains(at) {
        return None;
    }
    let (visit, target) =
        activate_portal_locked(event, geometry, live_geom, at, change.generation)?;
    if ACTIVE_VISIT.load(Ordering::Acquire) != visit {
        return Some(reconcile_preempted_event(cg, kind));
    }
    event.record();
    spawn_occluder_refresh(visit, live_geom.window, at, probe.take());
    if !report_route(
        visit,
        live_geom.display,
        kind,
        target,
        matches!(kind, PortalEventKind::Down(_)),
    ) {
        return Some(true);
    }
    Some(swallow_if_preempted(visit, cg, kind))
}

fn activate_portal_locked(
    event: PointerEvent<'_>,
    geometry: PortalGeometry,
    live_geom: PortalGeometry,
    at: Point,
    generation: u64,
) -> Option<(u64, Point)> {
    let timestamp = event.timestamp();
    let mut rt = PORTAL.lock();
    if super::SHUTTING_DOWN.load(Ordering::Acquire)
        || rt.model.is_active()
        || rt.pointer != super::Pointer::Idle
        || rt.model.geometry() != Some(geometry)
    {
        return None;
    }
    let mut turn = real_input::lock_turn_for_portal();
    let (serial, target) = with_pointer_layout(|layout| {
        if generation != layout.generation || layout.users.is_empty() {
            return None;
        }
        let serial = turn.enter_portal(live_geom.display_bounds, at, timestamp, layout)?;
        if live_geom != geometry {
            let _ = rt.model.set_geometry(Some(live_geom), layout.users);
        }
        let target = rt.model.activate(
            live_geom,
            event.kind,
            at,
            timestamp,
            layout.users,
            Vec::new(),
        );
        if let Some(target) = target
            && turn.can_warp(
                serial,
                live_geom.display_bounds,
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
        at,
        (event.kind == PortalEventKind::Move).then_some(target),
    );
    if !real_input::warp_cursor_raw(target) {
        portal_cursor::end_visit(visit);
        rt.model.force_exit(&[]);
        turn.released(serial, None);
        return None;
    }
    event.entered(&mut rt, target, crate::mac::clock::now());
    rt.visit = visit;
    rt.pointer = super::Pointer::Active(serial);
    rt.last_occluder_refresh = None;
    ACTIVE.store(true, Ordering::Release);
    ACTIVE_DISPLAY.store(live_geom.display, Ordering::Release);
    ACTIVE_VISIT.store(visit, Ordering::Release);
    publish_panic_home(true, at);
    native::set_portal_mouse_window(Some(live_geom.window));
    turn.sync_busy();
    tracing::debug!(
        "viewer portal: enter display={} at=({:.1},{:.1}) -> target=({:.1},{:.1})",
        live_geom.display,
        at.0,
        at.1,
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
                    &mut rt,
                    &mut turn,
                    to,
                    Return::Exit,
                    "occluded",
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
