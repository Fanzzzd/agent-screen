//! The agent's input for its window of the user's front app (#110). The
//! user works in one window of an app, such as a browser, while the agent
//! works in another of its windows. Posted keys would reach the user's
//! window, and a posted click would make the agent's window key and take
//! the user's typing. So nothing is posted there: text, Return, Escape,
//! Backspace, cmd+a and plain left clicks go through accessibility, to the
//! element the agent's last click picked, Tab and shift+Tab set focus on
//! the page's next or previous element, and everything else fails and
//! names the window that holds focus. The rules are in
//! `agent_screen_model::shared_app`.

use super::off;
use super::server::ControlError;
use crate::core::Core;
use crate::keychord::KeyChord;
use crate::mac::shared_app::{self as beside, Hit, Selection};
use crate::mac::{ax, windows};
use crate::model::{DisplayId, DisplayKind, WindowTarget};
use agent_screen_model::shared_app::{
    ClickRoute, Effect, Focused, Front, KeyRoute, TextRoute, Watch, click_route, effect, key_route,
    press_goes_in, text_route,
};
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// The agent's window, in an app that is the user's front app with
/// another window focused.
#[derive(Clone, Copy, Debug)]
pub struct Beside {
    pub target: WindowTarget,
    /// The window that has focus, the user's.
    pub focused: u32,
}

/// The state of `target`'s app, and its focused window when it is the
/// front app.
pub async fn front(target: WindowTarget, cx: &AsyncApp) -> (Front, Option<u32>) {
    let pid = target.pid;
    if crate::mac::input::front() != Some(pid) {
        return (Front::No, None);
    }
    let window = target.window_id;
    let focused = match beside::focus_forced_unknown() {
        true => None,
        false => {
            off(cx, move || {
                ax::focused_window_id(pid).map(|focused| Focused {
                    window: focused,
                    on_target_display: focused != window && beside::on_display_of(window, focused),
                    user_window: beside::user_window(pid),
                })
            })
            .await
        }
    };
    (Front::of(true, focused, window), focused.map(|f| f.window))
}

/// Test hook (`debugFocusUnknown`): the front app's focused window reads
/// as unknown, as when the app doesn't answer in time.
pub fn force_focus_unknown(on: bool) {
    beside::force_focus_unknown(on);
}

/// The app's name and both windows' titles, for messages.
struct Names {
    app: String,
    user: String,
    agent: String,
}

fn names(b: Beside) -> Names {
    let user = windows::find(b.focused);
    let agent = windows::find(b.target.window_id);
    let app = agent
        .as_ref()
        .or(user.as_ref())
        .map_or_else(|| "The app".into(), |w| w.app.clone());
    Names {
        app,
        user: title(user, b.focused),
        agent: title(agent, b.target.window_id),
    }
}

/// A window's title in quotes, or its number when it has none.
fn title(w: Option<windows::Window>, id: u32) -> String {
    w.map(|w| w.title)
        .filter(|t| !t.is_empty())
        .map_or_else(|| format!("window {id}"), |t| format!("\"{t}\""))
}

fn title_of(id: u32) -> String {
    title(windows::find(id), id)
}

/// An action refused only because the user's window of `target`'s app
/// has focus, before anything was sent: the caller queues it to run once
/// that app is no longer in front (`super::front_queue`). `why` says what
/// blocked it; the error carries the app for the queue.
fn blocked(target: WindowTarget, why: String) -> ControlError {
    let app = windows::find(target.window_id).map_or_else(|| "the app".into(), |w| w.app);
    ControlError {
        blocked: Some((target.pid, app)),
        ..ControlError::front_blocked(why)
    }
}

const ROUTES: &str = "Beside the user's window, type puts text into the field your last click picked, through accessibility; Return confirms or presses what your last click picked, Escape cancels it, BackSpace and cmd+a edit the picked field, and Tab and shift+Tab move focus to the next or previous element of your page and pick it. Other keys have no route there that can't reach the user's window: use act_on_element, or wait until the user switches to another app. Agent Screen won't switch it for them.";

/// Keys that can't go in beside the user's window.
pub fn refusal(b: Beside, what: &str) -> ControlError {
    let n = names(b);
    blocked(
        b.target,
        format!(
            "{app} is the user's front app with their window {user} focused, not your window {agent}. Keys posted to {app} reach {user}, so {what} was not sent, and nothing reached either window. {ROUTES}",
            app = n.app,
            user = n.user,
            agent = n.agent,
        ),
    )
}

/// Keys when accessibility didn't say which window has focus.
pub fn unknown_focus(target: WindowTarget, app: &str) -> ControlError {
    blocked(
        target,
        format!(
            "{app} is the foreground app, but Accessibility could not verify its focused window, so posted keys could reach the user's window. User idleness does not make this routing safe. The pending keys were refused. Use act_on_element set_value or a supported press action, or wait until the user switches to another app before retrying. Agent Screen will not switch it for them."
        ),
    )
}

/// What the agent's last click on each display picked.
struct Picked {
    window: WindowTarget,
    point: (f64, f64),
    /// The element, when the click went through accessibility; else it is
    /// found at `point` when needed.
    element: Option<ax::Element>,
    /// What the agent's last edit there left.
    selection: Option<Selection>,
}

thread_local! {
    static PICKED: RefCell<HashMap<DisplayId, Picked>> = RefCell::new(HashMap::new());
}

/// A click posted at `point` in `window`: what keys beside the user's
/// window would go to later.
pub fn note_click(id: DisplayId, window: WindowTarget, point: (f64, f64)) {
    PICKED.with(|p| {
        p.borrow_mut().insert(
            id,
            Picked {
                window,
                point,
                element: None,
                selection: None,
            },
        )
    });
}

/// Posted keys may have moved focus away from what the last click picked,
/// as Tab does.
pub fn forget(id: DisplayId) {
    PICKED.with(|p| p.borrow_mut().remove(&id));
}

/// What the last click picked in a window, to take off the main thread.
struct Pick {
    /// The element, or None to find it at `point`.
    element: Option<ax::Sendable>,
    point: (f64, f64),
    selection: Option<Selection>,
}

/// What the last click picked in `target`'s window, and the agent's last
/// edit there.
fn picked(id: DisplayId, target: WindowTarget) -> Option<Pick> {
    PICKED.with(|p| {
        let p = p.borrow();
        let picked = p.get(&id).filter(|p| p.window == target)?;
        Some(Pick {
            element: picked.element.clone().map(ax::Sendable),
            point: picked.point,
            selection: picked.selection.clone(),
        })
    })
}

fn keep_selection(id: DisplayId, element: &ax::Sendable, selection: Selection) {
    PICKED.with(|p| {
        if let Some(picked) = p.borrow_mut().get_mut(&id) {
            picked.element = Some(element.get().clone());
            picked.selection = Some(selection);
        }
    });
}

fn nothing_picked(n: &Names) -> String {
    format!(
        "you haven't clicked anything in your window {} since your last keys, so nothing is picked for them",
        n.agent
    )
}

/// The picked element, found off the main thread.
async fn resolve(
    id: DisplayId,
    b: Beside,
    cx: &AsyncApp,
) -> Result<(ax::Sendable, Option<Selection>), String> {
    let Some(Pick {
        element,
        point,
        selection,
    }) = picked(id, b.target)
    else {
        return Err(nothing_picked(&names(b)));
    };
    let target = b.target;
    let element = off(cx, move || {
        element.or_else(|| match beside::hit(target, point) {
            Hit::Text(e) | Hit::Press(e) | Hit::Menu(e) => Some(ax::Sendable(e)),
            Hit::Nothing(..) | Hit::Unknown => None,
        })
    })
    .await;
    match element {
        Some(e) => Ok((e, selection)),
        None => Err(format!(
            "what your last click hit in your window {} is no field or control accessibility can reach",
            names(b).agent
        )),
    }
}

/// The front app moved focus to the agent's window during an
/// accessibility action: give it back, as the user's click would, and say
/// so. Never restores focus once Takeover has started on `id`.
async fn check_focus(
    id: DisplayId,
    b: Beside,
    what: &str,
    forwarder: &crate::mac::input::Forwarder,
    cx: &AsyncApp,
) -> Result<(), ControlError> {
    let stopped_err = || {
        ControlError::takeover(format!(
            "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
        ))
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let pid = b.target.pid;
    let now = off(cx, move || ax::focused_window_id(pid)).await;
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    if now.is_none_or(|now| now == b.focused) {
        return Ok(());
    }
    let user = WindowTarget {
        pid,
        window_id: b.focused,
    };
    let stop_check = forwarder.clone();
    off(cx, move || {
        if stop_check.agent_stopped() {
            return;
        }
        let _ = ax::make_main_if(user, || !stop_check.agent_stopped());
    })
    .await;
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let n = names(b);
    let now = now.unwrap_or_default();
    let took = match now == b.target.window_id {
        true => format!("your window {}", n.agent),
        false => format!("its window {}", title_of(now)),
    };
    log::warn!("shared app: {what} moved {}'s focus to window {now}", n.app);
    Err(ControlError::failed(format!(
        "{what} went in, but {app} then moved its focus from the user's window {user} to {took}, so Agent Screen gave it back to {user}. Take a screenshot before you go on.",
        app = n.app,
        user = n.user,
    )))
}

/// A click in the agent's window beside the user's. Nothing is posted: a
/// field under the point is picked for `type`, a control pressed.
#[allow(clippy::too_many_arguments)]
pub async fn click(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(DisplayKind, u64)>,
    point: (f64, f64),
    b: Beside,
    left: bool,
    count: i64,
    modifiers: bool,
    forwarder: &crate::mac::input::Forwarder,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let n = names(b);
    let why = format!(
        "{app} is the user's front app with their window {user} focused, and a posted click on your window {agent} would make it {app}'s key window and take the user's typing",
        app = n.app,
        user = n.user,
        agent = n.agent,
    );
    if click_route(Front::OtherFocused, true, left, count, modifiers) == ClickRoute::Refuse {
        return Err(blocked(
            b.target,
            format!(
                "{why}, so nothing was sent. Beside the user's window only a single left click without modifiers works, through accessibility: it presses the control under the point or picks the text field there for type"
            ),
        ));
    }
    press_at(
        core,
        id,
        initial,
        point,
        b.target,
        why,
        Some(b),
        forwarder,
        cx,
    )
    .await
}

/// Why nothing is posted to a window of the user's front app whose
/// focused window accessibility couldn't name.
fn unverified(target: WindowTarget, what: &str) -> String {
    let app = windows::find(target.window_id).map_or_else(|| "The app".into(), |w| w.app);
    format!(
        "{app} is the user's front app, and Accessibility could not verify which of its windows has focus, so a posted {what} on your window could make it {app}'s key window and take the user's typing"
    )
}

/// Whether `pid` has a window on the user's screens, where they may be
/// working (`Front::shared`).
pub async fn user_window(pid: i32, cx: &AsyncApp) -> bool {
    off(cx, move || beside::user_window(pid)).await
}

/// Why the user may be working in another window of `target`'s app, for
/// a message, and the window its key commands act on.
struct Shared {
    lead: String,
    app: String,
    key_window: String,
}

/// The user's front app is `target`'s, with their window focused, or
/// with focus unknown while it has a window on the user's screens.
async fn shared(target: WindowTarget, cx: &AsyncApp) -> Option<Shared> {
    match front(target, cx).await {
        (Front::OtherFocused, Some(focused)) => {
            let n = names(Beside { target, focused });
            Some(Shared {
                lead: format!(
                    "{} is the user's front app with their window {} focused",
                    n.app, n.user
                ),
                key_window: format!("the user's window {}", n.user),
                app: n.app,
            })
        }
        (Front::FocusUnknown, _) if user_window(target.pid, cx).await => {
            let app = windows::find(target.window_id).map_or_else(|| "The app".into(), |w| w.app);
            Some(Shared {
                lead: format!(
                    "{app} is the user's front app, it has a window on the user's screen, and Accessibility could not verify which of its windows has focus"
                ),
                key_window: "its key window, which may be the user's".into(),
                app,
            })
        }
        _ => None,
    }
}

/// act_on_element's press or click on an item of the app's own menu bar
/// while the user may be working in another of its windows (#110): the
/// command acts on the app's key window, the user's, so it is refused.
/// An Electron app's item pressed with real_input goes through the Input
/// Queue before this.
pub async fn menu_bar_refusal(
    target: WindowTarget,
    action: &str,
    element: &ax::Sendable,
    cx: &AsyncApp,
) -> Option<ControlError> {
    if !matches!(action, "press" | "click") {
        return None;
    }
    let pid = target.pid;
    let e = ax::Sendable(element.get().clone());
    let title = off(cx, move || {
        let e = e.get();
        (ax::string_attribute(e, "AXRole").as_deref() == Some("AXMenuItem")
            && ax::menu_bar_path(e).is_some_and(|(owner, _)| owner == pid))
        .then(|| beside::label(e))
    })
    .await?;
    let Shared {
        lead,
        app,
        key_window,
    } = shared(target, cx).await?;
    let electron = match crate::mac::app::is_electron(pid) {
        true => {
            " For this Electron app, press it with real_input true: once the user allows it, Agent Screen brings your window forward and clicks the item."
        }
        false => "",
    };
    Some(ControlError::failed(format!(
        "{lead}, so {action} was not sent: \"{title}\" is an item of {app}'s menu bar, and a menu command acts on {app}'s key window, {key_window}, not on your window. Nothing ran.{electron} Otherwise use the controls in your window, or wait until the user switches to another app."
    )))
}

/// act_on_element's `action` on `element` in `target`'s window, when the
/// user may be working in another window of its app (#110): show_menu is
/// refused, as the menu opens in the user's front app and takes their
/// keyboard, and so is a press or click on a control that opens a menu.
/// None where the action may go ahead.
pub async fn element_refusal(
    target: WindowTarget,
    action: &str,
    element: &ax::Sendable,
    cx: &AsyncApp,
) -> Option<ControlError> {
    if !matches!(action, "press" | "click" | "show_menu") {
        return None;
    }
    let Shared { lead, app, .. } = shared(target, cx).await?;
    if action == "show_menu" {
        return Some(ControlError::failed(format!(
            "{lead}, so show_menu was not sent: the menu it opens shows in {app}, the user's front app, and an open menu takes the user's keyboard. Nothing was opened. Use press or set_value on the element, or wait until the user switches to another app."
        )));
    }
    let e = ax::Sendable(element.get().clone());
    let refusal = off(cx, move || {
        let e = e.get();
        beside::opens_menu(e).then(|| beside::menu_refusal(e))
    })
    .await?;
    Some(ControlError::failed(format!(
        "{lead}, so {action} was not sent: {refusal}."
    )))
}

/// A click in the agent's window of the user's front app when
/// accessibility didn't say which window has focus. Nothing is posted,
/// as beside the user's window: a press or a picked field through
/// accessibility, or a refusal.
#[allow(clippy::too_many_arguments)]
pub async fn click_unverified(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(DisplayKind, u64)>,
    point: (f64, f64),
    target: WindowTarget,
    left: bool,
    count: i64,
    modifiers: bool,
    forwarder: &crate::mac::input::Forwarder,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let why = unverified(target, "click");
    if click_route(Front::FocusUnknown, true, left, count, modifiers) == ClickRoute::Refuse {
        return Err(blocked(
            target,
            format!(
                "{why}, so nothing was sent. Until it answers, only a single left click without modifiers works, through accessibility"
            ),
        ));
    }
    press_at(core, id, initial, point, target, why, None, forwarder, cx).await
}

/// A posted press, drag or click on `at` that would reach a window of the
/// user's front app other than its focused one, or one whose focused
/// window is unknown, takes the user's focus (#110): refused.
pub async fn posted_press_allowed(
    at: (f64, f64),
    what: &str,
    cx: &AsyncApp,
) -> Result<(), ControlError> {
    let Some((target, _)) = off(cx, move || crate::mac::input::window_at(at)).await else {
        return Ok(());
    };
    match front(target, cx).await {
        (Front::No | Front::TargetFocused, _) => Ok(()),
        // All the app's windows on Agent Displays: none of the user's can
        // have focus, as in a Java app that never says which one does.
        (Front::FocusUnknown, _) if !user_window(target.pid, cx).await => Ok(()),
        // Refused before anything was sent: act_on_element's clicks wait
        // in the Input Queue (`super::front_queue`); a drag or button
        // press doesn't, and answers `failed`.
        (Front::OtherFocused, Some(focused)) => {
            let n = names(Beside { target, focused });
            Err(blocked(
                target,
                format!(
                    "{app} is the user's front app with their window {user} focused, and a posted {what} on your window {agent} would make it {app}'s key window and take the user's typing, so nothing was sent. Use act_on_element, or wait until the user switches to another app.",
                    app = n.app,
                    user = n.user,
                    agent = n.agent,
                ),
            ))
        }
        _ => Err(blocked(
            target,
            format!(
                "{}. Nothing was sent. Retry after a moment, when the app answers, or use act_on_element.",
                unverified(target, what)
            ),
        )),
    }
}

/// A click bound to an element's window sent nothing: as it was about to
/// go out, after the wait for another display's input, the user's window
/// of `target`'s app had focus (`mac::shared_app::posts_to`). The caller
/// queues it.
pub fn took_focus(target: WindowTarget) -> ControlError {
    let app = windows::find(target.window_id).map_or_else(|| "the app".into(), |w| w.app);
    blocked(
        target,
        format!(
            "the user's window of {app} took focus as the click on your window was about to go out, and a posted click would have taken that focus from them, so nothing was sent"
        ),
    )
}

/// A click of `count` presses that went out in part: a press after the
/// first was held back, as the user's window of the app took focus or the
/// element's window left the point. Final, so it is never sent again and
/// never pressed more times than asked.
pub fn partial_click(count: i64) -> ControlError {
    ControlError::failed(format!(
        "only part of the {count}-press click went in: after the first press, the user's window of the app took focus or the element's window left the point, so the rest was held back. It will not be sent again. Take a screenshot to see what the first press did before you act again"
    ))
}

/// act_on_element's press on an element that lists no AXPress, in a window
/// of the user's front app whose other window may have focus (#219). An
/// accessibility press there would do nothing, as in Dia, and a posted
/// click could take the user's focus. Nothing was sent: the caller queues
/// it as a click at the element's center.
pub async fn unlisted_press(target: WindowTarget, cx: &AsyncApp) -> ControlError {
    let none = "the element lists no accessibility press, as a page element in Dia doesn't, so an accessibility press would do nothing";
    match front(target, cx).await {
        (Front::OtherFocused, Some(focused)) => {
            let n = names(Beside { target, focused });
            blocked(
                target,
                format!(
                    "{app} is the user's front app with their window {user} focused, and {none}, and a posted click on your window {agent} would make it {app}'s key window and take the user's typing, so nothing was sent",
                    app = n.app,
                    user = n.user,
                    agent = n.agent,
                ),
            )
        }
        _ => blocked(
            target,
            format!(
                "{}, and {none}, so nothing was sent",
                unverified(target, "click")
            ),
        ),
    }
}

/// A click at `point` in `target`'s window through accessibility: a press,
/// or a field picked for type. `why` says why nothing is posted, `check`
/// is the user's window to keep focused.
#[allow(clippy::too_many_arguments)]
async fn press_at(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(DisplayKind, u64)>,
    point: (f64, f64),
    target: WindowTarget,
    why: String,
    check: Option<Beside>,
    forwarder: &crate::mac::input::Forwarder,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let live_flag = core.update(cx, |c, _| {
        let Some(lt) = initial.map(|(_, lt)| lt) else {
            return Err(super::agent::ended_during_lifetime_in(c, id, initial));
        };
        c.live_flag(id, lt)
            .ok_or_else(|| super::agent::ended_during_lifetime_in(c, id, initial))
    })?;
    let stopped_before = || {
        ControlError::takeover(format!(
            "the user took over display {id} during the click, and nothing was sent. Call wait_for_control to wait until they hand it back."
        ))
    };
    let stopped_after = || {
        ControlError::takeover(format!(
            "the user took over display {id} during the click, and nothing more was sent; the press may already have landed. Call wait_for_control to wait until they hand it back."
        ))
    };
    let ensure_live = |cx: &AsyncApp| -> Result<(), ControlError> {
        core.read_with(cx, |c, _| {
            if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                return Err(super::agent::ended_during_lifetime_in(c, id, initial));
            }
            if c.displays.get(id).is_some_and(|d| d.takeover) {
                return Err(stopped_before());
            }
            Ok(())
        })
    };
    ensure_live(cx)?;
    if forwarder.agent_stopped() {
        return Err(stopped_before());
    }
    let hit = off(cx, move || {
        let hit = beside::hit(target, point);
        match hit {
            Hit::Text(e) => Ok((Use::Text, beside::label(&e), ax::Sendable(e))),
            Hit::Press(e) => Ok((Use::Press, beside::label(&e), ax::Sendable(e))),
            Hit::Menu(e) => Ok((
                Use::Menu(beside::menu_refusal(&e)),
                beside::label(&e),
                ax::Sendable(e),
            )),
            Hit::Nothing(role, actions) => Err(Some((role, actions))),
            Hit::Unknown => Err(None),
        }
    })
    .await;
    ensure_live(cx)?;
    let (kind, label, element) = match hit {
        Ok(found) => found,
        Err(role) => {
            let there = role.map_or_else(
                || "accessibility names nothing there".to_string(),
                |(r, actions)| {
                    let actions = if actions.is_empty() {
                        "no actions".to_string()
                    } else {
                        actions.join(", ")
                    };
                    format!("the element there is {r} with {actions}, and nothing it sits in takes AXPress")
                },
            );
            return Err(blocked(
                target,
                format!(
                    "{why}, so nothing was sent; and nothing under the point takes a press or text through accessibility ({there})"
                ),
            ));
        }
    };
    if forwarder.agent_stopped() {
        return Err(stopped_before());
    }
    PICKED.with(|p| {
        p.borrow_mut().insert(
            id,
            Picked {
                window: target,
                point,
                element: Some(element.get().clone()),
                selection: None,
            },
        )
    });
    match kind {
        Use::Text => {
            let next = match check {
                Some(_) => {
                    "type puts text into it through accessibility, with no key events, at the end of its text or over what cmd+a selected."
                }
                None => {
                    "type and keys stay refused until Accessibility says which window has focus: retry after a moment, or use act_on_element set_value on the field."
                }
            };
            return Ok(json!({
                "windowId": target.window_id,
                "route": "accessibility",
                "note": format!("{why}, so no click was posted. The text field \"{label}\" under the point is picked: {next}"),
            }));
        }
        Use::Menu(refusal) => {
            return Err(blocked(
                target,
                format!("{why}, so no click was posted. {refusal}"),
            ));
        }
        Use::Press => {}
    }
    let listed = {
        let e = ax::Sendable(element.get().clone());
        off(cx, move || {
            ax::actions(e.get()).iter().any(|a| a == "AXPress")
        })
        .await
    };
    ensure_live(cx)?;
    if !press_goes_in(listed) {
        return Err(blocked(
            target,
            format!(
                "{why}, so nothing was sent; and \"{label}\" under the point lists no accessibility press, as the elements of a page in Dia don't, so a press there would do nothing"
            ),
        ));
    }
    let started = Instant::now();
    if forwarder.agent_stopped() {
        return Err(stopped_before());
    }
    let watcher = match press_check() {
        true => Some(Watcher::new(id, target, &element, cx).await),
        false => None,
    };
    if forwarder.agent_stopped() {
        return Err(stopped_before());
    }
    let before = match &watcher {
        Some(w) => Some(w.read(true, true, cx).await),
        None => None,
    };
    ensure_live(cx)?;
    if forwarder.agent_stopped() {
        return Err(stopped_before());
    }
    let read = started.elapsed();
    let stop_check = forwarder.clone();
    let live_check = live_flag.clone();
    let pressed = off(cx, move || {
        if !live_check.load(Ordering::Acquire) || stop_check.agent_stopped() {
            return None;
        }
        ax::action_result_if(element.get(), "AXPress", || {
            live_check.load(Ordering::Acquire) && !stop_check.agent_stopped()
        })
    })
    .await;
    let pressed = match pressed {
        Some(action) => action,
        None => {
            ensure_live(cx)?;
            if forwarder.agent_stopped() {
                return Err(stopped_before());
            }
            if !live_flag.load(Ordering::Acquire) {
                return Err(core.read_with(cx, |c, _| {
                    super::agent::ended_during_lifetime_in(c, id, initial)
                }));
            }
            ax::Action::NotTaken
        }
    };
    if pressed == ax::Action::NotTaken {
        return Err(blocked(
            target,
            format!(
                "{why}, so nothing was posted, and \"{label}\" under the point refused an accessibility press"
            ),
        ));
    }
    let seen = match (&watcher, before) {
        (Some(w), Some(before)) => match w.after(before, forwarder, cx).await {
            Ok(seen) => seen,
            Err(()) => return Err(stopped_after()),
        },
        _ => Effect::Unknown,
    };
    if forwarder.agent_stopped() {
        return Err(stopped_after());
    }
    log::info!(
        "shared app: press on {label:?}: {seen:?}, before {} ms, all {} ms",
        read.as_millis(),
        started.elapsed().as_millis()
    );
    if let Some(b) = check {
        check_focus(id, b, &format!("The press on \"{label}\""), forwarder, cx).await?;
    }
    let what = format!(
        "{why}, so the click went to \"{label}\" as an accessibility press, not a posted click"
    );
    let (note, changed) = outcome(&what, pressed, seen)?;
    Ok(json!({
        "windowId": target.window_id,
        "route": "accessibility",
        "note": note,
        "changed": changed,
    }))
}

/// What a click beside the user's window found under the point.
enum Use {
    Text,
    Press,
    /// A control whose press opens a menu, and why it isn't pressed.
    Menu(String),
}

/// Whether a press beside the user's window is checked for its effect:
/// off only through `debugPressCheck`, to time the check.
static PRESS_CHECK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_press_check(on: bool) {
    PRESS_CHECK.store(on, std::sync::atomic::Ordering::Relaxed);
}

fn press_check() -> bool {
    PRESS_CHECK.load(std::sync::atomic::Ordering::Relaxed)
}

/// How long a press gets to show an effect.
const EFFECT_WAIT: Duration = Duration::from_millis(600);

/// Where a press's effect is read: the display's change counter, when it
/// runs, the app's windows on Agent Displays, and the page.
struct Watcher {
    _count_hold: super::agent::ChangeCountHold,
    display: Option<Arc<crate::mac::capture::Latest>>,
    pid: i32,
    window: u32,
    page: Option<beside::Page>,
}

impl Watcher {
    async fn new(
        id: DisplayId,
        target: WindowTarget,
        pressed: &ax::Sendable,
        cx: &AsyncApp,
    ) -> Self {
        let count_hold = super::agent::hold_change_counting(id);
        let display =
            crate::ui::stream::global().and_then(|s| s.read_with(cx, |s, _| s.latest(id)));
        let pressed = ax::Sendable(pressed.get().clone());
        let page = off(cx, move || beside::page(target, pressed.get())).await;
        Watcher {
            _count_hold: count_hold,
            display,
            pid: target.pid,
            window: target.window_id,
            page,
        }
    }

    /// What the display, the app's windows and, with `page`, the page
    /// show now. `wait` gives the display's counter a moment to compare
    /// its first frame, as when its stream just started for this action.
    async fn read(&self, wait: bool, page: bool, cx: &AsyncApp) -> Watch {
        let started = Instant::now();
        let counted = || self.display.as_ref().and_then(|d| d.counted());
        let mut changes = counted();
        // Only a counter that runs gets its first frame soon.
        let counting = self.display.as_ref().is_some_and(|d| d.counting());
        while wait
            && changes.is_none()
            && counting
            && started.elapsed() < Duration::from_millis(300)
        {
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
            changes = counted();
        }
        let pid = self.pid;
        let read = self.page.clone();
        let window = self.window;
        let (windows, quick, focus, page) = off(cx, move || {
            let quick = read.as_ref().map(beside::quick_digest);
            let focus = read
                .as_ref()
                .and_then(|p| beside::focus_digest(p, pid, window));
            let started = Instant::now();
            let page = read.filter(|_| page).map(|p| beside::page_digest(&p));
            if page.is_some() {
                log::info!(
                    "shared app: page read in {} ms",
                    started.elapsed().as_millis()
                );
            }
            (Some(beside::agent_windows(pid)), quick, focus, page)
        })
        .await;
        Watch {
            display_changes: changes,
            windows,
            quick,
            focus,
            page,
        }
    }

    /// Watch for the press's effect, up to `EFFECT_WAIT`: the cheap
    /// signals every 50 ms, the whole page once at the end. Returns `Err(())`
    /// if Takeover starts while polling.
    async fn after(
        &self,
        before: Watch,
        forwarder: &crate::mac::input::Forwarder,
        cx: &AsyncApp,
    ) -> Result<Effect, ()> {
        let started = Instant::now();
        loop {
            if forwarder.agent_stopped() {
                return Err(());
            }
            let last = started.elapsed() >= EFFECT_WAIT;
            let now = self.read(false, last, cx).await;
            if forwarder.agent_stopped() {
                return Err(());
            }
            let seen = effect(before, now);
            if seen == Effect::Seen {
                log::info!("shared app: a press changed {before:?} to {now:?}");
            }
            if seen == Effect::Seen || last {
                return Ok(seen);
            }
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
        }
    }
}

/// The answer to a press beside the user's window, by what the app
/// answered and what changed after: a note, and whether anything changed,
/// None when that couldn't be read. `what` says where the press went. A
/// press that ran succeeds whether or not anything changed, since a
/// button can act without showing it, as a request or a download does;
/// one the app answered with an error fails unless something changed.
fn outcome(
    what: &str,
    pressed: ax::Action,
    seen: Effect,
) -> Result<(String, Option<bool>), ControlError> {
    let wait = EFFECT_WAIT.as_millis();
    let error = match pressed {
        ax::Action::Unsure(error) => Some(error),
        _ => None,
    };
    match (seen, error) {
        (Effect::Seen, None) => Ok((
            format!(
                "{what}. The window changed after it. A press in Chrome gives the page trusted pointer, mouse and click events, as a click does; another app may send its page only a click."
            ),
            Some(true),
        )),
        (Effect::Seen, Some(error)) => Ok((
            format!(
                "{what}. The app answered with an error ({error:?}), but the window changed after it, so the press ran. A press in Chrome gives the page trusted pointer, mouse and click events, as a click does; another app may send its page only a click."
            ),
            Some(true),
        )),
        (Effect::NoneSeen, None) => Ok((
            format!(
                "{what}. The press ran, but nothing on the page, your display or the app's windows changed within {wait} ms. The page may have ignored it, as a link whose page cancels its click does, or acted without showing it, as a request or a download. Take a screenshot before pressing again."
            ),
            Some(false),
        )),
        (Effect::Unknown, None) => Ok((
            format!(
                "{what}. Accessibility didn't show the window's contents before and after, so Agent Screen can't say whether the press did anything: take a screenshot to check. A press in Chrome gives the page trusted pointer, mouse and click events, as a click does; another app may send its page only a click."
            ),
            None,
        )),
        (Effect::NoneSeen | Effect::Unknown, Some(error)) => Err(ControlError::failed(format!(
            "{what}, but the app answered with an error ({error:?}) and nothing in the window was seen to change within {wait} ms, so the press may not have run. Take a screenshot to check before you press again."
        ))),
    }
}

/// Text into the picked field beside the user's window. `posted` is how
/// many characters went out as keys before the app came to the front.
pub async fn type_text(
    id: DisplayId,
    b: Beside,
    text: &str,
    posted: usize,
    forwarder: &crate::mac::input::Forwarder,
    cx: &AsyncApp,
) -> Result<Value, ControlError> {
    let stopped_err = || {
        ControlError::takeover(format!(
            "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
        ))
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let n = names(b);
    let before = match posted {
        0 => String::new(),
        n => format!("{n} characters went in as keys, then "),
    };
    // Nothing sent yet: the text waits in the queue for the app to leave
    // the front. Some of it sent: it stops with what went in.
    let refuse = |message: String| match posted {
        0 => blocked(b.target, message),
        _ => ControlError::failed(message),
    };
    if text_route(Front::OtherFocused, text) == TextRoute::RefuseKeysInText {
        return Err(refuse(format!(
            "{before}{app} is the user's front app with their window {user} focused, and Return and Tab in text are keys, which would reach {user}; nothing more was sent. Type the text without them, then press key Return or Tab on its own. {ROUTES}",
            app = n.app,
            user = n.user,
        )));
    }
    let fail = |why: String| {
        refuse(format!(
            "{before}{app} is the user's front app with their window {user} focused, so keys would reach {user}, and the text couldn't go in through accessibility instead: {why}. Nothing reached the user's window. Click the text field in your window first, which picks it, then type again.",
            app = n.app,
            user = n.user,
        ))
    };
    let (field, last) = resolve(id, b, cx).await.map_err(&fail)?;
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let target = b.target;
    let typed = text.to_string();
    let stop_check = forwarder.clone();
    let (result, field, label) = off(cx, move || {
        let is_stopped = || stop_check.agent_stopped();
        if is_stopped() {
            return (Err(beside::BesideError::Stopped), field, String::new());
        }
        if !beside::takes_text(field.get(), target) {
            let label = beside::label(field.get());
            return (
                Err(beside::BesideError::Failed(format!(
                    "\"{label}\" is no text field that says what it holds, as a password field doesn't"
                ))),
                field,
                label,
            );
        }
        let label = beside::label(field.get());
        (
            beside::insert(field.get(), &typed, last.as_ref(), &is_stopped),
            field,
            label,
        )
    })
    .await;
    let selection = match result {
        Ok(selection) => selection,
        Err(beside::BesideError::Stopped) => return Err(stopped_err()),
        Err(beside::BesideError::Failed(why)) => return Err(fail(why)),
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    keep_selection(id, &field, selection);
    check_focus(id, b, "The text", forwarder, cx).await?;
    Ok(json!({
        "route": "accessibility",
        "note": format!(
            "{before}{app} is the user's front app with their window {user} focused, so no key events were sent: the text went into the field \"{label}\" of your window through accessibility, and reads back with it. A page that acts on each key, such as a search box's suggestions, saw no keys.",
            app = n.app,
            user = n.user,
        ),
    }))
}

/// One key chord beside the user's window: Return, Escape, Backspace,
/// cmd+a, Tab and shift+Tab through accessibility, anything else refused.
/// A note for the reply, when the key went in, and for Return's press
/// whether anything changed after it.
pub async fn key(
    id: DisplayId,
    b: Beside,
    chord: KeyChord,
    name: &str,
    forwarder: &crate::mac::input::Forwarder,
    cx: &AsyncApp,
) -> Result<(String, Option<bool>), ControlError> {
    let stopped_err = || {
        ControlError::takeover(format!(
            "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
        ))
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let route = key_route(Front::OtherFocused, chord);
    if route == KeyRoute::Refuse {
        return Err(refusal(b, &format!("the key {name}")));
    }
    let n = names(b);
    let fail = |why: String| {
        blocked(
            b.target,
            format!(
                "{app} is the user's front app with their window {user} focused, so the key {name} was not posted, and it couldn't go in through accessibility: {why}. Nothing reached either window. {ROUTES}",
                app = n.app,
                user = n.user,
            ),
        )
    };
    if let KeyRoute::FocusNext | KeyRoute::FocusPrevious = route {
        return tab(id, b, route == KeyRoute::FocusNext, name, forwarder, cx)
            .await
            .map(|note| (note, None))
            .map_err(|e| e.unwrap_or_else(fail));
    }
    let (element, last) = resolve(id, b, cx).await.map_err(&fail)?;
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let target = b.target;
    // Return that will press: its effect is watched.
    let presses = route == KeyRoute::Confirm && press_check() && {
        let e = ax::Sendable(element.get().clone());
        off(cx, move || beside::confirm_acts(e.get())).await
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let watcher = match presses {
        true => Some(Watcher::new(id, target, &element, cx).await),
        false => None,
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let before = match &watcher {
        Some(w) => Some(w.read(true, true, cx).await),
        None => None,
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let stop_check = forwarder.clone();
    let (done, element) = off(cx, move || {
        let is_stopped = || stop_check.agent_stopped();
        if is_stopped() {
            return (Err(beside::BesideError::Stopped), element);
        }
        let e = element.get();
        let done = match route {
            KeyRoute::Confirm => beside::confirm(e, &is_stopped)
                .map(|(action, answer)| (format!("its {action} action"), None, Some(answer))),
            KeyRoute::Cancel => beside::cancel(e, &is_stopped)
                .map(|()| ("its AXCancel action".to_string(), None, None)),
            KeyRoute::SelectAll | KeyRoute::DeleteBackward if !beside::takes_text(e, target) => {
                Err(beside::BesideError::Failed(format!(
                    "\"{}\" is no text field",
                    beside::label(e)
                )))
            }
            KeyRoute::SelectAll => beside::select_all(e, &is_stopped)
                .map(|s| ("selecting its text".into(), Some(s), None)),
            KeyRoute::DeleteBackward => beside::delete_backward(e, last.as_ref(), &is_stopped)
                .map(|s| ("deleting through its value".into(), Some(s), None)),
            KeyRoute::Post | KeyRoute::Refuse | KeyRoute::FocusNext | KeyRoute::FocusPrevious => {
                Err(beside::BesideError::Failed("no route".into()))
            }
        };
        (done.map(|d| (d, beside::label(e))), element)
    })
    .await;
    let ((how, selection, answer), label) = match done {
        Ok(v) => v,
        Err(beside::BesideError::Stopped) => return Err(stopped_err()),
        Err(beside::BesideError::Failed(why)) => return Err(fail(why)),
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    if let Some(selection) = selection {
        keep_selection(id, &element, selection);
    }
    let seen = match (before, answer) {
        (Some(before), Some(_)) => match &watcher {
            Some(w) => match w.after(before, forwarder, cx).await {
                Ok(seen) => Some(seen),
                Err(()) => return Err(stopped_err()),
            },
            None => None,
        },
        _ => None,
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    check_focus(id, b, &format!("The key {name}"), forwarder, cx).await?;
    let what = format!(
        "{app} is the user's front app with their window {user} focused, so {name} was not posted: it went to \"{label}\" in your window through accessibility, by {how}",
        app = n.app,
        user = n.user,
    );
    match (answer, seen) {
        (Some(answer), Some(seen)) => outcome(&what, answer, seen),
        _ => Ok((format!("{what}."), None)),
    }
}

/// Tab or shift+Tab beside the user's window: focus moves to the next or
/// previous element of the agent's page through accessibility, and that
/// element is picked for the keys and text after. Err(Ok) when focus went
/// in but the app moved its focused window, Err(Err) a reason for the
/// caller to word.
async fn tab(
    id: DisplayId,
    b: Beside,
    forward: bool,
    name: &str,
    forwarder: &crate::mac::input::Forwarder,
    cx: &AsyncApp,
) -> Result<String, Result<ControlError, String>> {
    let stopped_err = || {
        Ok(ControlError::takeover(format!(
            "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
        )))
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    // From what the last click or Tab picked; with nothing picked, from
    // the page's focused element or its start.
    let from = resolve(id, b, cx).await.ok().map(|(e, _)| e);
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let target = b.target;
    let stop_check = forwarder.clone();
    let moved = off(cx, move || {
        let is_stopped = || stop_check.agent_stopped();
        if is_stopped() {
            return Err(beside::BesideError::Stopped);
        }
        beside::tab(target, from.as_ref().map(|e| e.get()), forward, &is_stopped).map(
            |(element, label)| {
                let point = ax::frame(&element)
                    .map(|f| (f.x + f.width / 2.0, f.y + f.height / 2.0))
                    .unwrap_or_default();
                (ax::Sendable(element), label, point)
            },
        )
    })
    .await;
    let (element, label, point) = match moved {
        Ok(v) => v,
        Err(beside::BesideError::Stopped) => return Err(stopped_err()),
        Err(beside::BesideError::Failed(why)) => return Err(Err(why)),
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    PICKED.with(|p| {
        p.borrow_mut().insert(
            id,
            Picked {
                window: target,
                point,
                element: Some(element.get().clone()),
                selection: None,
            },
        )
    });
    check_focus(id, b, &format!("The key {name}"), forwarder, cx)
        .await
        .map_err(Ok)?;
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let n = names(b);
    Ok(format!(
        "{app} is the user's front app with their window {user} focused, so {name} was not posted: focus moved to \"{label}\", the {which} element of the page in your window that takes focus, through accessibility, and it is picked for the keys and text after. This order is an approximation of the page's tab order: elements in accessibility tree order whose focus can be set, so a page's tabindex order, and elements it keeps out of the order, can differ. The page saw no Tab key event.",
        app = n.app,
        user = n.user,
        which = if forward { "next" } else { "previous" },
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_unverified_focus_is_refused_without_blaming_the_user() {
        let unknown = super::unknown_focus(
            crate::model::WindowTarget {
                pid: 0,
                window_id: 0,
            },
            "Dia",
        )
        .message;
        assert!(unknown.contains("Accessibility could not verify"));
        assert!(unknown.contains("User idleness does not make this routing safe"));
        assert!(!unknown.contains("user is working"));
    }
}
