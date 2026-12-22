//! Dispatch ADR 0005 `ControlMethod` calls onto `Core` and Linux displays.

use super::wire::Args;
use super::{ControlError, Reply};
use crate::core::Core;
use crate::core::display::LinuxDisplay;
#[cfg(target_os = "linux")]
use crate::core::windows;
#[cfg(target_os = "linux")]
use crate::linux::capture;
#[cfg(target_os = "linux")]
use crate::linux::input::{InputCommand, MouseButton};
use agent_screen_mcp::ledger::Ledger;
use agent_screen_mcp::protocol::ControlMethod;
use agent_screen_model::app_notes as notes;
#[cfg(target_os = "linux")]
use agent_screen_model::keychord::KeyChord;
use agent_screen_model::model::{DisplayId, EndReason};
#[cfg(target_os = "linux")]
use agent_screen_model::{tree::Completeness, watch::Conditions};
use serde_json::{Map, Value, json};
#[cfg(target_os = "linux")]
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

/// Handle a single control request asynchronously.
pub(crate) async fn handle_request(
    core: Arc<Core>,
    ledger: Arc<Ledger>,
    connection: u64,
    method: &str,
    params: Map<String, Value>,
) -> Reply {
    let args = Args::new(&params);
    let Some(parsed) = ControlMethod::parse(method) else {
        return Err(ControlError::invalid(format!("unknown method '{method}'")));
    };

    let result = match parsed {
        ControlMethod::AgentReady => Ok(handle_agent_ready(&args)),
        ControlMethod::CreateDisplay => {
            handle_create_display(&core, &ledger, connection, &args).await
        }
        ControlMethod::EndDisplay => handle_end_display(&core, &ledger, connection, &args),
        ControlMethod::UseDisplay => Err(ControlError::invalid(
            "User Display and Phone Screen attachment are not available in Linux Beta. Call create_display to start an isolated Linux Agent Display.",
        )),
        ControlMethod::WindowAccess => Err(ControlError::invalid(
            "window_access is not available on Linux Wayland because host desktop windows cannot be moved into an isolated Agent Display. Call launch_app instead.",
        )),
        ControlMethod::InputQueue => Err(ControlError::invalid(
            "input_queue is not needed on Linux Agent Displays: every Agent Display runs in its own isolated Wayland compositor and receives direct virtual input without touching your desktop.",
        )),
        ControlMethod::RecordStart | ControlMethod::RecordStop => Err(ControlError::invalid(
            "record_display is not yet available in Linux Beta.",
        )),
        ControlMethod::Screenshot => handle_screenshot(&core, connection, &args).await,
        ControlMethod::Settle => handle_settle(&core, connection, &args).await,
        ControlMethod::Click
        | ControlMethod::Move
        | ControlMethod::Drag
        | ControlMethod::MouseDown
        | ControlMethod::MouseUp
        | ControlMethod::Scroll
        | ControlMethod::Key
        | ControlMethod::HoldKey
        | ControlMethod::Type
        | ControlMethod::CursorPosition => handle_input(&core, connection, parsed, &args).await,
        ControlMethod::ListWindows
        | ControlMethod::PlaceWindow
        | ControlMethod::LaunchApp
        | ControlMethod::SetDisposition
        | ControlMethod::WindowState
        | ControlMethod::ElementAction
        | ControlMethod::WaitForChange
        | ControlMethod::CancelWaitForChange => {
            handle_window_and_element(&core, &ledger, connection, parsed, &args).await
        }
        ControlMethod::RequestHelp
        | ControlMethod::WithdrawHelp
        | ControlMethod::AnswerHelp
        | ControlMethod::RequestControl
        | ControlMethod::WithdrawControlRequest
        | ControlMethod::WaitForControl => handle_takeover(&core, connection, parsed, &args).await,
        ControlMethod::CancelWaitForControl => {
            let wait_id = args
                .opt_u64("waitId")
                .ok_or_else(|| ControlError::invalid("waitId is required"))?;
            Ok(obj(
                json!({ "cancelled": core.cancel_wait(connection, wait_id) }),
            ))
        }
        ControlMethod::AppNotesGet | ControlMethod::AppNotesSet | ControlMethod::AppNotesDelete => {
            handle_app_notes(parsed, &args)
        }
        ControlMethod::ReportContext => Ok(handle_report_context(&core, &args)),
        ControlMethod::FileReport => Err(ControlError::invalid(
            "fileReport is not configured on this Linux daemon.",
        )),
        ControlMethod::ResetPermissions => Ok(obj(json!({ "ok": true }))),
        ControlMethod::GetDiagnostics => Ok(obj(json!({
            "platform": "linux",
            "displays": core.diagnostics_displays(),
        }))),
    };

    if matches!(
        parsed,
        ControlMethod::CreateDisplay | ControlMethod::EndDisplay | ControlMethod::LaunchApp
    ) {
        ledger.sync(&core.live_ledger_entries());
    }
    result
}

fn handle_agent_ready(args: &Args<'_>) -> Map<String, Value> {
    let client = args.opt_str("client").unwrap_or("agent");
    tracing::info!("agent connected: {client}");
    obj(json!({
        "ok": true,
        "platform": "linux",
        "capabilities": {
            "userDisplay": false,
            "windowAccess": false,
            "inputQueue": false,
            "realInput": false,
            "viaInputMethod": false,
            "recording": false,
        }
    }))
}

#[cfg(target_os = "linux")]
async fn handle_create_display(
    core: &Arc<Core>,
    ledger: &Arc<Ledger>,
    connection: u64,
    args: &Args<'_>,
) -> Reply {
    let session_key = args.req_str("sessionKey")?.to_string();
    let client = args.opt_str("client").unwrap_or("agent").to_string();
    let title = args.opt_str("title").unwrap_or("").to_string();
    let width = args.opt_i64("width").and_then(|v| u32::try_from(v).ok());
    let height = args.opt_i64("height").and_then(|v| u32::try_from(v).ok());
    let force_new = args.opt_bool("new").unwrap_or(false);

    let (display, reused, adopted) = core
        .create_or_reuse_display(
            ledger,
            connection,
            session_key.clone(),
            client,
            title,
            width,
            height,
            force_new,
        )
        .await
        .map_err(|e| ControlError::failed(e.to_string()))?;

    ledger.sync(&core.live_ledger_entries());

    let displays: Vec<Value> = core
        .session_displays_summary(&session_key)
        .into_iter()
        .map(|(id, label)| json!({ "displayId": id, "label": label }))
        .collect();

    let mut out = Map::new();
    out.insert("displayId".into(), json!(display.id));
    out.insert("width".into(), json!(display.width));
    out.insert("height".into(), json!(display.height));
    out.insert("scale".into(), json!(display.shot_scale()));
    out.insert("reused".into(), json!(reused));
    out.insert("multiDisplay".into(), json!(true));
    out.insert("autonomyMode".into(), json!("ask"));
    out.insert("displays".into(), Value::Array(displays));
    if let Some(url) = display.preview_url() {
        out.insert("preview_url".into(), json!(url));
    }
    if adopted {
        out.insert(
            "note".into(),
            json!("Reattached your surviving Linux Agent Display and its running apps from before the daemon restart."),
        );
    }
    Ok(out)
}

#[cfg(not(target_os = "linux"))]
async fn handle_create_display(
    _core: &Arc<Core>,
    _ledger: &Arc<Ledger>,
    _connection: u64,
    _args: &Args<'_>,
) -> Reply {
    Err(ControlError::failed(
        "agent-screen-linux runs only on Linux",
    ))
}

fn handle_end_display(
    core: &Arc<Core>,
    ledger: &Arc<Ledger>,
    connection: u64,
    args: &Args<'_>,
) -> Reply {
    let id = args.req_display_id()?;
    let _display = require_display(core, connection, args, id, false)?;
    if core.end_display(id, EndReason::Finished).is_none() {
        return Err(ControlError::not_found(format!("display {id} not found")));
    }
    ledger.sync(&core.live_ledger_entries());
    Ok(obj(json!({ "ended": true, "displayId": id })))
}

fn require_display(
    core: &Core,
    connection: u64,
    args: &Args<'_>,
    id: DisplayId,
    check_takeover: bool,
) -> Result<Arc<LinuxDisplay>, ControlError> {
    let caller_session = args
        .opt_str("sessionKey")
        .map(String::from)
        .or_else(|| core.session_of_connection(connection));

    if let Some(display) = core.get_display(id) {
        let owner = display.owner_session();
        if owner.is_some() && caller_session != owner {
            return Err(ControlError::not_found(format!(
                "display {id} belongs to another session; call create_display to get yours"
            )));
        }
        if let Some(ref session) = caller_session {
            core.bind_connection_session(connection, session);
        }
        if check_takeover && display.is_in_takeover() {
            return Err(ControlError::takeover(format!(
                "The user is currently operating display {id}. Wait with wait_for_control before acting."
            )));
        }
        return Ok(display);
    }
    if let Some(ended) = core.ended_info(id) {
        let own = caller_session.is_some() && ended.session_key == caller_session;
        return Err(ControlError::ended(
            format!("display {id} has ended ({:?})", ended.reason),
            own,
        ));
    }
    Err(ControlError::not_found(format!("display {id} not found")))
}

#[cfg(target_os = "linux")]
async fn handle_screenshot(core: &Arc<Core>, connection: u64, args: &Args<'_>) -> Reply {
    let id = args.req_display_id()?;
    let display = require_display(core, connection, args, id, false)?;
    let settle = args.opt_bool("settle").unwrap_or(false);
    let region = args.opt_region();
    let scale = display.shot_scale();
    let inv = if scale > 0.0 { 1.0 / scale } else { 1.0 };
    let cap = display.capture.clone();

    let img = tokio::task::spawn_blocking(move || {
        let frame = if settle {
            cap.settle()?
        } else {
            cap.capture_now()?
        };
        if let Some([x1, y1, x2, y2]) = region {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "zoom coordinates are clamped non-negative pixel coordinates"
            )]
            let (rx1, ry1, rx2, ry2) = (
                (x1.max(0.0) * inv).round() as u32,
                (y1.max(0.0) * inv).round() as u32,
                (x2.max(1.0) * inv).round() as u32,
                (y2.max(1.0) * inv).round() as u32,
            );
            capture::encode_crop_png(&frame, rx1, ry1, rx2, ry2)
        } else {
            capture::encode_screenshot_png(&frame)
        }
    })
    .await
    .map_err(|e| ControlError::failed(e.to_string()))?
    .map_err(|e| ControlError::failed(e.to_string()))?;

    Ok(obj(json!({
        "width": img.width,
        "height": img.height,
        "mimeType": img.mime_type,
        "data": img.data_base64,
    })))
}

#[cfg(not(target_os = "linux"))]
async fn handle_screenshot(_core: &Arc<Core>, _connection: u64, _args: &Args<'_>) -> Reply {
    Err(ControlError::failed("Linux only"))
}

#[cfg(target_os = "linux")]
async fn handle_settle(core: &Arc<Core>, connection: u64, args: &Args<'_>) -> Reply {
    let id = args.req_display_id()?;
    let display = require_display(core, connection, args, id, false)?;
    let cap = display.capture.clone();
    tokio::task::spawn_blocking(move || cap.settle())
        .await
        .map_err(|e| ControlError::failed(e.to_string()))?
        .map_err(|e| ControlError::failed(e.to_string()))?;
    Ok(obj(json!({ "settled": true })))
}

#[cfg(not(target_os = "linux"))]
async fn handle_settle(_core: &Arc<Core>, _connection: u64, _args: &Args<'_>) -> Reply {
    Err(ControlError::failed("Linux only"))
}

#[cfg(target_os = "linux")]
async fn handle_input(
    core: &Arc<Core>,
    connection: u64,
    method: ControlMethod,
    args: &Args<'_>,
) -> Reply {
    let id = args.req_display_id()?;
    let needs_control = method != ControlMethod::CursorPosition;
    let display = require_display(core, connection, args, id, needs_control)?;
    let scale = display.shot_scale();

    if method == ControlMethod::CursorPosition {
        let mut out = Map::new();
        if let Some((x, y)) = display.input.cursor_position() {
            out.insert("x".into(), json!((x * scale).round()));
            out.insert("y".into(), json!((y * scale).round()));
            out.insert("onDisplay".into(), json!(true));
        }
        return Ok(out);
    }

    let cmd = parse_input_command(method, args, scale)?;
    display
        .input
        .send(cmd)
        .await
        .map_err(|e| ControlError::failed(e.to_string()))?;
    Ok(obj(json!({ "ok": true })))
}

#[cfg(not(target_os = "linux"))]
async fn handle_input(
    _core: &Arc<Core>,
    _connection: u64,
    _method: ControlMethod,
    _args: &Args<'_>,
) -> Reply {
    Err(ControlError::failed("Linux only"))
}

#[cfg(target_os = "linux")]
fn parse_input_command(
    method: ControlMethod,
    args: &Args<'_>,
    shot_scale: f64,
) -> Result<InputCommand, ControlError> {
    let inv = if shot_scale > 0.0 {
        1.0 / shot_scale
    } else {
        1.0
    };
    let parse_mods = |names: &[String]| {
        KeyChord::parse_modifiers(names).map_err(|e| ControlError::invalid(e.to_string()))
    };
    let mods_list = args.string_list("modifiers");
    match method {
        ControlMethod::Click => {
            let count = args
                .opt_u64("count")
                .and_then(|v| u8::try_from(v).ok())
                .unwrap_or(1);
            Ok(InputCommand::Click {
                x: args.req_f64("x")? * inv,
                y: args.req_f64("y")? * inv,
                button: MouseButton::parse(args.opt_str("button").unwrap_or("left")),
                count,
                modifiers: parse_mods(&mods_list)?,
            })
        }
        ControlMethod::Move => Ok(InputCommand::Move {
            x: args.req_f64("x")? * inv,
            y: args.req_f64("y")? * inv,
            modifiers: parse_mods(&mods_list)?,
        }),
        ControlMethod::MouseDown => Ok(InputCommand::MouseDown {
            x: args.opt_f64("x").map(|v| v * inv),
            y: args.opt_f64("y").map(|v| v * inv),
            modifiers: parse_mods(&mods_list)?,
        }),
        ControlMethod::MouseUp => Ok(InputCommand::MouseUp {
            x: args.opt_f64("x").map(|v| v * inv),
            y: args.opt_f64("y").map(|v| v * inv),
            modifiers: parse_mods(&mods_list)?,
        }),
        ControlMethod::Drag => Ok(InputCommand::Drag {
            from_x: args.req_f64("fromX")? * inv,
            from_y: args.req_f64("fromY")? * inv,
            to_x: args.req_f64("toX")? * inv,
            to_y: args.req_f64("toY")? * inv,
            modifiers: parse_mods(&mods_list)?,
        }),
        ControlMethod::Scroll => Ok(InputCommand::Scroll {
            x: args.req_f64("x")? * inv,
            y: args.req_f64("y")? * inv,
            delta_x: args.opt_f64("deltaX").unwrap_or(0.0),
            delta_y: args.opt_f64("deltaY").unwrap_or(0.0),
            modifiers: parse_mods(&mods_list)?,
        }),
        ControlMethod::Key => {
            let chords = KeyChord::parse_sequence(args.req_str("keys")?)
                .map_err(|e| ControlError::invalid(e.to_string()))?;
            Ok(InputCommand::Key { chords })
        }
        ControlMethod::HoldKey => {
            let chord = KeyChord::parse(args.req_str("keys")?)
                .map_err(|e| ControlError::invalid(e.to_string()))?;
            let seconds = args.opt_f64("seconds").unwrap_or(1.0);
            Ok(InputCommand::HoldKey { chord, seconds })
        }
        ControlMethod::Type => Ok(InputCommand::TypeText {
            text: args.req_str("text")?.to_string(),
        }),
        _ => Err(ControlError::invalid("unexpected input method")),
    }
}

#[cfg(target_os = "linux")]
async fn handle_window_and_element(
    core: &Arc<Core>,
    _ledger: &Arc<Ledger>,
    connection: u64,
    method: ControlMethod,
    args: &Args<'_>,
) -> Reply {
    if method == ControlMethod::CancelWaitForChange {
        let wait_id = args
            .opt_u64("waitId")
            .ok_or_else(|| ControlError::invalid("waitId is required"))?;
        return Ok(obj(json!({
            "cancelled": core.cancel_wait(connection, wait_id)
        })));
    }
    let id = args.req_display_id()?;
    let check_takeover = matches!(
        method,
        ControlMethod::PlaceWindow | ControlMethod::LaunchApp | ControlMethod::ElementAction
    );
    let display = require_display(core, connection, args, id, check_takeover)?;

    match method {
        ControlMethod::ListWindows => {
            windows::list_windows(&display).map_err(|e| ControlError::failed(e.to_string()))
        }
        ControlMethod::PlaceWindow => windows::place_window(
            &display,
            args.opt_i64("windowId"),
            args.opt_str("app"),
            args.opt_f64("x"),
            args.opt_f64("y"),
            args.opt_f64("width"),
            args.opt_f64("height"),
        )
        .map_err(|e| ControlError::not_found(e.to_string())),
        ControlMethod::LaunchApp => {
            let app = args.req_str("app")?.to_string();
            let open = args.opt_str("open").map(String::from);
            let arguments = args
                .raw()
                .get("arguments")
                .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok());
            let environment = args
                .raw()
                .get("environment")
                .and_then(|v| serde_json::from_value::<BTreeMap<String, String>>(v.clone()).ok());
            windows::launch_app(display, app, open, arguments, environment)
                .await
                .map_err(|e| ControlError::failed(e.to_string()))
        }
        ControlMethod::SetDisposition => {
            if let (Some(win_id), Some(disp)) =
                (args.opt_i64("windowId"), args.opt_str("disposition"))
            {
                // Defer `close` until display dismissal per tool contract.
                display.dispositions.lock().insert(win_id, disp.to_string());
            }
            Ok(obj(json!({ "ok": true })))
        }
        ControlMethod::WindowState => {
            let window_id = args.req_i64("windowId")?;
            let want_image = args.opt_bool("image").unwrap_or(true);
            windows::window_state(
                display,
                window_id,
                args.opt_usize("root"),
                args.opt_usize("maxDepth"),
                want_image,
            )
            .await
            .map_err(|e| {
                let msg = e.to_string();
                if msg.contains("not found") {
                    ControlError::not_found(msg)
                } else {
                    ControlError::failed(msg)
                }
            })
        }
        ControlMethod::ElementAction => {
            let window_id = args.req_i64("windowId")?;
            let element = args
                .opt_usize("element")
                .ok_or_else(|| ControlError::invalid("element is required"))?;
            let action = args.req_str("action")?;
            windows::element_action(display, window_id, element, action, args.opt_str("value"))
                .await
                .map_err(|e| ControlError::failed(e.to_string()))
        }
        ControlMethod::WaitForChange => {
            handle_wait_for_change(core, connection, display, args).await
        }
        _ => Err(ControlError::invalid("unexpected window/element method")),
    }
}

#[cfg(target_os = "linux")]
async fn handle_wait_for_change(
    core: &Arc<Core>,
    connection: u64,
    display: Arc<LinuxDisplay>,
    args: &Args<'_>,
) -> Reply {
    let window_id = args.req_i64("windowId")?;
    let wait_id = args.opt_u64("waitId").unwrap_or(0);
    let cond_val = args.raw().get("conditions").unwrap_or(&Value::Null);
    let conditions = Conditions::from_json(cond_val).map_err(ControlError::invalid)?;
    let timeout = args.opt_f64("timeoutSeconds").unwrap_or(30.0);
    let baseline_completeness = Completeness::from_wire_json(
        args.opt_bool("baselineTruncated"),
        args.raw().get("baselineTruncationReasons"),
    );
    let (wait_seq, token) = core.register_wait(connection, wait_id);
    let result = windows::wait_for_change(
        core.clone(),
        display,
        window_id,
        args.opt_usize("root"),
        args.opt_usize("maxDepth"),
        conditions,
        timeout,
        args.opt_str("baseline").map(String::from),
        baseline_completeness,
        token,
    )
    .await
    .map_err(|e| ControlError::failed(e.to_string()));
    core.finish_wait(connection, wait_id, wait_seq);
    result
}

#[cfg(not(target_os = "linux"))]
async fn handle_window_and_element(
    _core: &Arc<Core>,
    _ledger: &Arc<Ledger>,
    _connection: u64,
    _method: ControlMethod,
    _args: &Args<'_>,
) -> Reply {
    Err(ControlError::failed("Linux only"))
}

async fn handle_takeover(
    core: &Arc<Core>,
    connection: u64,
    method: ControlMethod,
    args: &Args<'_>,
) -> Reply {
    let id = args.req_display_id()?;
    let display = require_display(core, connection, args, id, false)?;
    match method {
        ControlMethod::RequestHelp => {
            let mut reason = args.req_str("reason")?.to_string();
            for (index, step) in args.string_list("steps").iter().take(5).enumerate() {
                write!(reason, "\n{}. {step}", index + 1).expect("writing a String cannot fail");
            }
            display.request_help(reason);
            #[cfg(target_os = "linux")]
            core.persist_display_ownership();
            Ok(obj(json!({ "ok": true })))
        }
        ControlMethod::WithdrawHelp => {
            let had = display.withdraw_help();
            if had {
                #[cfg(target_os = "linux")]
                core.persist_display_ownership();
            }
            Ok(obj(json!({ "withdrawn": had })))
        }
        ControlMethod::AnswerHelp => {
            let instruction = args.req_str("userInstruction")?;
            agent_screen_model::access::user_instruction(instruction)
                .map_err(ControlError::invalid)?;
            display.answer_help().map_err(ControlError::invalid)?;
            #[cfg(target_os = "linux")]
            core.persist_display_ownership();
            Ok(obj(json!({ "ok": true })))
        }
        ControlMethod::RequestControl => {
            if args.raw().get("resume").is_some_and(|v| !v.is_null())
                || args.raw().get("signalId").is_some_and(|v| !v.is_null())
            {
                return Err(ControlError::invalid(
                    "Resuming from Takeover via Done Signal is not yet supported on Linux; wait for the user to return control or withdraw the help request.",
                ));
            }
            if let Some(raw_instruction) =
                args.raw().get("userInstruction").filter(|v| !v.is_null())
            {
                let instruction = raw_instruction
                    .as_str()
                    .ok_or_else(|| ControlError::invalid("userInstruction must be a string"))?;
                agent_screen_model::access::user_instruction(instruction)
                    .map_err(ControlError::invalid)?;
                let to_user = match args.raw().get("control").filter(|v| !v.is_null()) {
                    None => false,
                    Some(v) => match v.as_str() {
                        Some("agent") => false,
                        Some("user") => true,
                        _ => {
                            return Err(ControlError::invalid(
                                "control must be \"agent\" or \"user\"",
                            ));
                        }
                    },
                };
                display.set_user_control(to_user);
                #[cfg(target_os = "linux")]
                core.persist_display_ownership();
                return Ok(obj(json!({
                    "control": if to_user { "user" } else { "agent" },
                    "changed": true,
                })));
            }
            Err(ControlError::invalid(
                "Requesting user control without userInstruction is not yet supported on Linux; pass userInstruction or use request_help.",
            ))
        }
        ControlMethod::WithdrawControlRequest => Ok(obj(json!({ "withdrawn": false }))),
        ControlMethod::WaitForControl => {
            handle_wait_for_control(core, connection, id, &display, args).await
        }
        _ => Err(ControlError::invalid("unexpected takeover method")),
    }
}

async fn handle_wait_for_control(
    core: &Arc<Core>,
    connection: u64,
    id: DisplayId,
    display: &LinuxDisplay,
    args: &Args<'_>,
) -> Reply {
    if !display.is_in_takeover() {
        return Ok(obj(json!({ "resolution": "handedBack" })));
    }
    let wait_secs = args
        .opt_f64("timeoutSeconds")
        .filter(|t| t.is_finite())
        .unwrap_or(agent_screen_model::takeover_end::WAIT_SECONDS)
        .clamp(
            agent_screen_model::takeover_end::WAIT_SECONDS_MIN,
            agent_screen_model::takeover_end::WAIT_SECONDS_MAX,
        );
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs_f64(wait_secs);
    let reg = args
        .opt_u64("waitId")
        .map(|wait_id| (wait_id, core.register_wait(connection, wait_id)));
    let outcome = loop {
        let notified = display.takeover_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if core.get_display(id).is_none() || display.is_closing() {
            break Ok(obj(json!({ "resolution": "ended" })));
        }
        let (in_takeover, has_help, last_resolution) = display.takeover_snapshot();
        if !in_takeover {
            let resolution = last_resolution.unwrap_or("handedBack");
            break Ok(obj(json!({ "resolution": resolution })));
        }
        if tokio::time::Instant::now() >= deadline {
            let mut out = obj(json!({ "resolution": "timedOut" }));
            if has_help {
                out.insert("request".into(), json!("help"));
            }
            break Ok(out);
        }
        let cancelled = async {
            if let Some((_, (_, tok))) = &reg {
                tok.cancelled().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            biased;
            () = cancelled => break Err(ControlError::failed("the wait was cancelled")),
            () = &mut notified => {}
            () = tokio::time::sleep_until(deadline) => {}
        }
    };
    if let Some((wait_id, (seq, _))) = reg {
        core.finish_wait(connection, wait_id, seq);
    }
    outcome
}

fn handle_app_notes(method: ControlMethod, args: &Args<'_>) -> Reply {
    match method {
        ControlMethod::AppNotesGet => {
            if let Some(bundle) = args.opt_str("bundleId") {
                let bundle =
                    notes::bundle_id(bundle).map_err(|e| ControlError::invalid(e.to_string()))?;
                let found = crate::state::get_app_note(&bundle);
                Ok(obj(match found {
                    Some(n) => n.to_json(),
                    None => json!({ "bundleId": bundle, "note": Value::Null }),
                }))
            } else {
                let all = crate::state::all_app_notes();
                let items: Vec<Value> = all.list().into_iter().map(|n| n.to_json()).collect();
                Ok(obj(json!({ "notes": items })))
            }
        }
        ControlMethod::AppNotesSet => {
            let bundle = notes::bundle_id(args.req_str("bundleId")?)
                .map_err(|e| ControlError::invalid(e.to_string()))?;
            let note_text = args.req_str("note")?;
            let append = args.opt_bool("append").unwrap_or(false);
            let updated = crate::state::change_app_notes(|all| {
                if append {
                    all.append(&bundle, note_text).map(|(n, _)| n)
                } else {
                    all.set(&bundle, note_text)
                }
            })
            .map_err(|e| ControlError::invalid(e.to_string()))?;
            Ok(obj(updated.to_json()))
        }
        ControlMethod::AppNotesDelete => {
            let bundle = notes::bundle_id(args.req_str("bundleId")?)
                .map_err(|e| ControlError::invalid(e.to_string()))?;
            let reset = args.opt_bool("resetDefaults").unwrap_or(false);
            let changed = crate::state::change_app_notes(|all| {
                if reset {
                    Ok(all.reset(&bundle))
                } else {
                    Ok(all.delete(&bundle))
                }
            })
            .map_err(|e| ControlError::invalid(e.to_string()))?;
            let now = crate::state::get_app_note(&bundle).map(|n| n.to_json());
            Ok(obj(json!({
                "bundleId": bundle,
                "changed": changed,
                "now": now,
            })))
        }
        _ => Err(ControlError::invalid("unexpected app_notes method")),
    }
}

fn handle_report_context(core: &Arc<Core>, args: &Args<'_>) -> Map<String, Value> {
    let session = args.opt_str("sessionKey").unwrap_or("");
    let displays: Vec<Value> = core
        .session_displays_summary(session)
        .into_iter()
        .map(|(id, label)| json!({ "displayId": id, "label": label }))
        .collect();
    obj(json!({
        "platform": "linux",
        "displays": displays,
    }))
}

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}
