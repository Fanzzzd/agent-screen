//! Dispatch ADR 0005 `ControlMethod` calls onto `Core` and Linux displays.

use super::takeover::handle_takeover;
use super::{ControlError, Reply};
use super::{Params, parse};
use crate::core::Core;
use crate::core::display::LinuxDisplay;
use crate::core::windows;
use crate::linux::capture;
use crate::linux::input::{InputCommand, MouseButton};
use agent_screen_mcp::ledger::Ledger;
use agent_screen_mcp::protocol::{
    AgentReadyRequest, CancelWaitForChangeRequest, ClickRequest, ControlMethod,
    CreateDisplayRequest, DisplayOnlyRequest, DragRequest, ElementActionRequest,
    FindElementRequest, FollowUpRequest, HoldKeyRequest, KeyRequest, LaunchAppRequest,
    MouseButtonRequest, MoveRequest, OwnWindowRequest, PlaceWindowRequest, ReportContextRequest,
    ScrollRequest, SetDispositionRequest, TypeRequest, WaitForChangeRequest, WindowStateRequest,
    ZoomScreenshotRequest,
};
use agent_screen_model::keychord::KeyChord;
use agent_screen_model::model::{DisplayId, EndReason};
use agent_screen_model::watch::Conditions;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// Handle a single control request asynchronously.
pub(crate) async fn handle_request(
    core: Arc<Core>,
    ledger: Arc<Ledger>,
    connection: u64,
    method: &str,
    params: Map<String, Value>,
) -> Reply {
    let args = &params;
    let Some(parsed) = ControlMethod::parse(method) else {
        return Err(ControlError::invalid(format!("unknown method '{method}'")));
    };

    let result = match parsed {
        ControlMethod::AgentReady => handle_agent_ready(args),
        ControlMethod::CreateDisplay => {
            handle_create_display(&core, &ledger, connection, args).await
        }
        ControlMethod::EndDisplay => handle_end_display(&core, &ledger, connection, args),
        ControlMethod::FinishDisplay => Err(ControlError::invalid(
            "finish is not yet available in Linux Beta.",
        )),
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
        ControlMethod::Screenshot => handle_screenshot(&core, connection, args).await,
        ControlMethod::Settle => handle_settle(&core, connection, args).await,
        ControlMethod::Click
        | ControlMethod::Move
        | ControlMethod::Drag
        | ControlMethod::MouseDown
        | ControlMethod::MouseUp
        | ControlMethod::Scroll
        | ControlMethod::Key
        | ControlMethod::HoldKey
        | ControlMethod::Type
        | ControlMethod::CursorPosition => handle_input(&core, connection, parsed, args).await,
        ControlMethod::ListWindows
        | ControlMethod::PlaceWindow
        | ControlMethod::LaunchApp
        | ControlMethod::SetDisposition
        | ControlMethod::WindowState
        | ControlMethod::ElementAction
        | ControlMethod::WaitForChange => {
            handle_window_and_element(&core, connection, parsed, args).await
        }
        ControlMethod::RequestHelp
        | ControlMethod::WithdrawHelp
        | ControlMethod::AnswerHelp
        | ControlMethod::RequestControl
        | ControlMethod::WithdrawControlRequest
        | ControlMethod::WaitForControl => handle_takeover(&core, connection, parsed, args).await,
        ControlMethod::CancelWaitForControl | ControlMethod::CancelWaitForChange => {
            let wait_id = parse::<CancelWaitForChangeRequest>(args)?.wait_id;
            Ok(obj(
                json!({ "cancelled": core.cancel_wait(connection, wait_id) }),
            ))
        }
        ControlMethod::AppNotesGet | ControlMethod::AppNotesSet | ControlMethod::AppNotesDelete => {
            agent_screen_mcp::answer_app_notes(crate::state::store(), parsed, args)
                .map(|(reply, _)| obj(reply))
                .map_err(ControlError::invalid)
        }
        ControlMethod::ReportContext => handle_report_context(&core, args),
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

fn handle_agent_ready(args: &Params) -> Reply {
    let AgentReadyRequest { client } = parse(args)?;
    tracing::info!("agent connected: {client}");
    Ok(obj(json!({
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
    })))
}

async fn handle_create_display(
    core: &Arc<Core>,
    ledger: &Arc<Ledger>,
    connection: u64,
    args: &Params,
) -> Reply {
    let request: CreateDisplayRequest = parse(args)?;
    let session_key = filled("sessionKey", request.session_key)?;
    let size = |value: Option<i64>| value.and_then(|v| u32::try_from(v).ok());

    let (display, reused, adopted) = core
        .create_or_reuse_display(
            ledger,
            connection,
            session_key.clone(),
            request.client,
            request.title,
            size(request.width),
            size(request.height),
            request.new,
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

fn handle_end_display(
    core: &Arc<Core>,
    ledger: &Arc<Ledger>,
    connection: u64,
    args: &Params,
) -> Reply {
    let id = shown_display(core, connection, args, false)?.id;
    if core.end_display(id, EndReason::Finished).is_none() {
        return Err(ControlError::not_found(format!("display {id} not found")));
    }
    ledger.sync(&core.live_ledger_entries());
    Ok(obj(json!({ "ended": true, "displayId": id })))
}

/// The display `displayId` names, when this connection may use it.
pub(super) fn shown_display(
    core: &Core,
    connection: u64,
    args: &Params,
    check_takeover: bool,
) -> Result<Arc<LinuxDisplay>, ControlError> {
    let id = parse::<DisplayOnlyRequest>(args)?.display_id;
    let id = DisplayId::try_from(id)
        .map_err(|_| ControlError::not_found(format!("display {id} not found")))?;
    let caller_session = args
        .get("sessionKey")
        .and_then(Value::as_str)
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
        let message = format!("display {id} has ended ({:?})", ended.reason);
        return Err(ControlError::new("ended", message).with_current_run(own));
    }
    Err(ControlError::not_found(format!("display {id} not found")))
}

async fn handle_screenshot(core: &Arc<Core>, connection: u64, args: &Params) -> Reply {
    let display = shown_display(core, connection, args, false)?;
    let settle = parse::<FollowUpRequest>(args)?.settle;
    let region = args
        .contains_key("region")
        .then(|| parse::<ZoomScreenshotRequest>(args))
        .transpose()?
        .map(|zoom| zoom.region);
    let scale = display.shot_scale();
    let crop = region
        .map(|region| zoom_crop(region, scale, (display.width.into(), display.height.into())))
        .transpose()?;
    let cap = display.capture.clone();

    let img = tokio::task::spawn_blocking(move || {
        let frame = if settle {
            cap.settle()?
        } else {
            cap.capture_now()?
        };
        if let Some([rx1, ry1, rx2, ry2]) = crop {
            capture::encode_crop_png(&frame, rx1, ry1, rx2, ry2)
        } else {
            capture::encode_screenshot_png(&frame)
        }
    })
    .await
    .map_err(|e| ControlError::failed(e.to_string()))?
    .map_err(|e| ControlError::failed(e.to_string()))?;
    if settle {
        shown_display(core, connection, args, true)?;
    }

    Ok(obj(json!({
        "width": img.width,
        "height": img.height,
        "mimeType": img.mime_type,
        "data": img.data_base64,
    })))
}

/// A zoom `region` in screenshot pixels as a crop of the captured frame.
fn zoom_crop(region: [f64; 4], scale: f64, frame: (f64, f64)) -> Result<[u32; 4], ControlError> {
    let [x0, y0, x1, y1] = region;
    let (w, h) = if scale < 0.999 {
        (
            (frame.0 * scale).round().max(1.0),
            (frame.1 * scale).round().max(1.0),
        )
    } else {
        frame
    };
    if !(0.0 <= x0 && x0 < x1 && x1 <= w && 0.0 <= y0 && y0 < y1 && y1 <= h) {
        return Err(ControlError::invalid(format!(
            "region must lie within the {w}×{h} screenshot, x0 < x1 and y0 < y1"
        )));
    }
    let inv = if scale > 0.0 { 1.0 / scale } else { 1.0 };
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the region is checked to lie inside the screenshot, so it is a non-negative pixel coordinate"
    )]
    let px = |v: f64| (v * inv).round() as u32;
    Ok([px(x0), px(y0), px(x1), px(y1)])
}

async fn handle_settle(core: &Arc<Core>, connection: u64, args: &Params) -> Reply {
    let display = shown_display(core, connection, args, false)?;
    let cap = display.capture.clone();
    tokio::task::spawn_blocking(move || cap.settle())
        .await
        .map_err(|e| ControlError::failed(e.to_string()))?
        .map_err(|e| ControlError::failed(e.to_string()))?;
    shown_display(core, connection, args, true)?;
    Ok(obj(json!({ "settled": true })))
}

async fn handle_input(
    core: &Arc<Core>,
    connection: u64,
    method: ControlMethod,
    args: &Params,
) -> Reply {
    let needs_control = method != ControlMethod::CursorPosition;
    let display = shown_display(core, connection, args, needs_control)?;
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

fn parse_input_command(
    method: ControlMethod,
    args: &Params,
    shot_scale: f64,
) -> Result<InputCommand, ControlError> {
    let inv = if shot_scale > 0.0 {
        1.0 / shot_scale
    } else {
        1.0
    };
    let chord = |e: agent_screen_model::keychord::ParseError| ControlError::invalid(e.to_string());
    let modifiers = |names: &[String]| KeyChord::parse_modifiers(names).map_err(chord);
    Ok(match method {
        ControlMethod::Click => {
            let r: ClickRequest = parse(args)?;
            InputCommand::Click {
                x: r.x * inv,
                y: r.y * inv,
                button: MouseButton::parse(&r.button),
                count: r.count,
                modifiers: modifiers(&r.modifiers)?,
            }
        }
        ControlMethod::Move => {
            let r: MoveRequest = parse(args)?;
            InputCommand::Move {
                x: r.x * inv,
                y: r.y * inv,
                modifiers: modifiers(&r.modifiers)?,
            }
        }
        ControlMethod::MouseDown | ControlMethod::MouseUp => {
            let r: MouseButtonRequest = parse(args)?;
            let (x, y) = (r.x.map(|v| v * inv), r.y.map(|v| v * inv));
            let modifiers = modifiers(&r.modifiers)?;
            if method == ControlMethod::MouseDown {
                InputCommand::MouseDown { x, y, modifiers }
            } else {
                InputCommand::MouseUp { x, y, modifiers }
            }
        }
        ControlMethod::Drag => {
            let r: DragRequest = parse(args)?;
            InputCommand::Drag {
                from_x: r.from_x * inv,
                from_y: r.from_y * inv,
                to_x: r.to_x * inv,
                to_y: r.to_y * inv,
                modifiers: modifiers(&r.modifiers)?,
            }
        }
        ControlMethod::Scroll => {
            let r: ScrollRequest = parse(args)?;
            InputCommand::Scroll {
                x: r.x * inv,
                y: r.y * inv,
                delta_x: r.delta_x,
                delta_y: r.delta_y,
                modifiers: modifiers(&r.modifiers)?,
            }
        }
        ControlMethod::Key => {
            let r: KeyRequest = parse(args)?;
            InputCommand::Key {
                chords: KeyChord::parse_sequence(&r.keys).map_err(chord)?,
            }
        }
        ControlMethod::HoldKey => {
            let r: HoldKeyRequest = parse(args)?;
            InputCommand::HoldKey {
                chord: KeyChord::parse(&r.keys).map_err(chord)?,
                seconds: r.seconds,
            }
        }
        ControlMethod::Type => InputCommand::TypeText {
            text: filled("text", parse::<TypeRequest>(args)?.text)?,
        },
        _ => return Err(ControlError::invalid("unexpected input method")),
    })
}

/// An app's own windows aren't looked up here: `launchApp` opens one.
async fn own_window(core: &Arc<Core>, asked: &OwnWindowRequest) -> Reply {
    let Some(window) = asked.own_window else {
        return Ok(obj(json!({})));
    };
    let displays: Vec<_> = core
        .session_displays_summary(&asked.session_key)
        .into_iter()
        .filter_map(|(id, _)| core.get_display(id))
        .collect();
    let first = asked.first_display;
    tokio::task::spawn_blocking(move || {
        let have = displays.iter().filter_map(|display| {
            let windows = display.windows().ok()?;
            let front = windows.first()?.id;
            let has = windows.iter().any(|w| w.id == window);
            has.then_some((i64::from(display.id), front))
        });
        let (display, front) = the_one(&have.collect::<Vec<_>>(), first)?;
        Some(json!({ "displayId": display, "windowId": window, "frontWindowId": front }))
    })
    .await
    .map(|found| obj(found.unwrap_or_else(|| json!({}))))
    .map_err(|e| ControlError::failed(e.to_string()))
}

/// Which of the displays that `have` a window of the number asked for is
/// meant: each display numbers its windows itself, so two may share one.
fn the_one(have: &[(i64, i64)], first: Option<i64>) -> Option<(i64, i64)> {
    match have {
        [only] => Some(*only),
        _ => have.iter().copied().find(|&(id, _)| Some(id) == first),
    }
}

async fn handle_window_and_element(
    core: &Arc<Core>,
    connection: u64,
    method: ControlMethod,
    args: &Params,
) -> Reply {
    if method == ControlMethod::ListWindows && OwnWindowRequest::is(args) {
        return own_window(core, &parse(args)?).await;
    }
    let check_takeover = matches!(
        method,
        ControlMethod::PlaceWindow | ControlMethod::LaunchApp | ControlMethod::ElementAction
    );
    let display = shown_display(core, connection, args, check_takeover)?;

    match method {
        ControlMethod::ListWindows => {
            tokio::task::spawn_blocking(move || windows::list_windows(&display))
                .await
                .map_err(|e| ControlError::failed(e.to_string()))?
                .map_err(|e| ControlError::failed(e.to_string()))
        }
        ControlMethod::PlaceWindow => {
            let request = parse::<PlaceWindowRequest>(args)?;
            tokio::task::spawn_blocking(move || windows::place_window(&display, &request))
                .await
                .map_err(|e| ControlError::failed(e.to_string()))?
                .map_err(|e| ControlError::not_found(e.to_string()))
        }
        ControlMethod::LaunchApp => {
            let r: LaunchAppRequest = parse(args)?;
            let app = filled("app", r.app.unwrap_or_default())?;
            windows::launch_app(display, app, r.open, r.arguments, r.environment)
                .await
                .map_err(|e| ControlError::failed(e.to_string()))
        }
        ControlMethod::SetDisposition => {
            let r: SetDispositionRequest = parse(args)?;
            if let (Some(window), Some(disposition)) = (r.window_id, r.disposition) {
                // Defer `close` until display dismissal per tool contract.
                display.dispositions.lock().insert(window, disposition);
            }
            Ok(obj(json!({ "ok": true })))
        }
        ControlMethod::WindowState if FindElementRequest::is(args) => {
            Err(ControlError::invalid(FindElementRequest::UNSUPPORTED))
        }
        ControlMethod::WindowState => {
            windows::window_state(display, &parse::<WindowStateRequest>(args)?)
                .await
                .map_err(|e| {
                    let msg = e.to_string();
                    if e.is::<windows::StaleElement>() || e.is::<windows::NoAnswer>() {
                        ControlError::new("tree_unavailable", msg)
                    } else if msg.contains("not found") {
                        ControlError::not_found(msg)
                    } else {
                        ControlError::failed(msg)
                    }
                })
        }
        ControlMethod::ElementAction => {
            let r: ElementActionRequest = parse(args)?;
            let element = usize::try_from(r.element)
                .map_err(|_| ControlError::invalid("element must not be negative"))?;
            windows::element_action(display, r.window_id, element, &r.action, r.value.as_deref())
                .await
                .map_err(|e| {
                    if e.is::<windows::StaleElement>() {
                        ControlError::new("stale_element", e.to_string())
                    } else {
                        ControlError::failed(e.to_string())
                    }
                })
        }
        ControlMethod::WaitForChange => {
            handle_wait_for_change(core, connection, display, args).await
        }
        _ => Err(ControlError::invalid("unexpected window/element method")),
    }
}

async fn handle_wait_for_change(
    core: &Arc<Core>,
    connection: u64,
    display: Arc<LinuxDisplay>,
    args: &Params,
) -> Reply {
    let request: WaitForChangeRequest = parse(args)?;
    let conditions = Conditions::from_json(args.get("conditions").unwrap_or(&Value::Null))
        .map_err(ControlError::invalid)?;
    let wait_id = request.wait_id;
    let (wait_seq, token) = core.register_wait(connection, wait_id);
    let result = windows::wait_for_change(core.clone(), display, request, conditions, token)
        .await
        .map_err(|e| ControlError::failed(e.to_string()));
    core.finish_wait(connection, wait_id, wait_seq);
    result
}

fn handle_report_context(core: &Arc<Core>, args: &Params) -> Reply {
    let ReportContextRequest { session_key } = parse(args)?;
    let displays: Vec<Value> = core
        .session_displays_summary(&session_key)
        .into_iter()
        .map(|(id, label)| json!({ "displayId": id, "label": label }))
        .collect();
    Ok(obj(json!({
        "platform": "linux",
        "displays": displays,
    })))
}

/// `value`, refused when it is empty.
pub(super) fn filled(key: &str, value: String) -> Result<String, ControlError> {
    if value.is_empty() {
        return Err(ControlError::invalid(format!("{key} is required")));
    }
    Ok(value)
}

pub(super) fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_number_two_displays_share_means_the_one_worked_on() {
        let both = [(3, 7), (4, 7)];
        assert_eq!(the_one(&both, Some(4)), Some((4, 7)));
        assert_eq!(the_one(&both, None), None);
        assert_eq!(the_one(&both[..1], Some(4)), Some((3, 7)));
        assert_eq!(the_one(&[], Some(4)), None);
    }

    #[tokio::test]
    async fn a_display_needs_a_session() {
        for params in [json!({ "sessionKey": "" }), json!({})] {
            let core = Core::new();
            let refused = handle_request(core, Arc::default(), 1, "createDisplay", obj(params))
                .await
                .unwrap_err();
            assert_eq!(refused.code, "invalid", "{refused}");
        }
    }

    #[test]
    fn a_zoom_region_must_lie_inside_the_screenshot() {
        let frame = (1920.0, 1080.0);
        for region in [
            [100.0, 100.0, 50.0, 50.0],
            [0.0, 0.0, 9999.0, 9999.0],
            [-1.0, 0.0, 10.0, 10.0],
            [5.0, 5.0, 5.0, 9.0],
            [0.0, 0.0, f64::NAN, 9.0],
        ] {
            let refused = zoom_crop(region, 1.0, frame).unwrap_err();
            assert_eq!(refused.code, "invalid", "{region:?}");
            assert!(refused.message.contains("1920×1080"), "{refused}");
        }
        assert_eq!(
            zoom_crop([0.0, 0.0, 1920.0, 1080.0], 1.0, frame).unwrap(),
            [0, 0, 1920, 1080]
        );
    }

    #[test]
    fn a_zoom_region_is_in_downscaled_screenshot_pixels() {
        let frame = (3840.0, 2160.0);
        assert_eq!(
            zoom_crop([10.0, 20.0, 960.0, 540.0], 0.5, frame).unwrap(),
            [20, 40, 1920, 1080]
        );
        assert!(zoom_crop([0.0, 0.0, 1921.0, 1080.0], 0.5, frame).is_err());
    }
}
