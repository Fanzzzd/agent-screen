//! Reads accessibility trees and routes actions on numbered elements.

pub(super) mod act;
mod insert_text;
mod join;
pub(super) mod stale;
mod values_adapter;
pub(super) mod watch;

use self::act::{ELECTRON_MENU_NOTE, VS_CODE_MENU_NOTE, act, menu_bar_items};
use self::join::{Asked, RIGHT_CLICK};
use self::stale::{Gate, numbered_element, read_root};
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
    let super::wire::WindowStateParams {
        scope, want_image, ..
    } = super::wire::window_state_params(p)?;
    let id = display(core, p, false, cx)?;
    let binding = display_binding(core, id, cx);
    let window = window_on(core, id, p, cx).await?;
    let target = window.target;
    if binding.kind == crate::model::DisplayKind::User {
        verify_user_display_window_read(core, &binding, target, cx).await?;
    }
    let root = read_root(core, id, target, scope.root, cx).await;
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
    let epoch = core.update(cx, |c, _| c.numbers(id, target.window_id).epoch());
    let capture_window = want_image && root.is_ok();
    let walk_task = cx.background_executor().spawn(async move {
        let res = root
            .map_err(|_| ax::SnapshotError::RootUnavailable)
            .and_then(|root| {
                ax::snapshot(target, origin, scale, root.map(|r| r.0), scope.max_depth)
            });
        (res, started.elapsed(), app::bundle_id(target.pid))
    });
    let shot = async {
        if !capture_window {
            return None;
        }
        off(cx, move || {
            screenshot::window(target, size).map(|shot| encode_shot(&shot))
        })
        .await
        .ok()
    };
    let ((snapshot, walked, bundle), shot) = futures::future::join(walk_task, shot).await;
    if snapshot.is_err() && !off(cx, || crate::mac::permissions::status().ready()).await {
        return Err(ControlError::with_code(
            "permission",
            "window read permission changed",
        ));
    }
    if binding.kind == crate::model::DisplayKind::User {
        verify_user_display_window_read(core, &binding, target, cx).await?;
    } else if (snapshot.is_err() || (capture_window && shot.is_none()))
        && window_on(core, id, p, cx).await?.target != target
    {
        return Err(ControlError::failed("the window changed during the read"));
    }
    if display_binding(core, id, cx) != binding {
        return Err(super::displays::lifetime::ended_during_lifetime(
            core,
            id,
            Some((binding.kind, binding.lifetime)),
            cx,
        ));
    }
    let mut result = shot.map_or_else(|| json!({}), super::screenshot::EncodedShot::into_json);
    result["window"] = in_shot(window.json(), scale);
    // The window's app and its App Note (ADR 0037): the MCP server shows
    // the note once per session.
    if let Some(bundle) = bundle {
        if let Some(note) = crate::state::store().app_note(&bundle) {
            result["appNote"] = note.to_json();
        }
        result["window"]["bundleId"] = Value::String(bundle);
    }
    let mut snapshot = match snapshot {
        Ok(snapshot) => snapshot,
        Err(ax::SnapshotError::WindowUnavailable)
            if scope.root.is_none() && result.get("data").is_some() =>
        {
            result["treeError"] = json!("the window did not answer Accessibility");
            add_strayed(core, id, &mut result, cx);
            return Ok(result);
        }
        Err(ax::SnapshotError::WindowUnavailable) => {
            return Err(ControlError::with_code(
                "tree_unavailable",
                "the app did not answer Accessibility in time",
            ));
        }
        Err(ax::SnapshotError::RootUnavailable) => {
            return Err(ControlError::with_code(
                "tree_unavailable",
                "the root element no longer belongs to this window; call get_window_state without root to find it again",
            ));
        }
    };
    let count = snapshot.elements.len();
    let complete =
        scope.root.is_none() && snapshot.completeness.is_complete() && !snapshot.depth_limited;
    let tree = core.update(cx, |c, _| {
        let numbers = c.numbers(id, target.window_id);
        let given = numbers.refresh(std::mem::take(&mut snapshot.elements), complete);
        numbers.saw(&snapshot.shown(&given), snapshot.title.as_deref(), epoch);
        numbers::relabel(&snapshot.tree, &given)
    });
    tracing::debug!(
        "windowState {}: {count} elements in {} ms, picture by {} ms",
        target.window_id,
        walked.as_millis(),
        started.elapsed().as_millis()
    );
    result["tree"] = json!(tree);
    result["elements"] = json!(count);
    result["truncated"] = json!(snapshot.completeness.is_truncated());
    let truncation_reasons = snapshot.completeness.wire_tags();
    if !truncation_reasons.is_empty() {
        result["truncationReasons"] = json!(truncation_reasons);
    }
    result["depthLimited"] = json!(snapshot.depth_limited);
    result["root"] = json!(scope.root);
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
    if let Some(note) = crate::state::store().app_note(&bundle) {
        reply.insert("appNote".into(), note.to_json());
    }
    reply.insert("bundleId".into(), json!(bundle));
}

pub(super) async fn element_action(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Arm, ControlError> {
    let scope = super::wire::read_scope(p)?;
    let id = if super::wire::reads_element(p) {
        super::displays::lifetime::acting_display(core, p, cx)?
    } else {
        input_display(core, p, cx).await?
    };
    // Bind display kind, lifetime, session ownership, and Forwarder BEFORE any
    // await so detaching or tearing down the display mid-call stops this
    // handle instead of letting a later lookup fabricate a fresh unstopped one.
    let binding = display_binding(core, id, cx);
    let forwarder = core.update(cx, |c, _| c.forwarder(id));
    let epoch = forwarder.takeover_epoch();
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
    let super::wire::ElementActionBody {
        element: index,
        action,
        value: body_value,
    } = super::wire::element_action_body(p)?;
    let asked = Asked {
        window: window.target.window_id,
        index,
        action: &action,
        value: body_value.as_deref(),
        real_input: matches!(super::wire::real_input_param(p, &action), Ok(Some(true))),
    };
    if let Some(reply) = asked.rejoin(core, connection, &binding, p, cx).await {
        return Ok(Arm::Early(reply));
    }
    let named = numbered_element(core, id, window.target, index, cx).await?;
    let element = named.element();
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        return Ok(Arm::Early(
            user_element_action(
                core,
                connection,
                &binding,
                p,
                window.target,
                &action,
                &named,
                body_value,
                cx,
            )
            .await,
        ));
    }
    // A menu bar title lists its items rather than opening a menu
    // on the user's own menu bar.
    if matches!(action.as_str(), "press" | "click" | "show_menu")
        && let Some(out) = menu_bar_items(core, id, window.target, element, cx).await
    {
        return Ok(Arm::Early(reply(out)));
    }
    // Beside the user's window of the same app, a menu would open
    // in their front app and take their keyboard (#110).
    let item = ax::Sendable(element.clone());
    if let Some(refusal) = shared_app::element_refusal(window.target, &action, &item, cx).await {
        return Err(refusal);
    }
    if action == "read_text" {
        return Ok(Arm::Early(read_text(element, cx).await));
    }
    // Electron takes a menu item pressed through accessibility for
    // its shortcut: AppKit runs the press with no current event, and
    // Electron reads only a mouse event as a click (#39). An item of
    // its menu bar goes through the Input Queue as a real click
    // while a text field has focus, where apps ignore shortcuts, or
    // when the agent asks with real_input.
    let real_input = super::wire::real_input_param(p, &action)?;
    // A press on a menu item takes the app's turn (ADR 0030).
    let menu = MenuAsk {
        core,
        connection,
        id,
        p,
        target: window.target,
        named: &named,
        real_input,
    };
    let menu_press = match menu.route(&action, &binding, cx).await? {
        ControlFlow::Break(arm) => return Ok(arm),
        ControlFlow::Continue(press) => press,
    };
    // A menu bar command acts on the app's key window, the user's
    // while they work in another window of it (#110).
    if let Some(refusal) = shared_app::menu_bar_refusal(window.target, &action, &item, cx).await {
        return Err(refusal);
    }
    menu.run(&action, body_value, menu_press, (&forwarder, epoch), cx)
        .await
}

pub(super) async fn read_element_text(
    element: &ax::Element,
    cx: &mut AsyncApp,
) -> (Option<String>, Option<String>) {
    let item = ax::Sendable(element.clone());
    off(cx, move || {
        let e = item.get();
        (
            ax::string_attribute(e, "AXValue"),
            ax::string_attribute(e, "AXSelectedText"),
        )
    })
    .await
}

pub(super) fn format_read_text(value: Option<&str>, selected: Option<&str>) -> Reply {
    if value.is_none() && selected.is_none() {
        return Err(ControlError::not_found("the element has no text to read"));
    }
    reply(json!({ "text": value, "selected": selected.filter(|s| !s.is_empty()) }))
}

async fn read_text(element: &ax::Element, cx: &mut AsyncApp) -> Reply {
    let (value, selected) = read_element_text(element, cx).await;
    format_read_text(value.as_deref(), selected.as_deref())
}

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
    off(cx, move || crate::mac::launch_front::note_input(pid, true)).await;
    // A press or show_menu may open a menu, which takes the user's keys
    // while it is open (`menu_guard`).
    if matches!(action, "press" | "click" | "show_menu") {
        crate::mac::menu_guard::after_input(pid);
    }
    Ok(())
}

fn lost_menu_item(place: &ax::MenuPlace) -> &'static str {
    match place {
        ax::MenuPlace::Unanswered => shared_app::MENU_UNANSWERED,
        _ => shared_app::MENU_ITEM_STALE,
    }
}

struct MenuAsk<'a> {
    core: &'a Entity<Core>,
    connection: u64,
    id: DisplayId,
    p: &'a Args<'a>,
    target: WindowTarget,
    named: &'a ax::Named,
    real_input: Option<bool>,
}

struct MenuPress {
    /// A menu item, whose press takes the app's turn.
    item: bool,
    /// A button that opens a menu.
    opens_menu: bool,
    /// What the agent hears about Electron menus.
    note: Option<&'static str>,
}

impl MenuAsk<'_> {
    /// Runs the action through accessibility or a posted click, for as long
    /// as the element is what the agent saw and `epoch`, the forwarder's
    /// Takeover epoch as the call began, lasts.
    async fn run(
        &self,
        action: &str,
        value: Option<String>,
        press: MenuPress,
        (forwarder, epoch): (&crate::mac::input::Forwarder, u64),
        cx: &mut AsyncApp,
    ) -> Result<Arm, ControlError> {
        let Self {
            core,
            id,
            target,
            named,
            ..
        } = *self;
        // Held through the press and the focus after it: another session's
        // keys or click can't move the app's key window in between.
        let menu_turn = if press.item {
            Some(app_turn(core, id, target.pid, What::Menu, cx).await?)
        } else {
            None
        };
        before_action(id, target, action, forwarder, cx).await?;
        let traffic = core.update(cx, |c, _| c.traffic(id));
        let gate = Gate::new(named.clone(), id, action, forwarder.clone(), epoch, traffic);
        let action_note =
            match act(core, id, target, action, press.opens_menu, &gate, value, cx).await {
                // Only the user's front app refused it, before anything was sent:
                // it waits in the Input Queue as a click at the element's center
                // (#219), which looks at the element again as it goes out.
                Err(e) if e.code == "front_blocked" => {
                    drop((menu_turn, gate));
                    return self.queue_blocked_click(action, e, cx).await;
                }
                other => other?,
            };
        // Typing after focusing a field, or pressing in a window, goes
        // to that window, as it would after a click there.
        if matches!(action, "focus" | "set_value" | "press") && !gate.taken() {
            forwarder.focus(target).await;
        }
        drop(menu_turn);
        if forwarder.agent_stopped() {
            return Err(ControlError::takeover(format!(
                "the user took over display {id} during {action}, and nothing more was sent; the action may already have taken effect. Call wait_for_control to wait until they hand it back."
            )));
        }
        if let Some(note) = press.note.map(String::from).or(action_note) {
            return Ok(Arm::Early(reply(json!({ "note": note }))));
        }
        Ok(Arm::Finish(Ok(json!({}))))
    }
}

impl MenuAsk<'_> {
    async fn route(
        &self,
        action: &str,
        binding: &super::user_display::DisplayBinding,
        cx: &mut AsyncApp,
    ) -> Result<ControlFlow<Arm, MenuPress>, ControlError> {
        match action {
            "press" => self.press(cx).await,
            "right_click" if self.real_input == Some(true) => {
                self.right_click(binding, cx).await.map(ControlFlow::Break)
            }
            _ => Ok(ControlFlow::Continue(MenuPress {
                item: false,
                opens_menu: action == "show_menu",
                note: None,
            })),
        }
    }

    async fn press(&self, cx: &mut AsyncApp) -> Result<ControlFlow<Arm, MenuPress>, ControlError> {
        let Self {
            core,
            connection,
            id,
            p,
            target,
            named,
            real_input,
            ..
        } = *self;
        let item = ax::Sendable(named.element().clone());
        let pid = target.pid;
        let (press, path, menu_button) = off(cx, move || {
            let e = item.get();
            let role = match ax::try_string_attribute(e, "AXRole") {
                Ok(None) if real_input == Some(true) => {
                    return Err(shared_app::MENU_UNANSWERED);
                }
                Err(why) if real_input == Some(true) => {
                    return Err(lost_menu_item(&ax::MenuPlace::unread(why)));
                }
                role => role.ok().flatten(),
            };
            if role.as_deref() != Some("AXMenuItem") {
                let button = role
                    .as_deref()
                    .is_some_and(agent_screen_model::shared_app::may_open_menu);
                return Ok((None, None, button));
            }
            let electron = app::is_electron(pid);
            let path = if electron {
                match ax::menu_place(e) {
                    ax::MenuPlace::InBar(owner, path) if owner == pid => Some(path),
                    ax::MenuPlace::InBar(..) | ax::MenuPlace::Elsewhere => None,
                    lost => return Err(lost_menu_item(&lost)),
                }
            } else {
                None
            };
            let press = agent_screen_model::menu_press::Press {
                in_menu_bar: path.is_some(),
                apple_menu: path
                    .as_ref()
                    .is_some_and(agent_screen_model::menu_press::MenuPath::is_apple_menu),
                electron,
                enabled: ax::menu_item_enabled(e).unwrap_or(true),
                editing: electron && ax::editing(target),
                real_input,
            };
            Ok((Some((press, app::is_vs_code_based(pid))), path, false))
        })
        .await
        .map_err(ControlError::failed)?;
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
                "real_input applies to press on a menu item of an Electron app's own menu bar, not the Apple menu",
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
    async fn click_center(
        &self,
        cx: &mut AsyncApp,
    ) -> Result<((f64, f64), Vec<u32>), &'static str> {
        let element = self.named.element();
        let e = ax::Sendable(element.clone());
        let bounds = cg::display_bounds(self.id);
        let center = off(cx, move || ax::frame(e.get()))
            .await
            .map(|f| f.mid())
            .filter(|c| bounds.contains(*c));
        let (at, own) = element_center(element, self.target, center, cx).await;
        let (Center::Window, Some(point)) = (at, center) else {
            return Err(unreachable_center(at));
        };
        super::input::check_pointer_bounds(bounds, cg::display_bounds(self.id), point)
            .map_err(|_| "the display moved while locating the element. Nothing was sent. Call get_window_state again")?;
        Ok((point, own))
    }

    async fn right_click(
        &self,
        binding: &super::user_display::DisplayBinding,
        cx: &mut AsyncApp,
    ) -> Result<Arm, ControlError> {
        let (point, own) = self.click_center(cx).await.map_err(ControlError::failed)?;
        let id = self.id;
        super::input::ensure_still_acting(
            self.core,
            id,
            Some(binding.lifetime),
            "while locating the element",
            cx,
        )?;
        super::input::outside_menu_bar(id, point)?;
        Ok(Arm::Early(
            super::queue::gestures::queued_click(
                self.core,
                self.connection,
                id,
                Some((binding.kind, binding.lifetime)),
                point,
                RIGHT_CLICK,
                crate::keychord::Modifiers::default(),
                Some((self.named.clone(), own)),
                self.p,
                cx,
            )
            .await,
        ))
    }

    /// Only the user's front app refused the action, before anything was
    /// sent: it waits in the Input Queue as a click at the element's center
    /// (#219), and takes the element along to look at it again.
    async fn queue_blocked_click(
        &self,
        action: &str,
        refused: ControlError,
        cx: &mut AsyncApp,
    ) -> Result<Arm, ControlError> {
        let (button, count) = match action {
            "press" | "click" => ("left", 1),
            "double_click" => ("left", 2),
            "right_click" => ("right", 1),
            _ => return Err(refused),
        };
        let ((x, y), own) = self.click_center(cx).await.map_err(|why| {
            ControlError::failed(format!(
                "{}. It can't wait for the user to leave the app either: {why}.",
                refused.message.trim_end_matches('.')
            ))
        })?;
        let (core, id, p) = (self.core, self.id, self.p);
        let bounds = cg::display_bounds(id);
        let scale = display_scale(core, id, cx);
        let mut params = Params::from_iter([
            ("displayId".into(), json!(id)),
            ("x".into(), json!((x - bounds.x) * scale)),
            ("y".into(), json!((y - bounds.y) * scale)),
            ("button".into(), json!(button)),
            ("count".into(), json!(count)),
            ("ownWindows".into(), json!(own)),
        ]);
        super::wire::copy_element_click_context(p, &mut params);
        Ok(Arm::Early(
            crate::control::front_queue::queue_if_blocked(
                core,
                self.connection,
                agent_screen_model::input_queue::FrontMethod::Click,
                &Args::new(&params),
                Err(refused),
                Some((super::wire::element_operation(p), self.named.clone())),
                cx,
            )
            .await,
        ))
    }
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

pub(super) async fn window_on(
    core: &Entity<Core>,
    id: DisplayId,
    p: &Args<'_>,
    cx: &AsyncApp,
) -> Result<windows::Window, ControlError> {
    let window = super::wire::window_id_arg(p)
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
