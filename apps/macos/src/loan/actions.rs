use super::containment_ok;
use crate::mac::real_input::{self, Outcome};
use crate::mac::{ax, cg, input, screenshot, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::input_queue::{Click, Drag, MenuItem};
use agent_screen_model::open_menu::AIM_GONE;
use agent_screen_model::{real_click, real_drag};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const OWN_UI: &str = "cannot send input to Agent Screen's own window";

/// Whether one of Agent Screen's own windows, such as Settings or the Help
/// Card, is on top at `at`. The scene a real click checks leaves them out,
/// so a press or release there is refused here, in every mode, Unrestricted
/// too: an agent never answers Agent Screen's own controls.
/// A drag image floating over one of them doesn't hide it.
fn own_ui_at(at: (f64, f64)) -> bool {
    cg::own_ui_at(at)
}

pub(super) fn execute_click(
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

pub(super) fn execute_menu_item(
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

pub(super) fn execute_drag(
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
