//! Executing approved Input Loans with the user's pointer (ADR 0013).
//!
//! Runs off the UI thread after `Shell::drive_queue` hands out a `Plan`,
//! re-checking display bounds, window geometry, and containment before every
//! real input event.

use crate::input_queue::{Click, Direct, DirectAction, Drag, MenuItem, Plan};
use crate::mac::real_input::{self, Outcome};
use crate::mac::{app_turn, armed_hold, ax, cg, input, screenshot, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::app_turn::What;
use agent_screen_model::direct_input::{
    EndpointPids, Lift, LiveObservation, TargetExpectation, verify_execution,
};
use agent_screen_model::open_menu::AIM_GONE;
use agent_screen_model::{real_click, real_drag};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

static DIRECT_ELEMENTS: Mutex<BTreeMap<u64, ax::Sendable>> = Mutex::new(BTreeMap::new());
static NEXT_DIRECT_ELEMENT: AtomicU64 = AtomicU64::new(1);

/// Stash an AX element so an OS-free `DirectAction::Element` plan can carry
/// its numeric token through `InputQueue` without linking macOS AX types.
pub fn stash_direct_element(element: ax::Element) -> u64 {
    let token = NEXT_DIRECT_ELEMENT.fetch_add(1, Ordering::Relaxed);
    let mut map = DIRECT_ELEMENTS.lock().unwrap_or_else(|e| e.into_inner());
    map.insert(token, ax::Sendable(element));
    token
}

/// Drop a stashed AX element when its queued request is retired or fails to
/// enqueue.
pub fn release_direct_element(token: u64) {
    DIRECT_ELEMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&token);
}

fn take_direct_element(token: u64) -> Option<ax::Sendable> {
    DIRECT_ELEMENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&token)
}

/// Resolve both process IDs (window host + optional hosted remote view panel)
/// and raw protection status for an on-screen `host` window at `at`. Keeping
/// both PIDs distinct ensures a matching hosted service PID can never authorize
/// a swapped host process (or vice versa).
pub(crate) fn resolve_user_display_target(
    at: (f64, f64),
    host: WindowTarget,
) -> (EndpointPids, bool) {
    let remote = input::remote_panel_pid_at(at, host);
    let pids = EndpointPids::new(host.pid, remote);
    let protected = pids.involves(crate::autonomy::is_protected_pid_raw);
    (pids, protected)
}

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

/// Whether the next step of a loan may post: the loan stands, the display
/// keeps its geometry, the screen is unlocked and awake with this session
/// on the console (`activity::session_pause`), and `check` passes. Every
/// click, menu item, drag step and direct action reads it right before it
/// posts, on an Agent Display and a User Display alike.
fn containment_ok(
    display: DisplayId,
    area: Rect,
    ok: &AtomicBool,
    check: impl FnOnce() -> Option<&'static str>,
) -> bool {
    let why = if !ok.load(Ordering::SeqCst) {
        Some("the loan was cancelled")
    } else if cg::display_bounds(display) != area {
        Some("the display geometry changed")
    } else if let Some(why) = crate::mac::activity::session_pause() {
        Some(why)
    } else {
        check()
    };
    if let Some(why) = why {
        log::debug!("input queue containment: {why}");
    }
    why.is_none()
}

/// The App Turns a loan needs before it runs (ADR 0030): its window's
/// process, and a drag's drop window's process too. Taken before the
/// user's mouse is detached in YOLO, so a busy app never holds the mouse.
/// The wait ends at once when the user touches their mouse or keyboard
/// (in YOLO, when the armed hold holds their press), or the grant ends,
/// and lasts `WAIT_MS` in all for both processes.
pub fn take_turns(
    display: DisplayId,
    plan: &Plan,
    ok: &AtomicBool,
) -> Result<Vec<app_turn::Held>, Outcome> {
    let (pid, drop) = match plan {
        Plan::Click(click) => (click.target.pid, None),
        Plan::MenuItem(item) => (item.target.pid, None),
        Plan::Drag(drag) => (
            drag.target.pid,
            (drag.drop.pid != drag.target.pid).then_some(drag.drop.pid),
        ),
        // On a User Display, no Agent Display sends background input.
        Plan::Direct(_) => return Ok(Vec::new()),
    };
    let since = std::time::Instant::now();
    // YOLO's armed hold is on for the whole grant: its held press is no
    // touch, and a loan must not start behind one.
    let _wait = armed_hold::turn_wait();
    let go = || ok.load(Ordering::SeqCst) && !real_input::touched() && !armed_hold::holding();
    let take = |pid: i32, busy: &'static str| {
        app_turn::hold_while(pid, display, What::Loan, since, go).map_err(|stop| match stop {
            app_turn::Stop::Busy(_) => Outcome::Refused(busy),
            app_turn::Stop::Cancelled => Outcome::Refused("the loan was cancelled"),
        })
    };
    let mut held = vec![take(pid, BUSY)?];
    if let Some(drop) = drop {
        held.push(take(drop, DROP_BUSY)?);
    }
    Ok(held)
}

/// A loan refused because background input kept its process's turn.
const BUSY: &str = "another Agent Session kept sending input to this app; nothing was sent";
const DROP_BUSY: &str =
    "another Agent Session kept sending input to the drop window's app; nothing was sent";

/// Run an approved loan. `user_allowed`: the user allowed this very
/// request on its card (`Request::approved` of an `each` request), which
/// lifts the Protected App and macOS prompt blocks for a direct action on
/// a User Display (ADR 0032).
pub fn execute(display: DisplayId, plan: Plan, ok: &AtomicBool, user_allowed: bool) -> Outcome {
    if !user_allowed
        && !matches!(plan, Plan::Direct(_))
        && plan.involves_pid(crate::autonomy::protected_pid)
    {
        return Outcome::Refused("a target app is protected and requires per-request approval");
    }
    let area = cg::display_bounds(display);
    match plan {
        Plan::Click(click) => execute_click(display, area, click, ok, user_allowed),
        Plan::MenuItem(item) => execute_menu_item(display, area, item, ok, user_allowed),
        Plan::Drag(drag) => execute_drag(display, area, drag, ok, user_allowed),
        Plan::Direct(direct) => execute_direct(display, area, direct, ok, user_allowed),
    }
}

#[allow(clippy::too_many_arguments)]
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

fn execute_direct(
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

#[allow(clippy::too_many_arguments)]
fn execute_direct_element(
    display: DisplayId,
    area: Rect,
    expected_area: Rect,
    window: WindowTarget,
    element: &ax::Element,
    action: &str,
    value: Option<&str>,
    secure_field: bool,
    user_allowed: bool,
    ok: &AtomicBool,
) -> Outcome {
    let reverify_ax = || {
        !real_input::touched()
            && direct_containment_ok(display, area, user_allowed, ok, || {
                let live = observe_direct(display, area, None, None, Some(window), false);
                verify_execution(
                    expected_area,
                    TargetExpectation::Element {
                        expect_pid: window.pid,
                        secure_field,
                    },
                    &live,
                    lift(user_allowed),
                )
                .err()
            })
            && !real_input::touched()
            && ok.load(Ordering::SeqCst)
            && crate::autonomy::user_displays()
    };
    let aborted = || {
        if real_input::touched() {
            Outcome::Stopped("the user took the mouse or keyboard back")
        } else {
            Outcome::Stopped("the approval ended or target changed before the element action")
        }
    };
    match action {
        "scroll_into_view" => match ax::try_action_if(element, "AXScrollToVisible", reverify_ax) {
            None => aborted(),
            Some(true) => Outcome::Done,
            Some(false) => Outcome::Refused("the element cannot scroll into view"),
        },
        "focus" => match ax::set_attribute_if(
            element,
            "AXFocused",
            objc2_core_foundation::CFBoolean::new(true),
            reverify_ax,
        ) {
            None => aborted(),
            Some(true) => Outcome::Done,
            Some(false) => Outcome::Refused("the element cannot take focus"),
        },
        "increment" | "decrement" => {
            let ax_name = if action == "increment" {
                "AXIncrement"
            } else {
                "AXDecrement"
            };
            match ax::perform_if(element, ax_name, reverify_ax) {
                None => aborted(),
                Some(true) => Outcome::Done,
                Some(false) => Outcome::Refused("Accessibility did not confirm the element action"),
            }
        }
        "insert_text" => {
            let Some(text) = value else {
                return Outcome::Refused("value is required for insert_text");
            };
            if !ax::settable(element, "AXSelectedText") {
                return Outcome::Refused(
                    "the element takes no inserted text; click it and use computer type instead",
                );
            }
            match ax::set_attribute_if(
                element,
                "AXSelectedText",
                &objc2_core_foundation::CFString::from_str(text),
                reverify_ax,
            ) {
                None => aborted(),
                Some(true) => Outcome::Done,
                Some(false) => Outcome::Refused(
                    "the element takes no inserted text; click it and use computer type instead",
                ),
            }
        }
        "set_value" => {
            let Some(text) = value else {
                return Outcome::Refused("value is required for set_value");
            };
            if !ax::settable(element, "AXValue") {
                return Outcome::Refused(
                    "the element rejected set_value; click it and use computer type instead",
                );
            }
            match ax::set_attribute_if(
                element,
                "AXValue",
                &objc2_core_foundation::CFString::from_str(text),
                reverify_ax,
            ) {
                None => aborted(),
                Some(true) => Outcome::Done,
                Some(false) => Outcome::Refused(
                    "the element rejected set_value; click it and use computer type instead",
                ),
            }
        }
        "press" | "show_menu" => {
            let ax_name = if action == "press" {
                "AXPress"
            } else {
                "AXShowMenu"
            };
            match ax::try_action_if(element, ax_name, reverify_ax) {
                None => return aborted(),
                Some(true) => return Outcome::Done,
                Some(false) => {}
            }
            // Recompute the element's live frame at execution time rather than
            // clicking a stale enqueue-time coordinate, and verify the exact
            // target window is topmost under the point both now and right
            // before pressing.
            let Some(at) = ax::frame(element)
                .map(|f| f.mid())
                .filter(|p| area.contains(*p))
            else {
                return Outcome::Refused(
                    "Accessibility did not handle the action and the element has no clickable frame on this screen",
                );
            };
            let Some(hit) = cg::user_display_hit_at(at) else {
                return Outcome::Refused("the target window is no longer under the element");
            };
            if hit.is_self_ui {
                return Outcome::Refused("cannot send direct input to Agent Screen's own window");
            }
            if !hit.owner_known
                || hit.target.window_id != window.window_id
                || hit.target.pid != window.pid
            {
                return Outcome::Refused("another window now covers the element");
            }
            let live = observe_direct(display, area, Some(at), None, None, false);
            if let Err(why) = verify_execution(
                expected_area,
                TargetExpectation::Pointer {
                    point: at,
                    expect_pids: Some(EndpointPids::host_only(window.pid)),
                },
                &live,
                lift(user_allowed),
            ) {
                return Outcome::Refused(why);
            }
            let button = if action == "show_menu" {
                real_click::Button::Right
            } else {
                real_click::Button::Left
            };
            let click = real_click::Click::new(button, 1).expect("single click");
            real_input::direct_click(at, click, objc2_core_graphics::CGEventFlags(0), || {
                pointer_step_ok(
                    display,
                    area,
                    expected_area,
                    at,
                    Some(EndpointPids::host_only(window.pid)),
                    Some(window.window_id),
                    user_allowed,
                    ok,
                )
            })
        }
        _ => Outcome::Refused("unsupported element action"),
    }
}

const OWN_UI: &str = "cannot send input to Agent Screen's own window";

/// Whether one of Agent Screen's own windows, such as Settings or the Help
/// Card, is on top at `at`. The scene a real click checks leaves them out,
/// so a press or release there is refused here, in every mode, Unrestricted
/// too: an agent never answers Agent Screen's own controls.
/// A drag image floating over one of them doesn't hide it.
fn own_ui_at(at: (f64, f64)) -> bool {
    cg::own_ui_at(at)
}

fn execute_click(
    display: DisplayId,
    area: Rect,
    click: Click,
    ok: &AtomicBool,
    user_allowed: bool,
) -> Outcome {
    // A click aimed at a pop-up goes only onto it: the pop-up may have
    // closed while the request waited, and the window that hosts it is
    // still there (#348).
    if !input::aimed_press_reaches(click.aim, click.at) {
        return Outcome::Refused(AIM_GONE);
    }
    let Some(window) = windows::on_display(display)
        .into_iter()
        .find(|w| w.target == click.target)
    else {
        return Outcome::Refused("the window is no longer on the display");
    };
    let frame = window.bounds.offset(area.x, area.y);
    let hit_frame = click.menu.map_or(frame, |(_, mf)| mf);
    if let Some((menu_target, menu_frame)) = click.menu
        && cg::window_bounds(menu_target.window_id) != Some(menu_frame)
    {
        return Outcome::Refused("the menu closed before the click");
    }
    if area != click.area
        || frame != click.frame
        || !real_click::contained(click.at, area, hit_frame)
    {
        return Outcome::Refused("the click is outside its authorized window or display");
    }
    // Before the window comes forward, which can redraw it: the point must
    // still show what the agent aimed at. Read only when the request named an
    // element, and within 300 ms: the user's pointer waits.
    let element_kept = |when: &str| {
        if click.element.is_none() {
            return true;
        }
        let (element, _) = ax::target_at(click.ax_pid, click.at, Duration::from_millis(300), false);
        let same = real_click::same_element(click.element.as_deref(), element.as_ref());
        if !same {
            log::info!(
                "input queue: the element at the click changed {when}: {:?} -> {element:?}",
                click.element
            );
        }
        same
    };
    if !element_kept("while the request waited") {
        return Outcome::Refused(real_click::CONTENT_CHANGED);
    }
    match screenshot::samples(display, click.region) {
        Ok(now) if real_click::looks_same(&click.look, &now) => {}
        Ok(now) => {
            // Diagnostics tell a false refusal from a real change by how much
            // changed.
            let (changed, all) = real_click::changed_samples(&click.look, &now).unwrap_or((0, 0));
            log::info!(
                "input queue: the region {:?} at the click changed: {changed} of {all} samples ({:.1}%, the limit is {}%)",
                click.region,
                changed as f64 * 100.0 / all.max(1) as f64,
                real_click::LOOK_PERCENT
            );
            return Outcome::Refused(real_click::CONTENT_CHANGED);
        }
        Err(why) => {
            log::info!("input queue: no picture before the click: {why}");
            return Outcome::Refused(
                "what is under the point could not be captured before the click",
            );
        }
    }
    let menu_target = click.menu.map(|(m, _)| m);
    let menu_frame = click.menu.map(|(_, mf)| mf);
    // A press the user allowed reaches only the apps of the request.
    let click_protected = move |pid: i32| {
        let approved = user_allowed
            && (pid == click.target.pid
                || (click.ax_pid > 0 && pid == click.ax_pid)
                || menu_target.is_some_and(|mt| pid == mt.pid));
        pid > 0 && !approved && crate::autonomy::protected_pid(pid)
    };
    real_input::click_at(
        click.target,
        click.at,
        click.click,
        objc2_core_graphics::CGEventFlags(click.flags),
        |at| {
            // As for a drag: a moved or covered window must not get the click.
            containment_ok(display, area, ok, || {
                if !area.contains(at) {
                    Some("the display geometry changed")
                } else if cg::window_bounds(click.target.window_id) != Some(frame) {
                    Some("the window geometry changed")
                } else if let Some((mt, mf)) = menu_target.zip(menu_frame)
                    && cg::window_bounds(mt.window_id) != Some(mf)
                {
                    Some("the menu closed or moved")
                } else if !input::aimed_press_reaches(click.aim, at) {
                    Some(AIM_GONE)
                } else if own_ui_at(at) {
                    Some(OWN_UI)
                } else {
                    match input::real_click_hit_pid(at, click.target, menu_target) {
                        None => Some("the window was covered or left the screen"),
                        Some(live_pid) => {
                            let expected_pid = menu_target.map_or(click.ax_pid, |mt| {
                                if click.ax_pid > 0 {
                                    click.ax_pid
                                } else {
                                    mt.pid
                                }
                            });
                            let approved_click_pid = |pid: i32| {
                                user_allowed
                                    && (pid == click.target.pid
                                        || (click.ax_pid > 0 && pid == click.ax_pid)
                                        || menu_target.is_some_and(|mt| pid == mt.pid))
                            };
                            let unapproved_protected = |pid: i32| {
                                pid > 0
                                    && !approved_click_pid(pid)
                                    && crate::autonomy::protected_pid(pid)
                            };
                            if expected_pid > 0
                                && live_pid != expected_pid
                                && live_pid != click.target.pid
                            {
                                Some("the hosted view under the click changed")
                            } else if unapproved_protected(live_pid)
                                || (live_pid != click.target.pid
                                    && unapproved_protected(click.target.pid))
                                || menu_target.is_some_and(|mt| {
                                    mt.pid != live_pid
                                        && mt.pid != click.target.pid
                                        && unapproved_protected(mt.pid)
                                })
                            {
                                Some("a protected app is under the click")
                            } else {
                                None
                            }
                        }
                    }
                }
            })
        },
        || element_kept("as its window came forward"),
        |current_at| {
            find_safe_release(
                display,
                area,
                (click.target, menu_target.unwrap_or(click.target)),
                (click.at, click.at),
                &click_protected,
                current_at,
            )
        },
        || !click_protected(click.target.pid),
    )
}

fn execute_menu_item(
    display: DisplayId,
    area: Rect,
    item: MenuItem,
    ok: &AtomicBool,
    user_allowed: bool,
) -> Outcome {
    if area != item.area
        || !windows::on_display(display)
            .iter()
            .any(|w| w.target == item.target)
    {
        return Outcome::Refused("the window is no longer on its Agent Display");
    }
    // A press the user allowed reaches only the request's app.
    let protected = move |pid: i32| {
        pid > 0 && !(user_allowed && pid == item.target.pid) && crate::autonomy::protected_pid(pid)
    };
    real_input::pick_menu_item(
        item.target,
        area,
        &item.path,
        |at| {
            containment_ok(display, area, ok, || {
                if !area.contains(at) {
                    Some("the display geometry changed")
                } else if protected(item.target.pid) {
                    Some("the app is protected and requires per-request approval")
                } else if own_ui_at(at) {
                    Some(OWN_UI)
                } else if cg::user_display_hit_at(at).is_some_and(|hit| {
                    hit.target.pid != item.target.pid && protected(hit.target.pid)
                }) {
                    Some("a protected app is under the click")
                } else {
                    None
                }
            })
        },
        // The release goes off the app's windows and menus, which the
        // closed menu no longer covers, and never onto a protected app or
        // Agent Screen's own window.
        |current_at| {
            let nowhere = WindowTarget {
                pid: 0,
                window_id: 0,
            };
            find_safe_release(
                display,
                area,
                (nowhere, item.target),
                (current_at, current_at),
                &protected,
                current_at,
            )
        },
        || !protected(item.target.pid),
    )
}

fn execute_drag(
    display: DisplayId,
    area: Rect,
    plan: Drag,
    ok: &AtomicBool,
    user_allowed: bool,
) -> Outcome {
    // As for a click: a drag aimed at a pop-up presses only that pop-up.
    if !input::aimed_press_reaches(plan.aim, plan.from) {
        return Outcome::Refused(AIM_GONE);
    }
    // A drag may go from one window of its display to another (ADR 0013,
    // "Drags between windows").
    let on_display = windows::on_display(display);
    let frame_of = |target: WindowTarget| {
        on_display
            .iter()
            .find(|w| w.target == target)
            .map(|w| w.bounds.offset(area.x, area.y))
    };
    let Some(frame) = frame_of(plan.target) else {
        return Outcome::Refused("the window is no longer on the display");
    };
    let Some(drop_frame) = frame_of(plan.drop) else {
        return Outcome::Refused("the drop window is no longer on the display");
    };
    if area != plan.area
        || frame != plan.frame
        || !frame.contains(plan.from)
        || ![plan.from, plan.to].iter().all(|p| area.contains(*p))
    {
        return Outcome::Refused("the drag is outside its authorized window or display");
    }
    if drop_frame != plan.drop_frame
        || cg::window_bounds(plan.drop.window_id) != Some(plan.drop_frame)
        || !drop_frame.contains(plan.to)
    {
        return Outcome::Refused(
            "the drop window moved or changed size, so the drag would end elsewhere",
        );
    }
    let path = real_drag::Path {
        area,
        from: plan.from,
        to: plan.to,
        source: plan.target,
        drop: plan.drop,
    };
    let windows: Vec<WindowTarget> = on_display.iter().map(|w| w.target).collect();
    let sight = input::DragSight;
    // Explicit user Allow only authorizes the exact PIDs in the approved plan
    // (`target`, `drop`, `from_pid`, `to_pid`): a replacement Protected App
    // appearing under the same host geometry still refuses live.
    let approved_drag_pid = move |pid: i32| {
        user_allowed
            && (pid == plan.target.pid
                || pid == plan.drop.pid
                || (plan.from_pid > 0 && pid == plan.from_pid)
                || (plan.to_pid > 0 && pid == plan.to_pid))
    };
    let unapproved_protected =
        move |pid: i32| pid > 0 && !approved_drag_pid(pid) && crate::autonomy::protected_pid(pid);
    real_input::drag(
        plan.target,
        plan.drop,
        drop_frame,
        plan.from,
        plan.to,
        objc2_core_graphics::CGEventFlags(plan.flags),
        |at| {
            // Recheck geometry and the window under the point before every
            // event. A moved or covered window must not receive input at its
            // old coordinates. One read of the on-screen windows gives both
            // frames and what lies under every point the check looks at.
            let scene = sight.look(plan.target, plan.drop, area);
            containment_ok(display, area, ok, || {
                if at == plan.from && !input::aimed_press_reaches(plan.aim, at) {
                    Some(AIM_GONE)
                } else if own_ui_at(at)
                    || (at == plan.from && plan.to != plan.from && own_ui_at(plan.to))
                {
                    Some(OWN_UI)
                } else if scene.frame(plan.target.window_id) != Some(frame) {
                    Some("the window geometry changed")
                } else if scene.frame(plan.drop.window_id) != Some(drop_frame) {
                    Some("the drop window's geometry changed")
                } else {
                    let under = |p| scene.under(p);
                    let protected_under = |p| {
                        scene.raw_hit_pids(p).is_some_and(|(tp, hp)| {
                            unapproved_protected(tp) || (hp != tp && unapproved_protected(hp))
                        })
                    };
                    if unapproved_protected(plan.target.pid)
                        || (plan.drop.pid != plan.target.pid && unapproved_protected(plan.drop.pid))
                        || (plan.from_pid > 0
                            && plan.from_pid != plan.target.pid
                            && unapproved_protected(plan.from_pid))
                        || (plan.to_pid > 0
                            && plan.to_pid != plan.drop.pid
                            && unapproved_protected(plan.to_pid))
                    {
                        Some("a drag target app is protected and requires per-request approval")
                    } else if protected_under(at)
                        || (at == plan.from && plan.to != plan.from && protected_under(plan.to))
                    {
                        Some("a protected app lies under the drag path")
                    } else {
                        real_drag::refusal(&path, at, under(at), &windows).or_else(|| {
                            // At the press, the end must lie uncovered too: the
                            // source coming forward may cover it.
                            (at == plan.from && plan.to != plan.from)
                                .then(|| {
                                    real_drag::refusal(&path, plan.to, under(plan.to), &windows)
                                })
                                .flatten()
                        })
                    }
                }
            })
        },
        || {
            !unapproved_protected(plan.target.pid)
                && (plan.from_pid <= 0 || !unapproved_protected(plan.from_pid))
        },
        |current_at| {
            find_safe_release(
                display,
                area,
                (plan.target, plan.drop),
                (plan.from, plan.to),
                &unapproved_protected,
                current_at,
            )
        },
    )
}

/// Where a press that has to stop goes up (a drag's, or a click's that
/// stopped while its button was down): an unprotected point on the live
/// display bounds, or on another active display when this one is covered
/// by Protected Apps, never over Agent Screen's own windows. Not gated on
/// the loan's `ok`, so a cancelled loan never forces a release over a
/// protected destination. `source` and `drop` are the windows the press
/// starts and would end in; `from` and `to` its points. None when no such
/// point exists: the caller posts the release to its app alone.
fn find_safe_release(
    display: DisplayId,
    area: Rect,
    (source, drop): (WindowTarget, WindowTarget),
    (from, to): ((f64, f64), (f64, f64)),
    unapproved_protected: &dyn Fn(i32) -> bool,
    current_at: (f64, f64),
) -> Option<(f64, f64)> {
    let sight = input::DragSight;
    let live_area = cg::display_bounds(display);
    let search_area = if live_area.width > 0.0 && live_area.height > 0.0 {
        live_area
    } else {
        area
    };
    let scene = sight.look(source, drop, search_area);
    let unsafe_in = |sc: &input::DragScene, p: (f64, f64)| {
        own_ui_at(p)
            || sc.raw_hit_pids(p).is_some_and(|(tp, hp)| {
                unapproved_protected(tp) || (hp != tp && unapproved_protected(hp))
            })
    };
    let safe_non_drop = |sc: &input::DragScene, rect: Rect, p: (f64, f64)| {
        rect.contains(p) && sc.under(p) != Some(drop) && !unsafe_in(sc, p)
    };
    if search_area.contains(from) && scene.under(from) == Some(source) && !unsafe_in(&scene, from) {
        return Some(from);
    }
    if current_at != to && safe_non_drop(&scene, search_area, current_at) {
        return Some(current_at);
    }
    let scan_scene = |sc: &input::DragScene, rect: Rect| -> Option<(f64, f64)> {
        if rect.width <= 0.0 || rect.height <= 0.0 {
            return None;
        }
        let mut fallback = None;
        for row in 0..5 {
            for col in 0..5 {
                let fx = (col as f64 + 0.5) / 5.0;
                let fy = (row as f64 + 0.5) / 5.0;
                let p = (rect.x + rect.width * fx, rect.y + rect.height * fy);
                if !safe_non_drop(sc, rect, p) {
                    continue;
                }
                if sc.raw_hit_pids(p).is_none() {
                    return Some(p);
                }
                fallback.get_or_insert(p);
            }
        }
        fallback
    };
    if let Some(p) = scan_scene(&scene, search_area) {
        return Some(p);
    }
    if search_area.contains(from) && !unsafe_in(&scene, from) {
        return Some(from);
    }
    for other in cg::active_displays().into_iter().filter(|&d| d != display) {
        let other_area = cg::display_bounds(other);
        if other_area.width <= 0.0 || other_area.height <= 0.0 {
            continue;
        }
        let other_scene = sight.look(source, drop, other_area);
        if let Some(p) = scan_scene(&other_scene, other_area) {
            return Some(p);
        }
    }
    None
}
