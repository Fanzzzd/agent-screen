mod element;

use super::{containment_ok, resolve_user_display_target, take_direct_element};
use crate::mac::real_input::{self, Outcome};
use crate::mac::{ax, cg, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::direct_input::{
    EndpointPids, Lift, LiveObservation, TargetExpectation, verify_execution,
};
use agent_screen_model::input_queue::{Direct, DirectAction};
use element::execute_direct_element;
use std::sync::atomic::{AtomicBool, Ordering};

fn observe_direct(
    display: DisplayId,
    area: Rect,
    point: Option<(f64, f64)>,
    to_point: Option<(f64, f64)>,
    target_window: Option<WindowTarget>,
    need_focus: bool,
) -> LiveObservation {
    let me = std::process::id() as i32;
    let (screen_locked, system_prompt, mut secure_input) = crate::mac::activity::live_guards();
    let front_pid = crate::mac::app::frontmost_pid();
    // A focused password field counts as Secure Input for keyboard steps:
    // web password fields don't always turn macOS Secure Input on.
    if need_focus && !secure_input {
        secure_input = front_pid.is_some_and(ax::focused_secure_field);
    }
    let front_self_ui = front_pid == Some(me);
    let front_protected = front_pid.is_some_and(crate::autonomy::is_protected_pid_raw);
    let (hit_pids, hit_protected, hit_self_ui, hit_unverified) = if let Some(target) = target_window
    {
        let on_screen = windows::on_user_display(display)
            .iter()
            .any(|w| w.target == target);
        let pids = on_screen.then_some(EndpointPids::host_only(target.pid));
        (
            pids,
            pids.is_some_and(|p| p.involves(crate::autonomy::is_protected_pid_raw)),
            target.pid == me,
            false,
        )
    } else if let Some(at) = point {
        match cg::user_display_hit_at(at) {
            Some(hit) if hit.owner_known => {
                let (pids, protected) = resolve_user_display_target(at, hit.target);
                (Some(pids), protected, hit.is_self_ui, false)
            }
            Some(_) => (None, front_protected, front_self_ui, true),
            None => (None, false, false, true),
        }
    } else {
        (None, false, false, false)
    };
    let (to_hit_pids, to_hit_protected, to_hit_self_ui, to_hit_unverified) = match to_point {
        Some(at) => match cg::user_display_hit_at(at) {
            Some(hit) if hit.owner_known => {
                let (pids, protected) = resolve_user_display_target(at, hit.target);
                (Some(pids), protected, hit.is_self_ui, false)
            }
            Some(_) => (None, front_protected, front_self_ui, true),
            None => (None, false, false, true),
        },
        None => (None, false, false, false),
    };
    // Require a confirmed AX focused window ID whose geometry belongs to this
    // User Display under the canonical arrangement rule (never guess from
    // window stacking order or pass on a 1-pixel edge overlap). Only queried
    // for keyboard input so pointer/element guards never block on foreground
    // app AX IPC.
    let focused_on_display = if need_focus {
        front_pid
            .and_then(ax::focused_window_id)
            .and_then(cg::window_bounds)
            .is_some_and(|bounds| {
                let others: Vec<Rect> = cg::active_displays()
                    .into_iter()
                    .filter(|&d| d != display)
                    .map(cg::display_bounds)
                    .collect();
                agent_screen_model::arrangement::window_belongs_to_area(&bounds, &area, &others)
            })
    } else {
        false
    };
    LiveObservation {
        area,
        hit_pids,
        hit_protected,
        hit_self_ui,
        hit_unverified,
        to_hit_pids,
        to_hit_protected,
        to_hit_self_ui,
        to_hit_unverified,
        front_pid,
        front_protected,
        front_self_ui,
        focused_on_display,
        screen_locked,
        system_prompt,
        secure_input,
    }
}

/// What lifts the blocks for this loan now: No restrictions is read live,
/// so turning it off stops the next step.
fn lift(user_allowed: bool) -> Lift {
    Lift {
        unrestricted: crate::autonomy::unrestricted(),
        user_allowed,
    }
}

fn direct_containment_ok(
    display: DisplayId,
    area: Rect,
    user_allowed: bool,
    ok: &AtomicBool,
    check: impl FnOnce() -> Option<&'static str>,
) -> bool {
    let check_live = || {
        if !ok.load(Ordering::SeqCst) {
            return Some("the loan was cancelled");
        }
        if !crate::autonomy::user_displays() {
            return Some("access to the user's screens was turned off");
        }
        if cg::display_bounds(display) != area {
            return Some("the display geometry changed");
        }
        None
    };
    containment_ok(display, area, ok, || {
        if let Some(why) = check_live() {
            return Some(why);
        }
        let (locked, prompt, secure) = crate::mac::activity::live_guards();
        if locked {
            return Some("the Mac's screen is locked");
        }
        let lift = lift(user_allowed);
        if prompt && !lift.unrestricted && !lift.user_allowed {
            return Some("a macOS system prompt is on screen");
        }
        if secure && !lift.unrestricted {
            return Some("Secure Input is active");
        }
        if let Some(why) = check() {
            return Some(why);
        }
        // Re-verify cancellation, access toggle, and display geometry after
        // `check()` (which may have performed blocking AX/CG queries).
        check_live()
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "pointer step guard checks display, targets, bounds, and cancellation flags"
)]
fn pointer_step_ok(
    display: DisplayId,
    area: Rect,
    expected_area: Rect,
    point: (f64, f64),
    expect_pids: Option<EndpointPids>,
    expect_window: Option<u32>,
    user_allowed: bool,
    ok: &AtomicBool,
) -> bool {
    direct_containment_ok(display, area, user_allowed, ok, || {
        let live = observe_direct(display, area, Some(point), None, None, false);
        if let Err(why) = verify_execution(
            expected_area,
            TargetExpectation::Pointer { point, expect_pids },
            &live,
            lift(user_allowed),
        ) {
            return Some(why);
        }
        if let Some(wid) = expect_window {
            let matches_window = cg::user_display_hit_at(point)
                .is_some_and(|h| h.owner_known && !h.is_self_ui && h.target.window_id == wid);
            if !matches_window {
                return Some("another window now covers the element");
            }
        }
        None
    })
}

pub(super) fn execute_direct(
    display: DisplayId,
    area: Rect,
    direct: Direct,
    ok: &AtomicBool,
    user_allowed: bool,
) -> Outcome {
    let check = |point: Option<(f64, f64)>| {
        direct_containment_ok(display, area, user_allowed, ok, || {
            point
                .is_some_and(|p| !area.contains(p))
                .then_some("the point is outside its authorized display")
        })
    };
    let keyboard_step_ok = |expected_front: Option<i32>| {
        direct_containment_ok(display, area, user_allowed, ok, || {
            let live = observe_direct(display, area, None, None, None, true);
            verify_execution(
                direct.area,
                TargetExpectation::Keyboard {
                    expect_pid: expected_front,
                },
                &live,
                lift(user_allowed),
            )
            .err()
        }) && !real_input::touched()
    };
    match direct.action {
        DirectAction::Click { at, click, flags } => {
            let live = observe_direct(display, area, Some(at), None, None, false);
            if let Err(why) = verify_execution(
                direct.area,
                TargetExpectation::Pointer {
                    point: at,
                    expect_pids: direct.target_pids,
                },
                &live,
                lift(user_allowed),
            ) {
                return Outcome::Refused(why);
            }
            real_input::direct_click(at, click, objc2_core_graphics::CGEventFlags(flags), || {
                pointer_step_ok(
                    display,
                    area,
                    direct.area,
                    at,
                    direct.target_pids,
                    None,
                    user_allowed,
                    ok,
                )
            })
        }
        DirectAction::Move { at, flags } => {
            let live = observe_direct(display, area, Some(at), None, None, false);
            if let Err(why) = verify_execution(
                direct.area,
                TargetExpectation::Pointer {
                    point: at,
                    expect_pids: direct.target_pids,
                },
                &live,
                lift(user_allowed),
            ) {
                return Outcome::Refused(why);
            }
            real_input::direct_move(at, objc2_core_graphics::CGEventFlags(flags), || {
                pointer_step_ok(
                    display,
                    area,
                    direct.area,
                    at,
                    direct.target_pids,
                    None,
                    user_allowed,
                    ok,
                )
            })
        }
        DirectAction::Drag {
            from,
            to,
            button,
            flags,
        } => {
            let live = observe_direct(display, area, Some(from), Some(to), None, false);
            if let Err(why) = verify_execution(
                direct.area,
                TargetExpectation::Drag {
                    from,
                    to,
                    expect_pids: direct.target_pids,
                    expect_to_pids: direct.to_pids,
                },
                &live,
                lift(user_allowed),
            ) {
                return Outcome::Refused(why);
            }
            let source_pid = direct
                .target_pids
                .map(|p| p.host)
                .or_else(|| live.hit_pids.map(|p| p.host));
            let initial_to_hit = cg::user_display_hit_at(to);
            let initial_to_wid = initial_to_hit
                .as_ref()
                .filter(|h| h.owner_known && !h.is_self_ui)
                .map(|h| h.target.window_id);
            let initial_to_desktop = initial_to_hit.is_none();
            let source_pids = direct.target_pids.or(live.hit_pids);
            let is_safe_abort_point = move |p: (f64, f64)| -> bool {
                // Re-sample the live destination window on every check so a
                // window moving onto `p` during the scan can never pass.
                let live_to_hit = cg::user_display_hit_at(to);
                let live_to_wid = live_to_hit
                    .as_ref()
                    .filter(|h| h.owner_known && !h.is_self_ui)
                    .map(|h| h.target.window_id);
                let to_desktop = initial_to_desktop || live_to_hit.is_none();
                let is_destination_window =
                    |wid: u32| initial_to_wid == Some(wid) || live_to_wid == Some(wid);
                match cg::user_display_hit_at(p) {
                    Some(hit) => {
                        if hit.is_self_ui
                            || !hit.owner_known
                            || is_destination_window(hit.target.window_id)
                        {
                            return false;
                        }
                        let (_, protected) = resolve_user_display_target(p, hit.target);
                        !protected
                    }
                    None => !to_desktop,
                }
            };
            real_input::direct_drag(
                from,
                to,
                button,
                objc2_core_graphics::CGEventFlags(flags),
                source_pid,
                |pt, phase| match phase {
                    real_input::DragPhase::Start => {
                        direct_containment_ok(display, area, user_allowed, ok, || {
                            let live =
                                observe_direct(display, area, Some(from), Some(to), None, false);
                            verify_execution(
                                direct.area,
                                TargetExpectation::Drag {
                                    from,
                                    to,
                                    expect_pids: direct.target_pids,
                                    expect_to_pids: direct.to_pids,
                                },
                                &live,
                                lift(user_allowed),
                            )
                            .err()
                        })
                    }
                    real_input::DragPhase::Step => {
                        direct_containment_ok(display, area, user_allowed, ok, || {
                            let live = observe_direct(display, area, Some(pt), None, None, false);
                            let pid_allowed = live.hit_pids.is_some()
                                && (live.hit_pids == direct.target_pids
                                    || live.hit_pids == direct.to_pids);
                            let step_lift = Lift {
                                unrestricted: crate::autonomy::unrestricted(),
                                user_allowed: user_allowed && pid_allowed,
                            };
                            verify_execution(
                                direct.area,
                                TargetExpectation::Pointer {
                                    point: pt,
                                    expect_pids: if pid_allowed { live.hit_pids } else { None },
                                },
                                &live,
                                step_lift,
                            )
                            .err()
                        })
                    }
                    real_input::DragPhase::Release => {
                        direct_containment_ok(display, area, user_allowed, ok, || {
                            let live = observe_direct(display, area, Some(pt), None, None, false);
                            // At the destination release point, require the
                            // exact approved destination host + hosted pair
                            // (`direct.to_pids`), never accepting a swapped
                            // host sharing the same hosted PID or `target_pids`.
                            let pid_allowed =
                                direct.to_pids.is_some() && live.hit_pids == direct.to_pids;
                            let step_lift = Lift {
                                unrestricted: crate::autonomy::unrestricted(),
                                user_allowed: user_allowed && pid_allowed,
                            };
                            verify_execution(
                                direct.area,
                                TargetExpectation::Pointer {
                                    point: pt,
                                    expect_pids: direct.to_pids,
                                },
                                &live,
                                step_lift,
                            )
                            .err()
                        })
                    }
                },
                || {
                    let Some(src_pid) = source_pid else {
                        return false;
                    };
                    if crate::autonomy::unrestricted() {
                        return true;
                    }
                    let approved_src =
                        user_allowed && source_pids.is_some_and(|p| p.host == src_pid);
                    let src_protected = source_pids.map_or_else(
                        || crate::autonomy::is_protected_pid_raw(src_pid),
                        |p| p.involves(crate::autonomy::is_protected_pid_raw),
                    );
                    approved_src || !src_protected
                },
                |current_at| {
                    let live_area = cg::display_bounds(display);
                    let search_area = if live_area.width > 0.0 && live_area.height > 0.0 {
                        live_area
                    } else {
                        area
                    };
                    if search_area.contains(from) && is_safe_abort_point(from) {
                        return Some(from);
                    }
                    if current_at != to
                        && search_area.contains(current_at)
                        && is_safe_abort_point(current_at)
                    {
                        return Some(current_at);
                    }
                    // Two-pass scan: first look for an empty desktop point (fast
                    // CG-only check), then fall back to the first verified
                    // non-destination unprotected point immediately without
                    // caching a stale candidate across subsequent hit tests.
                    let scan_rect = |rect: Rect| -> Option<(f64, f64)> {
                        if rect.width <= 0.0 || rect.height <= 0.0 {
                            return None;
                        }
                        if !initial_to_desktop && cg::user_display_hit_at(to).is_some() {
                            for row in 0..5 {
                                for col in 0..5 {
                                    let fx = (col as f64 + 0.5) / 5.0;
                                    let fy = (row as f64 + 0.5) / 5.0;
                                    let p = (rect.x + rect.width * fx, rect.y + rect.height * fy);
                                    if p != to
                                        && cg::user_display_hit_at(p).is_none()
                                        && is_safe_abort_point(p)
                                    {
                                        return Some(p);
                                    }
                                }
                            }
                        }
                        for row in 0..5 {
                            for col in 0..5 {
                                let fx = (col as f64 + 0.5) / 5.0;
                                let fy = (row as f64 + 0.5) / 5.0;
                                let p = (rect.x + rect.width * fx, rect.y + rect.height * fy);
                                if p != to && is_safe_abort_point(p) {
                                    return Some(p);
                                }
                            }
                        }
                        None
                    };
                    if let Some(p) = scan_rect(search_area) {
                        return Some(p);
                    }
                    for other in cg::active_displays().into_iter().filter(|&d| d != display) {
                        if let Some(p) = scan_rect(cg::display_bounds(other)) {
                            return Some(p);
                        }
                    }
                    None
                },
                is_safe_abort_point,
            )
        }
        DirectAction::Scroll { at, delta, flags } => {
            let live = observe_direct(display, area, Some(at), None, None, false);
            if let Err(why) = verify_execution(
                direct.area,
                TargetExpectation::Pointer {
                    point: at,
                    expect_pids: direct.target_pids,
                },
                &live,
                lift(user_allowed),
            ) {
                return Outcome::Refused(why);
            }
            real_input::direct_scroll(at, delta, objc2_core_graphics::CGEventFlags(flags), || {
                pointer_step_ok(
                    display,
                    area,
                    direct.area,
                    at,
                    direct.target_pids,
                    None,
                    user_allowed,
                    ok,
                )
            })
        }
        DirectAction::Type { text } => {
            let target_pid = direct.target_pids.map(|p| p.host);
            let live = observe_direct(display, area, None, None, None, true);
            if let Err(why) = verify_execution(
                direct.area,
                TargetExpectation::Keyboard {
                    expect_pid: target_pid,
                },
                &live,
                lift(user_allowed),
            ) {
                return Outcome::Refused(why);
            }
            let verified_front = target_pid.or(live.front_pid);
            real_input::direct_type(&text, || keyboard_step_ok(verified_front))
        }
        DirectAction::Key { chords, .. } => {
            let target_pid = direct.target_pids.map(|p| p.host);
            let live = observe_direct(display, area, None, None, None, true);
            if let Err(why) = verify_execution(
                direct.area,
                TargetExpectation::Keyboard {
                    expect_pid: target_pid,
                },
                &live,
                lift(user_allowed),
            ) {
                return Outcome::Refused(why);
            }
            let verified_front = target_pid.or(live.front_pid);
            real_input::direct_key(&chords, || keyboard_step_ok(verified_front))
        }
        DirectAction::HoldKey {
            chord, duration_ms, ..
        } => {
            let target_pid = direct.target_pids.map(|p| p.host);
            let live = observe_direct(display, area, None, None, None, true);
            if let Err(why) = verify_execution(
                direct.area,
                TargetExpectation::Keyboard {
                    expect_pid: target_pid,
                },
                &live,
                lift(user_allowed),
            ) {
                return Outcome::Refused(why);
            }
            let verified_front = target_pid.or(live.front_pid);
            real_input::direct_hold_key(chord, duration_ms, || keyboard_step_ok(verified_front))
        }
        DirectAction::Element {
            token,
            window,
            action,
            value,
            ..
        } => {
            let Some(elem) = take_direct_element(token) else {
                return Outcome::Refused(
                    "the element reference expired while waiting; call get_window_state again",
                );
            };
            let secure_field = ax::is_secure_field(elem.get());
            let live = observe_direct(display, area, None, None, Some(window), false);
            if let Err(why) = verify_execution(
                direct.area,
                TargetExpectation::Element {
                    expect_pid: window.pid,
                    secure_field,
                },
                &live,
                lift(user_allowed),
            ) {
                return Outcome::Refused(why);
            }
            if !check(None) || real_input::touched() {
                return Outcome::Stopped("the user took the mouse or keyboard back");
            }
            if ax::belongs(elem.get(), window, true) != Some(true) {
                return Outcome::Refused(
                    "the element is no longer in this window; call get_window_state again",
                );
            }
            // Re-verify live guards and cancellation right after blocking AX
            // verification and immediately before mutating UI state.
            let live_now = observe_direct(display, area, None, None, Some(window), false);
            if let Err(why) = verify_execution(
                direct.area,
                TargetExpectation::Element {
                    expect_pid: window.pid,
                    secure_field,
                },
                &live_now,
                lift(user_allowed),
            ) {
                return Outcome::Refused(why);
            }
            if !check(None) || real_input::touched() {
                return Outcome::Stopped("the user took the mouse or keyboard back");
            }
            execute_direct_element(
                display,
                area,
                direct.area,
                window,
                elem.get(),
                &action,
                value.as_deref(),
                secure_field,
                user_allowed,
                ok,
            )
        }
    }
}
