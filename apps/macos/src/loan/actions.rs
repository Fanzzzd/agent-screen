use super::{Held, LoanAuth, Reporting, check_containment, held_element, unfit};
use crate::mac::real_input::{self, Outcome};
use crate::mac::{ax, cg, input, popups, screenshot, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::input_queue::{Click, Drag, MenuItem};
use agent_screen_model::open_menu::{AIM_GONE, Listed};
use agent_screen_model::{menu_press, real_click, real_drag};
use std::cell::OnceCell;
use std::time::Duration;

const OWN_UI: &str = "cannot send input to Agent Screen's own window";

/// A loan on an Agent Display, and all that its input rests on.
#[derive(Clone, Copy)]
pub(super) struct Loan<'a> {
    pub(super) display: DisplayId,
    pub(super) area: Rect,
    pub(super) auth: LoanAuth<'a>,
    pub(super) user_allowed: bool,
    pub(super) held: &'a Held,
}

impl Loan<'_> {
    pub(super) fn contained(&self, veto: real_input::Veto<'_>) -> Result<(), &'static str> {
        check_containment(self.display, self.area, self.auth, || {
            self.held.lapse().or_else(veto)
        })
    }
}

fn approved_pid(click: &Click, user_allowed: bool, pid: i32) -> bool {
    user_allowed
        && (pid == click.target.pid
            || (click.ax_pid > 0 && pid == click.ax_pid)
            || click.menu.is_some_and(|(mt, _)| pid == mt.pid))
}

fn unapproved_protected(click: &Click, user_allowed: bool, pid: i32) -> bool {
    pid > 0 && !approved_pid(click, user_allowed, pid) && crate::autonomy::protected_pid(pid)
}

fn hosted_veto(click: &Click, user_allowed: bool, live_pid: i32) -> Option<&'static str> {
    let menu_pid = click.menu.map(|(mt, _)| mt.pid);
    let expected_pid = menu_pid.map_or(click.ax_pid, |pid| {
        if click.ax_pid > 0 { click.ax_pid } else { pid }
    });
    if expected_pid > 0 && live_pid != expected_pid && live_pid != click.target.pid {
        return Some("the hosted view under the click changed");
    }
    let protected = |pid: i32| unapproved_protected(click, user_allowed, pid);
    if protected(live_pid)
        || (live_pid != click.target.pid && protected(click.target.pid))
        || menu_pid.is_some_and(|pid| pid != live_pid && pid != click.target.pid && protected(pid))
    {
        return Some("a protected app is under the click");
    }
    None
}

fn click_veto(
    click: &Click,
    user_allowed: bool,
    before_right_down: Option<&[Listed]>,
) -> Option<&'static str> {
    let at = click.at;
    if !click.area.contains(at) {
        return Some("the display geometry changed");
    }
    if cg::window_bounds(click.target.window_id) != Some(click.frame) {
        return Some("the window geometry changed");
    }
    if let Some((menu, menu_frame)) = click.menu
        && cg::window_bounds(menu.window_id) != Some(menu_frame)
    {
        return Some("the menu closed or moved");
    }
    if cg::own_ui_at(at) {
        return Some(OWN_UI);
    }
    let menu_target = click.menu.map(|(m, _)| m);
    match input::real_click_hit_pid(
        at,
        click.target,
        menu_target,
        click.aim,
        before_right_down.map(|list| (list, click.area)),
    ) {
        Err(why) => Some(why),
        Ok(live_pid) => hosted_veto(click, user_allowed, live_pid),
    }
}

/// The refusal when the region at the click no longer looks as it did when
/// the agent aimed.
#[expect(
    clippy::cast_precision_loss,
    reason = "sample counts are small, and the percentage is only logged"
)]
fn look_changed(display: DisplayId, click: &Click) -> Option<Outcome> {
    match screenshot::samples(display, click.region) {
        Ok(now) if real_click::looks_same(&click.look, &now) => None,
        Ok(now) => {
            // Diagnostics tell a false refusal from a real change by how much
            // changed.
            let (changed, all) = real_click::changed_samples(&click.look, &now).unwrap_or((0, 0));
            tracing::info!(
                "input queue: the region {:?} at the click changed: {changed} of {all} samples ({:.1}%, the limit is {}%)",
                click.region,
                changed as f64 * 100.0 / all.max(1) as f64,
                real_click::LOOK_PERCENT
            );
            Some(Outcome::Refused(real_click::CONTENT_CHANGED))
        }
        Err(why) => {
            tracing::info!("input queue: no picture before the click: {why}");
            Some(Outcome::Refused(
                "what is under the point could not be captured before the click",
            ))
        }
    }
}

pub(super) fn execute_click(loan: Loan<'_>, click: &Click, report: &Reporting) -> Outcome {
    let (display, area) = (loan.display, loan.area);
    // A click aimed at a pop-up goes only onto it: the pop-up may have
    // closed while the request waited, and the window that hosts it is
    // still there (#348).
    if !input::aimed_press_reaches(click.aim, click.at) {
        return Outcome::Refused(AIM_GONE);
    }
    let named = click.named.as_ref().map(|n| held_element(n).delivering());
    // Looked at last before each step up to the press, whose own effects
    // on the view don't count.
    let element_unfit = || {
        let looked = named.as_ref()?.look(Some(click.at));
        looked.err().map(unfit)
    };
    if let Some(why) = element_unfit() {
        return Outcome::Refused(why);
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
            tracing::info!(
                "input queue: the element at the click changed {when}: {:?} -> {element:?}",
                click.element
            );
        }
        same
    };
    if !element_kept("while the request waited") {
        return Outcome::Refused(real_click::CONTENT_CHANGED);
    }
    if let Some(refused) = look_changed(display, click) {
        return refused;
    }
    let menu_target = click.menu.map(|(m, _)| m);
    // A press the user allowed reaches only the apps of the request.
    let click_protected = |pid: i32| unapproved_protected(click, loan.user_allowed, pid);
    let before_press = OnceCell::new();
    let outcome = real_input::click_at(
        click.target,
        click.at,
        click.click,
        objc2_core_graphics::CGEventFlags(click.flags),
        loan.auth,
        &real_input::Checks {
            loan: |veto: real_input::Veto<'_>| loan.contained(veto),
            veto: |before_right_down: Option<&[Listed]>| {
                click_veto(click, loan.user_allowed, before_right_down)
                    .or_else(|| before_right_down.is_none().then(&element_unfit).flatten())
            },
        },
        || element_kept("as its window came forward"),
        loan.held.binds().then_some(&before_press),
        |press| {
            find_safe_release(
                display,
                (click.target, menu_target.unwrap_or(click.target)),
                (click.at, click.at),
                &click_protected,
                &[],
                press,
            )
        },
        || !click_protected(click.target.pid),
    );
    // The app's turn is still this loan's, so only its press opens one.
    let pid = click.target.pid;
    if matches!(outcome, Outcome::Done)
        && let Some(before) = before_press.get()
        && let Some(window_id) =
            popups::menu_opened_by_press(display, pid, before, || loan.auth.valid())
    {
        report.opened(WindowTarget { pid, window_id });
    }
    outcome
}

pub(super) fn execute_menu_item(loan: Loan<'_>, item: &MenuItem) -> Outcome {
    let (display, area) = (loan.display, loan.area);
    if area != item.area
        || !windows::on_display(display)
            .iter()
            .any(|w| w.target == item.target)
    {
        return Outcome::Refused("the window is no longer on its Agent Display");
    }
    // A press the user allowed reaches only the request's app.
    let protected = move |pid: i32| {
        pid > 0
            && !(loan.user_allowed && pid == item.target.pid)
            && crate::autonomy::protected_pid(pid)
    };
    real_input::pick_menu_item(
        item.target,
        || Some(cg::display_bounds(display)).filter(|now| now.width > 0.0 && now.height > 0.0),
        &item.path,
        loan.auth,
        &real_input::Checks {
            loan: |veto: real_input::Veto<'_>| loan.contained(veto),
            veto: |at| {
                if !area.contains(at) {
                    Some("the display geometry changed")
                } else if protected(item.target.pid) {
                    Some("the app is protected and requires per-request approval")
                } else if cg::own_ui_at(at) {
                    Some(OWN_UI)
                } else if cg::user_display_hit_at(at).is_some_and(|hit| {
                    hit.target.pid != item.target.pid && protected(hit.target.pid)
                }) {
                    Some("a protected app is under the click")
                } else {
                    None
                }
            },
        },
        // The release goes off the app's windows and the menus that may
        // still be open, and never onto a protected app or Agent Screen's
        // own window.
        |press, menus| {
            let nowhere = WindowTarget {
                pid: 0,
                window_id: 0,
            };
            find_safe_release(
                display,
                (nowhere, item.target),
                (press.at, press.at),
                &protected,
                menus,
                press,
            )
        },
        || !protected(item.target.pid),
    )
}

pub(super) fn execute_drag(loan: Loan<'_>, plan: Drag) -> Outcome {
    let (display, area) = (loan.display, loan.area);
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
    // Explicit user Allow only authorizes the exact PIDs in the approved plan
    // (`target`, `drop`, `from_pid`, `to_pid`): a replacement Protected App
    // appearing under the same host geometry still refuses live.
    let approved_drag_pid = move |pid: i32| {
        loan.user_allowed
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
        loan.auth,
        &real_input::Checks {
            loan: |veto: real_input::Veto<'_>| loan.contained(veto),
            veto: |at| {
                // Recheck geometry and the window under the point before every
                // event. A moved or covered window must not receive input at its
                // old coordinates. One read of the on-screen windows gives both
                // frames and what lies under every point the check looks at.
                let scene = input::DragSight::look(plan.target, plan.drop, area);
                if at == plan.from && !input::aimed_press_reaches(plan.aim, at) {
                    Some(AIM_GONE)
                } else if cg::own_ui_at(at)
                    || (at == plan.from && plan.to != plan.from && cg::own_ui_at(plan.to))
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
            },
        },
        || {
            !unapproved_protected(plan.target.pid)
                && (plan.from_pid <= 0 || !unapproved_protected(plan.from_pid))
        },
        |press| {
            find_safe_release(
                display,
                (plan.target, plan.drop),
                (plan.from, plan.to),
                &unapproved_protected,
                &[],
                press,
            )
        },
    )
}

/// Where a press that has to stop goes up (a drag's, or a click's that
/// stopped while its button was down): an unprotected point on the Agent
/// Display's live bounds, never on another display and never over Agent
/// Screen's own windows. Not gated on the loan's `ok`, so a cancelled loan
/// never forces a release over a protected destination. `source` and `drop`
/// are the windows the press starts and would end in; `ends` its points;
/// `menus` the open menus, where a release could choose an item. None when
/// no such point exists, as when the display is gone: the caller posts the
/// release to its app alone.
fn find_safe_release(
    display: DisplayId,
    (source, drop): (WindowTarget, WindowTarget),
    ends: ((f64, f64), (f64, f64)),
    unapproved_protected: &dyn Fn(i32) -> bool,
    menus: &[Rect],
    held: real_drag::Held,
) -> Option<(f64, f64)> {
    let area = cg::display_bounds(display);
    let scene = input::DragSight::look(source, drop, area);
    real_drag::release_point(area, ends, held, |p| {
        let pids = scene.raw_hit_pids(p);
        let under = scene.under(p);
        let barred = menu_press::covered(menus, p)
            || cg::own_ui_at(p)
            || pids.is_some_and(|(target, host)| {
                unapproved_protected(target) || (host != target && unapproved_protected(host))
            });
        (!barred).then(|| real_drag::Spot {
            source: under == Some(source),
            drop: under == Some(drop),
            empty: pids.is_none(),
        })
    })
}
