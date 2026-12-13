//! Reads accessibility trees and routes actions on numbered elements.

pub(super) mod act;
mod insert_text;
mod values_adapter;
pub(super) mod watch;

use self::act::{ELECTRON_MENU_NOTE, VS_CODE_MENU_NOTE, act};
use super::displays::lifetime::{display, input_display};
use super::input::keyboard::app_turn;
use super::input::{Arm, guard_prompt_window};
use super::queue::gestures::{menu_operation, queued_menu_press};
use super::screenshot::{display_scale, encode_shot, in_shot};
use super::user_display::{
    display_binding, is_user_display, live_user_display_guard, user_element_action,
    verify_user_display_window_read,
};
use super::windows::strays::add_strayed;
use super::{Args, Params, reply};
use crate::control::server::cast;
use crate::control::server::{ControlError, Reply};
use crate::control::{off, shared_app};
use crate::core::Core;
use crate::mac::{app, ax, cg, screenshot, windows};
use crate::model::{DisplayId, WindowTarget};
use crate::numbers;
use agent_screen_model::app_turn::What;
use agent_screen_model::shared_app::Center;
use gpui::{AsyncApp, Entity};
use serde_json::{Map, Value, json};
use std::ops::ControlFlow;
use std::time::Instant;

pub(super) async fn window_state_action(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let scope = read_scope(p)?;
    let want_image = p.0.get("image") != Some(&Value::Bool(false));
    let id = display(core, p, false, cx)?;
    let binding = display_binding(core, id, cx);
    let window = window_on(core, id, p, cx).await?;
    let target = window.target;
    if binding.kind == crate::model::DisplayKind::User {
        verify_user_display_window_read(core, &binding, target, cx).await?;
    }
    let root = read_root(core, id, target, scope.root, cx).await?;
    if binding.kind == crate::model::DisplayKind::User {
        verify_user_display_window_read(core, &binding, target, cx).await?;
    }
    let area = cg::display_bounds(id);
    let origin = (area.x, area.y);
    let scale = display_scale(core, id, cx);
    let size = (window.bounds.width, window.bounds.height);
    // Walk the accessibility tree and capture the window picture in
    // parallel: both are read-only and run on background threads.
    let started = Instant::now();
    let walk_task = cx.background_executor().spawn(async move {
        let res = ax::snapshot(target, origin, scale, root.map(|r| r.0), scope.max_depth);
        (res, started.elapsed())
    });
    let shot_task = want_image.then(|| {
        cx.background_executor().spawn(async move {
            let shot = screenshot::window(target, size)?;
            Ok::<_, String>(encode_shot(&shot))
        })
    });
    let ((snapshot, walked), shot) = match shot_task {
        Some(shot_task) => {
            let (walk, shot) = futures::future::join(walk_task, shot_task).await;
            (walk, Some(shot))
        }
        None => (walk_task.await, None),
    };
    // The window is there, so this isn't `not_found`, which
    // reads as closed: the app is busy, or AX is off.
    let snapshot = snapshot.map_err(|error| match error {
        ax::SnapshotError::WindowUnavailable => ControlError::failed(
            "the app didn't answer accessibility in time, or Accessibility isn't granted; call get_window_state again",
        ),
        ax::SnapshotError::RootUnavailable => ControlError::invalid(
            "the root element no longer belongs to this window; call get_window_state without root to find it again",
        ),
    })?;
    let count = snapshot.elements.len();
    let complete = scope.root.is_none() && !snapshot.truncated && !snapshot.depth_limited;
    if binding.kind == crate::model::DisplayKind::User {
        verify_user_display_window_read(core, &binding, target, cx).await?;
    }
    let tree = core.update(cx, |c, _| {
        let numbers = c.elements.entry((id, window.target.window_id)).or_default();
        numbers::relabel(
            &snapshot.tree,
            &numbers.refresh(snapshot.elements, complete),
        )
    });
    let mut result = match shot {
        Some(shot) => shot.map_err(ControlError::failed)?.into_json(),
        None => json!({}),
    };
    log::debug!(
        "windowState {}: {count} elements in {} ms, picture by {} ms",
        target.window_id,
        walked.as_millis(),
        started.elapsed().as_millis()
    );
    result["window"] = in_shot(window.json(), scale);
    result["tree"] = json!(tree);
    result["elements"] = json!(count);
    result["truncated"] = json!(snapshot.truncated);
    result["depthLimited"] = json!(snapshot.depth_limited);
    result["root"] = json!(scope.root);
    // The window's app and its App Note (ADR 0037): the MCP server shows
    // the note once per session.
    let bundle = off(cx, move || app::bundle_id(target.pid)).await;
    if let Some(bundle) = &bundle {
        result["window"]["bundleId"] = json!(bundle);
    }
    if let Some(note) = crate::app_notes::reply_value(bundle.as_deref()) {
        result["appNote"] = note;
    }
    add_strayed(core, id, &mut result, cx);
    Ok(result)
}

/// The placed window's app and its App Note (ADR 0037), on a
/// `placeWindow` reply that names the window.
pub(super) async fn add_app_note_placed(reply: &mut Map<String, Value>, cx: &mut AsyncApp) {
    let Some(window) = reply
        .get("windowId")
        .or_else(|| reply.get("window")?.get("windowId"))
        .and_then(Value::as_u64)
        .and_then(|w| u32::try_from(w).ok())
    else {
        return;
    };
    let bundle = off(cx, move || {
        windows::find_any(window).and_then(|w| app::bundle_id(w.target.pid))
    })
    .await;
    let Some(bundle) = bundle else {
        return;
    };
    if let Some(note) = crate::app_notes::reply_value(Some(&bundle)) {
        reply.insert("appNote".into(), note);
    }
    reply.insert("bundleId".into(), json!(bundle));
}

pub(super) async fn element_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let scope = read_scope(p)?;
    let id = input_display(core, p, cx).await?;
    // Bind display kind, lifetime, session ownership, and Forwarder BEFORE any
    // await so detaching or tearing down the display mid-call stops this
    // handle instead of letting a later lookup fabricate a fresh unstopped one.
    let binding = display_binding(core, id, cx);
    let forwarder = core.update(cx, |c, _| c.forwarder(id));
    let window = window_on(core, id, p, cx).await?;
    // A User Display checks macOS prompts before each action fires instead
    // (ADR 0032); the prompt is already on the user's screen.
    if binding.kind != crate::model::DisplayKind::User {
        guard_prompt_window(id, window.target, cx).await?;
    } else {
        // Protected App policy first: nothing reads the window's tree
        // before it allows that.
        verify_user_display_window_read(core, &binding, window.target, cx).await?;
    }
    // Validate the requested result root before any action occurs.
    read_root(core, id, window.target, scope.root, cx).await?;
    let index = p
        .int("element")
        .ok_or_else(|| ControlError::invalid("element is required"))?;
    let element = numbered_element(core, id, window.target, index, cx).await?;
    let action = p.string("action").unwrap_or_else(|| "press".into());
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        return Ok(Arm::Early(
            user_element_action(
                core,
                connection,
                &binding,
                p,
                window.target,
                cast::id64(index),
                &action,
                &element,
                p.string("value"),
                cx,
            )
            .await,
        ));
    }
    // A menu bar title lists its items rather than opening a menu
    // on the user's own menu bar.
    if matches!(action.as_str(), "press" | "click" | "show_menu")
        && let Some(tree) = menu_bar_items(core, id, window.target, &element, cx).await
    {
        return Ok(Arm::Early(reply(json!({ "menu": tree }))));
    }
    // Beside the user's window of the same app, a menu would open
    // in their front app and take their keyboard (#110).
    let item = ax::Sendable(element.clone());
    if let Some(refusal) = shared_app::element_refusal(window.target, &action, &item, cx).await {
        return Err(refusal);
    }
    if action == "read_text" {
        return Ok(Arm::Early(read_text(&element, cx).await));
    }
    // Electron takes a menu item pressed through accessibility for
    // its shortcut: AppKit runs the press with no current event, and
    // Electron reads only a mouse event as a click (#39). An item of
    // its menu bar goes through the Input Queue as a real click
    // while a text field has focus, where apps ignore shortcuts, or
    // when the agent asks with real_input.
    let real_input = real_input_param(p, &action)?;
    // A press on a menu item takes the app's turn (ADR 0030).
    let menu = MenuAsk {
        core,
        connection,
        id,
        p,
        target: window.target,
        element: &element,
        real_input,
    };
    let (menu_item, opens_menu, menu_note) = if action == "press" {
        match menu.press(cx).await? {
            ControlFlow::Break(arm) => return Ok(arm),
            ControlFlow::Continue(m) => (m.item, m.opens_menu, m.note),
        }
    } else {
        (false, action == "show_menu", None)
    };
    // A menu bar command acts on the app's key window, the user's
    // while they work in another window of it (#110).
    if let Some(refusal) = shared_app::menu_bar_refusal(window.target, &action, &item, cx).await {
        return Err(refusal);
    }
    // Held through the press and the focus after it: another session's
    // keys or click can't move the app's key window in between.
    let menu_turn = if menu_item {
        Some(app_turn(core, id, window.target.pid, What::Menu, cx).await?)
    } else {
        None
    };
    before_action(id, window.target, &action, &forwarder, cx).await?;
    let action_note = match act(
        core,
        id,
        window.target,
        &action,
        opens_menu,
        &element,
        p.string("value"),
        forwarder.clone(),
        cx,
    )
    .await
    {
        // Only the user's front app refused it, before anything was sent:
        // it waits in the Input Queue as a click at the element's center
        // (#219). Element numbers go stale, so the click holds a point.
        Err(e) if e.code == "front_blocked" => {
            drop(menu_turn);
            return menu.queue_blocked_click(&action, e, cx).await;
        }
        other => other?,
    };
    // Typing after focusing a field, or pressing in a window, goes
    // to that window, as it would after a click there.
    if matches!(action.as_str(), "focus" | "set_value" | "press") && !forwarder.agent_stopped() {
        forwarder.focus(window.target).await;
    }
    drop(menu_turn);
    if forwarder.agent_stopped() {
        return Err(ControlError::takeover(format!(
            "the user took over display {id} during {action}, and nothing more was sent; the action may already have taken effect. Call wait_for_control to wait until they hand it back."
        )));
    }
    if let Some(note) = menu_note.map(String::from).or(action_note) {
        return Ok(Arm::Early(reply(json!({ "note": note }))));
    }
    Ok(Arm::Finish(Ok(json!({}))))
}

/// Look up a numbered element without clamping negative indices onto element `0`.
pub(super) fn lookup_numbered<T: Clone + Eq + std::hash::Hash>(
    numbers: &numbers::Numbers<T>,
    index: i64,
) -> (Option<T>, bool) {
    usize::try_from(index).ok().map_or((None, false), |idx| {
        (numbers.get(idx).cloned(), numbers.issued(idx))
    })
}

/// The element the agent numbered, checked to be in the window still.
async fn numbered_element(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    index: i64,
    cx: &mut AsyncApp,
) -> Result<ax::Element, ControlError> {
    let element = core.read_with(cx, |c, _| {
        c.elements
            .get(&(id, target.window_id))
            .map(|n| lookup_numbered(n, index))
    });
    let element = match element {
        None => {
            return Err(ControlError::invalid(
                "call get_window_state for this window first",
            ));
        }
        Some((None, true)) => {
            return Err(ControlError::not_found(format!(
                "element {index} is no longer in the window; call get_window_state again"
            )));
        }
        Some((None, false)) => {
            return Err(ControlError::not_found(format!(
                "no element {index}; call get_window_state again"
            )));
        }
        Some((Some(element), _)) => element,
    };
    let current = ax::Sendable(element.clone());
    match off(cx, move || ax::belongs(current.get(), target, true)).await {
        Some(true) => Ok(element),
        Some(false) => Err(ControlError::not_found(format!(
            "element {index} is no longer in this window; call get_window_state again"
        ))),
        None => Err(ControlError::failed(
            "the app didn't answer accessibility in time; it may be busy. Nothing was done; try again shortly",
        )),
    }
}

/// The items a menu bar title lists, numbered for the agent.
async fn menu_bar_items(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    element: &ax::Element,
    cx: &mut AsyncApp,
) -> Option<String> {
    let item = ax::Sendable(element.clone());
    let menu = cx
        .background_executor()
        .spawn(async move { ax::menu_items(item.get(), 0) })
        .await?;
    Some(core.update(cx, |c, _| {
        let numbers = c.elements.entry((id, target.window_id)).or_default();
        numbers::relabel(&menu.tree, &numbers.extend(menu.elements))
    }))
}

/// `read_text`: the element's value and selected text.
async fn read_text(element: &ax::Element, cx: &mut AsyncApp) -> Reply {
    let item = ax::Sendable(element.clone());
    let (value, selected) = cx
        .background_executor()
        .spawn(async move {
            let e = item.get();
            (
                ax::string_attribute(e, "AXValue"),
                ax::string_attribute(e, "AXSelectedText"),
            )
        })
        .await;
    if value.is_none() && selected.is_none() {
        return Err(ControlError::not_found("the element has no text to read"));
    }
    reply(json!({ "text": value, "selected": selected.filter(|s| !s.is_empty()) }))
}

/// `realInput` of an element action: only a press may carry it.
fn real_input_param(p: &Args<'_>, action: &str) -> Result<Option<bool>, ControlError> {
    let real_input = match p.0.get("realInput") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err(ControlError::invalid("realInput must be true or false")),
    };
    if real_input.is_some() && action != "press" {
        return Err(ControlError::invalid(
            "real_input applies to press on a menu item of an Electron app's menu bar",
        ));
    }
    Ok(real_input)
}

/// What an action does before it goes out: remember the user's window of
/// the app, and note the app's own activation.
async fn before_action(
    id: DisplayId,
    target: WindowTarget,
    action: &str,
    forwarder: &crate::mac::input::Forwarder,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    if matches!(action, "focus" | "set_value" | "press") {
        if forwarder.agent_stopped() {
            return Err(ControlError::takeover(format!(
                "the user took over display {id} during {action}, and nothing was sent. Call wait_for_control to wait until they hand it back."
            )));
        }
        forwarder.remember_user_window(target.pid).await;
    }
    // A press or focus may make the app activate itself (#466). Its list of
    // windows asks WindowServer, off the main thread.
    let pid = target.pid;
    off(cx, move || crate::mac::launch_front::note_input(pid)).await;
    // A press or show_menu may open a menu, which takes the user's keys
    // while it is open (`menu_guard`).
    if matches!(action, "press" | "click" | "show_menu") {
        crate::mac::menu_guard::after_input(pid);
    }
    Ok(())
}

/// A press on an element: whether it is a menu item, and what that means.
struct MenuAsk<'a> {
    core: &'a Entity<Core>,
    connection: u64,
    id: DisplayId,
    p: &'a Args<'a>,
    target: WindowTarget,
    element: &'a ax::Element,
    real_input: Option<bool>,
}

/// What a press that goes on makes of its element.
struct MenuPress {
    /// A menu item, whose press takes the app's turn.
    item: bool,
    /// A button that opens a menu.
    opens_menu: bool,
    /// What the agent hears about Electron menus.
    note: Option<&'static str>,
}

impl MenuAsk<'_> {
    /// Reads what the element is. Break: the press goes through the Input
    /// Queue as a real click instead.
    async fn press(&self, cx: &mut AsyncApp) -> Result<ControlFlow<Arm, MenuPress>, ControlError> {
        let Self {
            core,
            connection,
            id,
            p,
            target,
            element,
            real_input,
            ..
        } = *self;
        let item = ax::Sendable(element.clone());
        let pid = target.pid;
        let (press, path, menu_button) = off(cx, move || {
            let e = item.get();
            let role = ax::string_attribute(e, "AXRole");
            if role.as_deref() != Some("AXMenuItem") {
                let button = role
                    .as_deref()
                    .is_some_and(agent_screen_model::shared_app::may_open_menu);
                return (None, None, button);
            }
            let electron = app::is_electron(pid);
            let path = electron
                .then(|| ax::menu_bar_path(e))
                .flatten()
                .filter(|(owner, _)| *owner == pid)
                .map(|(_, path)| path);
            let enabled = ax::attribute(e, "AXEnabled")
                .and_then(|v| {
                    v.downcast_ref::<objc2_core_foundation::CFBoolean>()
                        .map(objc2_core_foundation::CFBoolean::as_bool)
                })
                .unwrap_or(true);
            let press = agent_screen_model::menu_press::Press {
                in_menu_bar: path.is_some() && enabled,
                apple_menu: path
                    .as_ref()
                    .and_then(|p| p.first())
                    .is_some_and(|(index, _)| *index == 0),
                electron,
                editing: electron && ax::editing(target),
                real_input,
            };
            (Some((press, app::is_vs_code_based(pid))), path, false)
        })
        .await;
        let item_pressed = press.is_some();
        if let (Some((press, _)), Some(path)) = (press, &path)
            && press.route() == agent_screen_model::menu_press::Route::RealClick
        {
            let path = path.clone();
            return Ok(ControlFlow::Break(Arm::Early(
                queued_menu_press(core, connection, id, p, target, path, cx).await,
            )));
        }
        // While a real click on the item waits or runs, a press
        // through accessibility would choose it a second time.
        if let Some(path) = &path {
            let operation = menu_operation(target, path);
            let outstanding = core.read_with(cx, |c, _| {
                c.input_queue.owner(id, connection).is_ok_and(|owner| {
                    c.input_queue.queue.requests().any(|r| {
                        r.owner == owner && r.operation == operation && !r.status.terminal()
                    })
                })
            });
            if outstanding {
                return Err(ControlError::invalid(
                    "a real click on this menu item still waits for the user's approval or runs; use input_queue to withdraw it before pressing the item through accessibility",
                ));
            }
        }
        if real_input == Some(true) {
            return Err(ControlError::invalid(
                "real_input applies to press on an enabled menu item of an Electron app's own menu bar, not the Apple menu",
            ));
        }
        let note = press
            .filter(|(press, _)| press.electron)
            .map(|(_, vs_code)| {
                if vs_code {
                    VS_CODE_MENU_NOTE
                } else {
                    ELECTRON_MENU_NOTE
                }
            });
        Ok(ControlFlow::Continue(MenuPress {
            item: item_pressed,
            opens_menu: menu_button,
            note,
        }))
    }
}

impl MenuAsk<'_> {
    /// Only the user's front app refused the action, before anything was
    /// sent: it waits in the Input Queue as a click at the element's center
    /// (#219). Element numbers go stale, so the click holds a point.
    async fn queue_blocked_click(
        &self,
        action: &str,
        refused: ControlError,
        cx: &mut AsyncApp,
    ) -> Result<Arm, ControlError> {
        let Self {
            core,
            connection,
            id,
            p,
            target,
            element,
            ..
        } = *self;
        let params = match element_click(core, id, target, action, element, p, cx).await {
            Ok(params) => params,
            Err(None) => return Err(ControlError::failed(refused.message)),
            Err(Some(why)) => {
                return Err(ControlError::failed(format!(
                    "{}. It can't wait for the user to leave the app either: {why}.",
                    refused.message.trim_end_matches('.')
                )));
            }
        };
        Ok(Arm::Early(
            crate::control::front_queue::queue_if_blocked(
                core,
                connection,
                "click",
                &Args(&params),
                Err(refused),
                Some(element_operation(p)),
                cx,
            )
            .await,
        ))
    }
}

/// The windows a queued element action's click may go to (`element_click`):
/// None for an agent's own click, which goes wherever its point is.
pub(in crate::control) fn own_windows(p: &Args<'_>) -> Option<Vec<u32>> {
    let own = p.0.get("ownWindows")?.as_array()?;
    Some(
        own.iter()
            .filter_map(|w| w.as_u64().and_then(|w| u32::try_from(w).ok()))
            .collect(),
    )
}

/// What names an element action in the Input Queue, so the same call
/// again finds the click it waits as (`front_queue::rejoin`).
pub(super) fn element_operation(p: &Args<'_>) -> String {
    let field = |key: &str| p.0.get(key).cloned().unwrap_or(Value::Null);
    let call = json!({
        "displayId": field("displayId"),
        "windowId": field("windowId"),
        "element": field("element"),
        "action": field("action"),
        "value": field("value"),
        "realInput": field("realInput"),
    });
    format!("elementAction {call}")
}

/// What is at an element's center: the window there, by the window its
/// panels belong to, must be the requested one or the element's own, as a
/// sheet of it, for a click to stand for its press. With the element's own
/// windows, which the click checks again as it goes out.
pub(super) async fn element_center(
    element: &ax::Element,
    window: WindowTarget,
    center: Option<(f64, f64)>,
    cx: &mut AsyncApp,
) -> (Center, Vec<u32>) {
    let e = ax::Sendable(element.clone());
    let (at_center, enclosing) = off(cx, move || {
        (
            center.and_then(|c| crate::mac::input::host_at(c).map(|(w, _)| w.window_id)),
            ax::enclosing_window_id(e.get()),
        )
    })
    .await;
    let own: Vec<u32> = [Some(window.window_id), enclosing]
        .into_iter()
        .flatten()
        .collect();
    (Center::of(center.is_some(), at_center, &own), own)
}

/// Why a click at an element's center can't reach it.
pub(super) fn unreachable_center(at: Center) -> &'static str {
    match at {
        Center::OffDisplay => {
            "its center is not on the display. Call scroll_into_view on it, then get_window_state, and try again"
        }
        Center::NoWindow => {
            "no window that takes a click is at its center. Take a screenshot and get_window_state before you retry"
        }
        Center::Covered | Center::Window => {
            "another window covers its center, and the click would land there. Move that window or close it, then try again"
        }
    }
}

/// The `click` call an element action stands for, to wait in the Input
/// Queue: at the element's center, in screenshot pixels, with its button
/// and count. The queue keeps the window at that point and runs the click
/// only while it is still there, so that window must be the element's
/// own (`Center`). Err(None) for an action that is no click, Err(Some)
/// with why the click can't reach the element.
async fn element_click(
    core: &Entity<Core>,
    id: DisplayId,
    window: WindowTarget,
    action: &str,
    element: &ax::Element,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Params, Option<String>> {
    let (button, count) = match action {
        "press" | "click" => ("left", 1),
        "double_click" => ("left", 2),
        "right_click" => ("right", 1),
        _ => return Err(None),
    };
    let e = ax::Sendable(element.clone());
    let bounds = cg::display_bounds(id);
    let center = off(cx, move || ax::frame(e.get()))
        .await
        .map(|f| f.mid())
        .filter(|c| bounds.contains(*c));
    let (at, own) = element_center(element, window, center, cx).await;
    let (Center::Window, Some((x, y))) = (at, center) else {
        return Err(Some(unreachable_center(at).to_string()));
    };
    let scale = display_scale(core, id, cx);
    let mut params = Params::new();
    params.insert("displayId".into(), json!(id));
    // Unrounded, so the point maps back to the element's center itself.
    params.insert("x".into(), json!((x - bounds.x) * scale));
    params.insert("y".into(), json!((y - bounds.y) * scale));
    params.insert("button".into(), json!(button));
    params.insert("count".into(), json!(count));
    // The queue keeps the window at the point only if it is one of these,
    // and the click goes out only to one of them (`own_windows`).
    params.insert("ownWindows".into(), json!(own));
    if let Some(key) = p.0.get("sessionKey") {
        params.insert("sessionKey".into(), key.clone());
    }
    if let Some(purpose) = p.0.get("purpose") {
        params.insert("purpose".into(), purpose.clone());
    }
    if let Some(expect_secs) = p.0.get("expectSeconds") {
        params.insert("expectSeconds".into(), expect_secs.clone());
    }
    Ok(params)
}

pub(super) async fn window_on(
    core: &Entity<Core>,
    id: DisplayId,
    p: &Args<'_>,
    cx: &AsyncApp,
) -> Result<windows::Window, ControlError> {
    let window = p
        .int("windowId")
        .ok_or_else(|| ControlError::invalid("windowId is required"))?;
    let user = is_user_display(core, id, cx);
    let (found, presence) = off(cx, move || {
        let list = if user {
            windows::on_user_display(id)
        } else {
            windows::on_display(id)
        };
        let found = list
            .into_iter()
            .find(|w| i64::from(w.target.window_id) == window);
        // A window the display listed that shows nowhere now may still be
        // open: say why, and what to ask the user. Asked only when it isn't
        // on the display; any other window id stays a plain not_found.
        let presence = match (&found, u32::try_from(window)) {
            (None, Ok(w)) if !user => {
                windows::seen_on(id, w).map(|seen| windows::presence(id, seen.target))
            }
            _ => None,
        };
        (found, presence)
    })
    .await;
    if let Some(found) = found {
        return Ok(found);
    }
    match presence.and_then(|p| p.advice(window, id)) {
        Some(advice) => Err(ControlError::off_screen(advice)),
        None => Err(ControlError::not_found(format!(
            "no window {window} on display {id}; see list_windows"
        ))),
    }
}

/// Optional traversal scope is strict even on the raw control socket.
pub(super) fn read_scope(p: &Args<'_>) -> Result<agent_screen_model::tree::Scope, ControlError> {
    let number = |key: &str| match p.0.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| ControlError::invalid(format!("{key} must be a non-negative integer"))),
    };
    Ok(agent_screen_model::tree::Scope {
        root: number("root")?,
        max_depth: number("maxDepth")?,
    })
}

/// A number retained from this window, checked against its live AX parent
/// chain. Failure is an invalid root, never a claim that the window closed.
pub(super) async fn read_root(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    root: Option<usize>,
    cx: &mut AsyncApp,
) -> Result<Option<ax::Sendable>, ControlError> {
    let Some(number) = root else { return Ok(None) };
    let element = core.read_with(cx, |c, _| {
        c.elements.get(&(id, target.window_id)).and_then(|numbers| numbers.get(number)).cloned()
    }).ok_or_else(|| ControlError::invalid(format!(
        "root element {number} is unavailable in this window; call get_window_state without root and with a small max_depth to find it"
    )))?;
    let retained = ax::Sendable(element.clone());
    match off(cx, move || ax::belongs(retained.get(), target, false)).await {
        Some(true) => {}
        Some(false) => {
            return Err(ControlError::invalid(format!(
                "root element {number} no longer belongs to this window; call get_window_state without root to find it again"
            )));
        }
        None => {
            return Err(ControlError::failed(
                "the app didn't answer accessibility in time; it may be busy. Nothing was done; try again shortly",
            ));
        }
    }
    Ok(Some(ax::Sendable(element)))
}
