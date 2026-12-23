//! Physical User Display attachment and authorization (ADR 0032).

use super::displays::lifetime::ended_error;
use super::elements::stale::stale_loan;
use super::elements::{format_read_text, read_element_text};
use super::queue::{
    ended_unrun, mode_note, stopped_midway, submit_with_intent, wait_submitted_request,
};
use super::{Args, reply};
use crate::control::off;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::{app, ax, cg, windows};
use crate::model::{DEFAULT_SIZE, DisplayId, EndReason, Owner, WindowTarget, shot_scale};
use agent_screen_model::direct_input::EndpointPids;
use agent_screen_model::input_queue::{Owner as QueueOwner, RequestId};
use agent_screen_model::real_click;
use gpui::{AsyncApp, Entity};
use objc2::MainThreadMarker;
use serde_json::{Value, json};

/// Whether `id` is an attached physical User Display (ADR 0032).
pub(super) fn is_user_display(core: &Entity<Core>, id: DisplayId, cx: &AsyncApp) -> bool {
    core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .is_some_and(agent_screen_model::model::Display::is_user_display)
    })
}

/// Logical point size of display `id`: live bounds for physical User Displays
/// (which may change resolution/scaling), recorded size for virtual displays.
pub(super) fn display_size(core: &Entity<Core>, id: DisplayId, cx: &AsyncApp) -> (f64, f64) {
    if is_user_display(core, id, cx) {
        let bounds = cg::display_bounds(id);
        if bounds.width > 0.0 && bounds.height > 0.0 {
            return (bounds.width, bounds.height);
        }
    }
    core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.width, d.height)))
        .unwrap_or(DEFAULT_SIZE)
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct DisplayBinding {
    pub(super) id: DisplayId,
    pub(super) kind: crate::model::DisplayKind,
    pub(super) lifetime: u64,
    pub(super) session: Option<String>,
    pub(super) ended: Option<EndReason>,
}

impl DisplayBinding {
    pub(super) fn capture<H>(id: DisplayId, d: &crate::model::Display<H>) -> Self {
        Self {
            id,
            kind: d.kind,
            lifetime: d.lifetime,
            session: d.owner.as_ref().map(|o| o.session_key.clone()),
            ended: d.ended,
        }
    }
}

pub(super) fn display_binding(core: &Entity<Core>, id: DisplayId, cx: &AsyncApp) -> DisplayBinding {
    core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .map(|d| DisplayBinding::capture(id, d))
            .unwrap_or(DisplayBinding {
                id,
                kind: crate::model::DisplayKind::Virtual,
                lifetime: 0,
                session: None,
                ended: None,
            })
    })
}

pub(super) fn live_user_display_guard_in(
    c: &Core,
    binding: &DisplayBinding,
) -> Result<(), ControlError> {
    let still_live = c.displays.get(binding.id).is_some_and(|d| {
        d.is_user_display()
            && d.is_live()
            && d.lifetime == binding.lifetime
            && binding
                .session
                .as_deref()
                .is_none_or(|s| d.session() == Some(s))
    });
    if !still_live {
        let reason = c
            .displays
            .ended_reason_for_lifetime(binding.id, binding.lifetime)
            .unwrap_or(EndReason::Finished);
        return Err(ended_error(
            binding.id,
            crate::model::DisplayKind::User,
            reason,
            true,
        ));
    }
    if !crate::autonomy::user_displays() {
        return Err(ControlError::with_code(
            "disabled",
            "Access to the user's screens was turned off. Tell the user to enable \"Allow agents on your screens\" in Agent Screen Settings, then call use_display again.",
        ));
    }
    Ok(())
}

pub(super) fn live_user_display_guard(
    core: &Entity<Core>,
    binding: &DisplayBinding,
    cx: &AsyncApp,
) -> Result<(), ControlError> {
    core.read_with(cx, |c, _| live_user_display_guard_in(c, binding))
}

/// Re-verify that a physical User Display attachment is still live and that
/// Protected App policy permits reading `pid` (without requiring the window to
/// remain on screen, so `wait_for_change` can still report `windowClosed` /
/// `windowLeft`).
pub(super) async fn authorize_user_display_pid_read(
    core: &Entity<Core>,
    binding: &DisplayBinding,
    pid: i32,
    cx: &AsyncApp,
) -> Result<(), ControlError> {
    live_user_display_guard(core, binding, cx)?;
    let protected = off(cx, move || crate::autonomy::is_protected_pid_raw(pid)).await;
    live_user_display_guard(core, binding, cx)?;
    if let Err(why) = agent_screen_model::direct_input::authorize_user_display_read(
        protected,
        crate::autonomy::unrestricted(),
    ) {
        return Err(ControlError::with_code("blocked", why));
    }
    Ok(())
}

/// Re-verify that a physical User Display attachment is still live (same
/// lifetime and owner), that `target` still sits on that display, and that
/// Protected App policy permits reading it. Called before AND after blocking
/// AX reads so revoked access never caches or returns freshly captured data.
pub(super) async fn verify_user_display_window_read(
    core: &Entity<Core>,
    binding: &DisplayBinding,
    target: WindowTarget,
    cx: &AsyncApp,
) -> Result<(), ControlError> {
    live_user_display_guard(core, binding, cx)?;
    let id = binding.id;
    let (on_screen, protected) = off(cx, move || {
        let on_screen = windows::on_user_display(id)
            .iter()
            .any(|w| w.target == target);
        let protected = crate::autonomy::is_protected_pid_raw(target.pid);
        (on_screen, protected)
    })
    .await;
    live_user_display_guard(core, binding, cx)?;
    if !on_screen {
        return Err(ControlError::not_found(
            "the window is no longer on this User Display",
        ));
    }
    if let Err(why) = agent_screen_model::direct_input::authorize_user_display_read(
        protected,
        crate::autonomy::unrestricted(),
    ) {
        return Err(ControlError::with_code("blocked", why));
    }
    Ok(())
}

/// The app and display point direct input at `at` goes to, while the
/// display is live and takes it.
pub(super) async fn direct_point(
    core: &Entity<Core>,
    binding: &DisplayBinding,
    at: (f64, f64),
    cx: &AsyncApp,
) -> Result<(Option<EndpointPids>, (i64, i64)), ControlError> {
    live_user_display_guard(core, binding, cx)?;
    let pids = hit_user_display_at(at, cx).await?;
    let area = cg::display_bounds(binding.id);
    Ok((pids, real_click::display_point(at, area)))
}

async fn hit_user_display_at(
    at: (f64, f64),
    cx: &AsyncApp,
) -> Result<Option<EndpointPids>, ControlError> {
    let (hit, front_self) = off(cx, move || {
        let me = crate::num::own_pid();
        let hit = cg::user_display_hit_at(at).map(|h| {
            let pids = if h.owner_known {
                Some(crate::loan::resolve_user_display_target(at, h.target).0)
            } else {
                None
            };
            (h, pids)
        });
        (hit, app::frontmost_pid() == Some(me))
    })
    .await;
    match hit {
        Some((h, _)) if h.is_self_ui => Err(ControlError::with_code(
            "blocked",
            "cannot send direct input to Agent Screen's own window",
        )),
        Some((h, Some(pids))) if h.owner_known => Ok(Some(pids)),
        Some(_) => {
            if front_self {
                return Err(ControlError::with_code(
                    "blocked",
                    "cannot send direct input to Agent Screen's own window",
                ));
            }
            if !crate::autonomy::unrestricted() {
                return Err(ControlError::with_code(
                    "blocked",
                    "cannot verify which app owns the menu bar or system area under the point while No restrictions is off",
                ));
            }
            Ok(None)
        }
        None => {
            if !crate::autonomy::unrestricted() {
                return Err(ControlError::with_code(
                    "blocked",
                    "cannot verify which app owns the target under the point while No restrictions is off",
                ));
            }
            Ok(None)
        }
    }
}

pub(super) async fn direct_keyboard_target_pid(
    cx: &AsyncApp,
) -> Result<Option<EndpointPids>, ControlError> {
    let pid = off(cx, app::frontmost_pid).await;
    if pid == Some(crate::num::own_pid()) {
        return Err(ControlError::with_code(
            "blocked",
            "cannot send direct keyboard input to Agent Screen's own window",
        ));
    }
    Ok(pid.map(EndpointPids::host_only))
}

fn physical_display_name(id: DisplayId, main_id: DisplayId) -> String {
    MainThreadMarker::new()
        .and_then(|mtm| app::screen_name(id, mtm))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| {
            if id == main_id {
                "Main Display".into()
            } else {
                format!("Display {id}")
            }
        })
}

fn collect_physical_screens(
    core: &Entity<Core>,
    cx: &AsyncApp,
) -> Vec<agent_screen_model::physical_display::PhysicalScreen> {
    let main_id = cg::main_display();
    cg::physical_displays()
        .into_iter()
        .map(|id| {
            let bounds = cg::display_bounds(id);
            let name = physical_display_name(id, main_id);
            let attached = core.read_with(cx, |c, _| {
                c.displays
                    .get(id)
                    .is_some_and(|d| d.is_user_display() && !d.is_ended())
            });
            agent_screen_model::physical_display::PhysicalScreen {
                id,
                name,
                is_main: id == main_id,
                width: bounds.width,
                height: bounds.height,
                attached,
            }
        })
        .collect()
}

fn screens_json(screens: &[agent_screen_model::physical_display::PhysicalScreen]) -> Vec<Value> {
    screens
        .iter()
        .map(|s| {
            json!({
                "screenId": s.id,
                "name": s.name,
                "isMain": s.is_main,
                "width": crate::num::round_i64(s.width),
                "height": crate::num::round_i64(s.height),
                "attached": s.attached,
            })
        })
        .collect()
}

/// `use_display` while "Allow agents on your screens" is off.
pub(super) fn user_displays_off() -> ControlError {
    ControlError::with_code(
        "disabled",
        "Access to the user's screens is off. Tell the user to enable \"Allow agents on your screens\" in Agent Screen Settings or under Autonomy in the menu bar icon, then call use_display again.",
    )
}

pub(super) async fn use_display(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    if !crate::autonomy::user_displays() {
        return Err(user_displays_off());
    }
    let super::wire::UseScreenParams {
        session_key,
        selector,
        title,
        client,
        purpose,
        expect_secs,
    } = super::wire::use_screen_params(p)?;
    if core.read_with(cx, |c, _| c.closed.contains(&connection)) {
        return Err(ControlError::failed("the connection closed"));
    }
    core.update(cx, |c, _| {
        c.sessions.insert(connection, session_key.clone());
    });
    let screens = collect_physical_screens(core, cx);
    let chosen = agent_screen_model::physical_display::select(&screens, &selector)
        .map_err(|err| {
            if err.is_invalid() {
                ControlError::invalid(err.message())
            } else {
                ControlError::not_found(err.message())
            }
        })?
        .clone();
    let id = chosen.id;
    let name = chosen.name.clone();
    let size = (chosen.width, chosen.height);
    let scale = shot_scale(size);
    let title = title.unwrap_or_else(|| name.clone());
    let owner = Owner {
        session_key,
        client,
        title,
        connection,
    };
    let reused = core
        .update(cx, |c, cx| {
            c.attach_user_display(id, name.clone(), size, owner, purpose, expect_secs, cx)
        })
        .map_err(ControlError::failed)?;
    let updated_screens = collect_physical_screens(core, cx);
    let mode = crate::autonomy::mode();
    Ok(json!({
        "displayId": id,
        "displayKind": "user",
        "name": name,
        "isMain": chosen.is_main,
        "width": crate::num::round_i64(chosen.width),
        "height": crate::num::round_i64(chosen.height),
        "scale": scale,
        "reused": reused,
        "autonomyMode": mode.as_str(),
        "screens": screens_json(&updated_screens),
        "note": "Attached to the user's physical screen. Coordinates cover the full screen including the menu bar and system dialogs. All pointer, keyboard, and mutating act_on_element actions use real input through the Input Queue under Autonomy Mode (Ask prompts the user; Auto runs when hands are at rest; YOLO runs immediately; user movement, key press, or Control-Option-Command-Period stops input). Keyboard input goes to the focused window on this screen; clipboard shortcuts work normally. Input on a macOS prompt or a Protected App waits for the user's Allow on its card in every mode, and that Allow covers that one action; password fields are refused. While the user's No restrictions is on, none of these blocks apply. launch_app, place_window, set_disposition, window_access, request_control, record_display, and left_mouse_down/left_mouse_up are not supported here. Call end_display to detach without closing or moving any window.",
    }))
}

fn checked_intent(
    core: &Entity<Core>,
    binding: &DisplayBinding,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<(Option<String>, Option<u64>), ControlError> {
    let (purpose, expect_secs) = super::wire::turn_intent_arg(p)?;
    live_user_display_guard(core, binding, cx)?;
    Ok((purpose, expect_secs))
}

async fn direct_endpoints(
    drag_to: Option<(f64, f64)>,
    target_pids: Option<EndpointPids>,
    cx: &mut AsyncApp,
) -> (Option<EndpointPids>, bool) {
    off(cx, move || {
        let protected = |pids: Option<EndpointPids>| {
            pids.is_some_and(|p| p.involves(crate::autonomy::is_protected_pid_raw))
        };
        let to_resolved = drag_to
            .and_then(|pt| cg::user_display_hit_at(pt).map(|h| (pt, h)))
            .filter(|(_, h)| h.owner_known)
            .map(|(pt, h)| crate::loan::resolve_user_display_target(pt, h.target));
        let to_pids = to_resolved.map(|(pids, _)| pids);
        let to_protected = to_resolved.is_some_and(|(_, prot)| prot);
        let (_, prompt, _) = crate::mac::activity::live_guards();
        let needs_allow = agent_screen_model::direct_input::needs_user_allow(
            protected(target_pids) || to_protected,
            prompt,
            crate::autonomy::unrestricted(),
        );
        (to_pids, needs_allow)
    })
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "direct input enqueue threads display, session, target PIDs, and action plan"
)]
pub(super) async fn queued_direct_input(
    core: &Entity<Core>,
    connection: u64,
    binding: &DisplayBinding,
    p: &Args<'_>,
    operation: String,
    reason: String,
    target_pids: Option<EndpointPids>,
    action: agent_screen_model::input_queue::DirectAction,
    cx: &mut AsyncApp,
) -> Reply {
    let id = binding.id;
    let element_token = match &action {
        agent_screen_model::input_queue::DirectAction::Element { token, .. } => Some(*token),
        _ => None,
    };
    let release_on_err = |token: Option<u64>| {
        if let Some(token) = token {
            crate::loan::release_direct_element(token);
        }
    };
    let (purpose, expect_secs) = match checked_intent(core, binding, p, cx) {
        Ok(intent) => intent,
        Err(err) => {
            release_on_err(element_token);
            return Err(err);
        }
    };
    let area = cg::display_bounds(id);
    let display_name = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .map(|d| d.name.clone())
            .unwrap_or_else(|| format!("Display {id}"))
    });
    // A Protected App target (a drag's destination included) or a macOS
    // prompt on screen: only the user's Allow on the card runs it.
    let drag_to = match &action {
        agent_screen_model::input_queue::DirectAction::Drag { to, .. } => Some(*to),
        _ => None,
    };
    let (to_pids, needs_allow) = direct_endpoints(drag_to, target_pids, cx).await;
    let plan =
        agent_screen_model::input_queue::Plan::Direct(agent_screen_model::input_queue::Direct {
            area,
            display_name,
            target_pids,
            to_pids,
            action,
            needs_allow,
        });
    let (owner, request) = match core.update(cx, |c, cx| {
        live_user_display_guard_in(c, binding)?;
        let owner = c
            .input_queue
            .owner(id, connection)
            .map_err(ControlError::invalid)?;
        let req = submit_with_intent(
            c,
            id,
            &owner,
            operation,
            reason,
            Some(plan),
            purpose.as_deref(),
            expect_secs,
            cx,
        )
        .map_err(ControlError::invalid)?;
        for tok in c.input_queue.drain_retired_element_tokens() {
            crate::loan::release_direct_element(tok);
        }
        Ok((owner, req))
    }) {
        Ok(pair) => pair,
        Err(err) => {
            release_on_err(element_token);
            return Err(err);
        }
    };
    submitted_direct_input(core, connection, id, (&owner, request), cx).await
}

/// Waits for direct input `request` and says what came of it: of a new one,
/// or of one the same call asked for before.
pub(super) async fn submitted_direct_input(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    (owner, request): (&QueueOwner, RequestId),
    cx: &mut AsyncApp,
) -> Reply {
    let state = wait_submitted_request(core, connection, id, owner, request, cx)
        .await?
        .state;
    let r = &state["requests"][0];
    let ran = direct_input_ran(r, &state)?;
    if ran {
        return reply(json!({
            "route": "real_input",
            "requestId": request,
            "timing": r["timing"],
        }));
    }
    let why = direct_input_stopped(r);
    Err(
        if r["failure"].as_str() == Some(crate::loan::STALE_ELEMENT) {
            stale_loan(why)
        } else {
            ControlError::failed(why)
        },
    )
}

/// Whether the input ran to its end; the error while it waits or when it
/// never had its turn.
fn direct_input_ran(r: &Value, state: &Value) -> Result<bool, ControlError> {
    Ok(match r["state"].as_str() {
        Some("completed") => true,
        _ if stopped_midway(r) => false,
        Some("stopped") => {
            return Err(ended_unrun(
                r,
                "The input on the user's screen",
                "None of it was sent.",
            ));
        }
        state_now => {
            let next = if state_now == Some("declined") {
                "The user declined this input on their screen. Ask the user or call request_help."
            } else {
                "Input on the user's physical display runs through the Input Queue once allowed (or in Auto when hands are at rest). Retry to wait again, or use input_queue to inspect or withdraw it."
            };
            return Err(ControlError::input_pending(
                format!(
                    "Input on the user's screen waits in the Input Queue. Status: {state}. {}{next}",
                    mode_note(state),
                ),
                state.get("queue").and_then(Value::as_array).cloned(),
            ));
        }
    })
}

fn direct_input_stopped(r: &Value) -> String {
    let why = r["failure"]
        .as_str()
        .or_else(|| r["stopReason"].as_str())
        .unwrap_or("the input stopped before finishing");
    let sent = match r["sent"].as_bool() {
        Some(true) => "Some or all of it had been sent by then.",
        Some(false) => "None of it was sent.",
        None => "Whether any of it was sent is not known.",
    };
    format!(
        "Input on the user's screen did not complete: {why}. {sent} Take a screenshot before retrying."
    )
}

#[test]
fn stopped_input_on_the_users_screen_says_whether_it_was_sent() {
    let stopped = |r: Value| {
        assert!(stopped_midway(&r), "{r}");
        direct_input_stopped(&r)
    };
    let withdrawn = stopped(json!({ "state": "stopped", "stopReason": "Withdrawn", "sent": true }));
    assert!(
        withdrawn.contains("Withdrawn. Some or all of it had been sent"),
        "{withdrawn}"
    );
    let failed = |sent: Value| {
        stopped(json!({
            "state": "stopped",
            "stopReason": "Failed",
            "failure": "the window closed",
            "sent": sent,
        }))
    };
    let refused = failed(json!(false));
    assert!(
        refused.contains("the window closed. None of it was sent"),
        "{refused}"
    );
    let unsure = failed(Value::Null);
    assert!(unsure.contains("is not known"), "{unsure}");
}

#[expect(
    clippy::too_many_arguments,
    reason = "user-display element action threads display, session, target, and action inputs"
)]
pub(super) async fn user_element_action(
    core: &Entity<Core>,
    connection: u64,
    binding: &DisplayBinding,
    p: &Args<'_>,
    window: WindowTarget,
    action: &str,
    named: &ax::Named,
    value: Option<String>,
    cx: &mut AsyncApp,
) -> Reply {
    use agent_screen_model::direct_input::{
        ElementOpKind, classify_element_action, element_operation_token,
    };

    let id = binding.id;
    let element = named.element();
    let element_num = u64::try_from(named.number()).unwrap_or(u64::MAX);
    let Some(kind) = classify_element_action(action) else {
        return Err(ControlError::invalid(format!("unknown action {action}")));
    };
    // Password fields stay out while No restrictions is off, whatever the
    // action: macOS Secure Input doesn't cover every web password field.
    let e = ax::Sendable(element.clone());
    let secure_field = off(cx, move || ax::is_secure_field(e.get())).await;
    if let Err(why) = agent_screen_model::direct_input::authorize_element(
        secure_field,
        crate::autonomy::unrestricted(),
    ) {
        return Err(ControlError::with_code("blocked", why));
    }
    if kind == ElementOpKind::ReadOnly {
        verify_user_display_window_read(core, binding, window, cx).await?;
        let (val, sel) = read_element_text(element, cx).await;
        verify_user_display_window_read(core, binding, window, cx).await?;
        return format_read_text(val.as_deref(), sel.as_deref());
    }
    if matches!(action, "set_value" | "insert_text") && value.is_none() {
        return Err(ControlError::invalid(format!(
            "value is required for {action}"
        )));
    }
    let token = crate::loan::stash_direct_element(named.clone());
    let op = element_operation_token(id, window.window_id, action, element_num, value.as_deref());
    queued_direct_input(
        core,
        connection,
        binding,
        p,
        op,
        format!("Act on element ({action}) on the user's screen"),
        Some(EndpointPids::host_only(window.pid)),
        agent_screen_model::input_queue::DirectAction::Element {
            token,
            window,
            element: element_num,
            action: action.to_string(),
            value,
        },
        cx,
    )
    .await
}

#[test]
fn withdrawn_input_on_the_users_screen_is_over_not_waiting() {
    let reply = |state: &str, why: &str, sent: Value| {
        let r = json!({ "state": state, "stopReason": why, "sent": sent });
        direct_input_ran(&r, &json!({}))
    };
    for why in ["Withdrawn", "Replaced"] {
        for (sent, says) in [
            (json!(false), "None of it was sent"),
            (Value::Null, "is not known"),
        ] {
            let error = reply("stopped", why, sent).expect_err("never ran");
            assert_eq!(error.code, "failed", "{error}");
            assert!(error.to_string().contains(says), "{error}");
            assert!(!error.to_string().contains("waits"), "{error}");
        }
        assert!(matches!(reply("stopped", why, json!(true)), Ok(false)));
    }
    let queued = reply("queued", "", Value::Null).expect_err("still waits");
    assert_eq!(queued.code, "input_pending");
}
