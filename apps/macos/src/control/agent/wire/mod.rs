//! Shared pure decoders for ADR 0005 control-socket request parameters.
//!
//! Production handlers under `control/agent` (plus `control/phone::use_phone`)
//! decode incoming JSON maps through these helpers so the cross-side wire
//! contract tests exercise the exact same parameter readers as live dispatch.

use super::Args;
use super::elements::read_scope;
use super::input::modifiers;
use super::launch::open_target;
use crate::control::server::{ControlError, cast};
use crate::keychord::{KeyChord, Modifiers};
use crate::mac::input::Button;
use crate::mac::screenshot::Format;
use crate::model::{DisplayId, Disposition, FrameRequest};
use agent_screen_model::access;
use agent_screen_model::input_queue::Action;
use agent_screen_model::physical_display::Selector;
use agent_screen_model::report::{self, Filing, Via};
use agent_screen_model::session::Orphans;
use agent_screen_model::tree::Scope;
use agent_screen_model::{watch, window_turn};
use serde_json::Value;
use std::time::Duration;

#[cfg(test)]
mod tests;

pub(in crate::control) fn display_id_arg(p: &Args<'_>) -> Result<DisplayId, ControlError> {
    p.int("displayId")
        .ok_or_else(|| ControlError::invalid("displayId is required"))
        .map(cast::display_id)
}

pub(in crate::control) fn point_xy(p: &Args<'_>) -> Result<(f64, f64), ControlError> {
    Ok((p.require("x")?, p.require("y")?))
}

#[derive(Debug, PartialEq)]
pub(in crate::control) struct CreateDisplayParams {
    pub(in crate::control) session_key: String,
    pub(in crate::control) asked: (Option<f64>, Option<f64>),
    pub(in crate::control) new: bool,
    pub(in crate::control) orphans: Vec<Orphans>,
    pub(in crate::control) title: String,
    pub(in crate::control) client: String,
}

/// `createDisplay`'s `adoptGroups` (ADR 0016) or legacy flat `adopt` PIDs.
pub(in crate::control) fn orphans_param(p: &Args<'_>) -> Vec<Orphans> {
    let pids = |v: &Value| -> Vec<i32> {
        v.as_array()
            .map(|pids| {
                pids.iter()
                    .filter_map(Value::as_i64)
                    .filter_map(|pid| i32::try_from(pid).ok().filter(|p| *p > 0))
                    .collect()
            })
            .unwrap_or_default()
    };
    if let Some(groups) = p.0.get("adoptGroups").and_then(Value::as_array) {
        return groups
            .iter()
            .filter_map(Value::as_object)
            .map(|group| Orphans {
                display: group
                    .get("display")
                    .and_then(Value::as_u64)
                    .and_then(|d| DisplayId::try_from(d).ok())
                    .unwrap_or_default(),
                pids: group.get("pids").map(pids).unwrap_or_default(),
            })
            .collect();
    }
    let bare = p.0.get("adopt").map(pids).unwrap_or_default();
    if bare.is_empty() {
        return Vec::new();
    }
    vec![Orphans {
        display: 0,
        pids: bare,
    }]
}

pub(in crate::control) fn create_display_params(
    p: &Args<'_>,
) -> Result<CreateDisplayParams, ControlError> {
    let session_key = p
        .string("sessionKey")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ControlError::invalid("sessionKey is required"))?;
    Ok(CreateDisplayParams {
        session_key,
        asked: (p.number("width"), p.number("height")),
        new: p.flag("new"),
        orphans: orphans_param(p),
        title: p.string("title").unwrap_or_else(|| "Untitled".into()),
        client: p.string("client").unwrap_or_else(|| "Agent".into()),
    })
}

pub(in crate::control) fn saved_turns_params(
    id: DisplayId,
    p: &Args<'_>,
) -> Vec<window_turn::Saved> {
    p.0.get("turns")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| {
            Some(window_turn::Saved {
                holder: id,
                window: u32::try_from(t["window"].as_u64()?).ok()?,
                pid: i32::try_from(t["pid"].as_i64()?).ok()?,
                app: t["app"].as_str().unwrap_or_default().to_string(),
                turn: t["turn"].as_str().and_then(window_turn::Turn::parse)?,
                from: t["from"].as_str().map(str::to_string),
                purpose: t["purpose"].as_str().map(str::to_string),
            })
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct UseScreenParams {
    pub(in crate::control) session_key: String,
    pub(in crate::control) selector: Selector,
    pub(in crate::control) title: Option<String>,
    pub(in crate::control) client: String,
    pub(in crate::control) purpose: Option<String>,
    pub(in crate::control) expect_secs: Option<u64>,
}

pub(in crate::control) fn use_screen_params(p: &Args<'_>) -> Result<UseScreenParams, ControlError> {
    let session_key = p
        .string("sessionKey")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ControlError::invalid("sessionKey is required"))?;
    let selector = Selector {
        screen: p.string("screen"),
        screen_id: p
            .int("screenId")
            .or_else(|| p.int("displayId"))
            .map(cast::display_id),
    };
    let purpose = crate::control::turn::purpose_arg(p.0)?;
    let expect_secs = crate::control::turn::expect_seconds_arg(p.0)?;
    Ok(UseScreenParams {
        session_key,
        selector,
        title: p.string("title"),
        client: p.string("client").unwrap_or_else(|| "Agent".into()),
        purpose,
        expect_secs,
    })
}

#[derive(Debug, PartialEq)]
pub(in crate::control) struct UsePhoneParams {
    pub(in crate::control) selector: String,
    pub(in crate::control) session_key: Option<String>,
    pub(in crate::control) client: String,
    pub(in crate::control) title: String,
    pub(in crate::control) user_instruction: Option<String>,
    pub(in crate::control) purpose: Option<String>,
    pub(in crate::control) expect_secs: Option<u64>,
    pub(in crate::control) reason: Option<String>,
    pub(in crate::control) timeout_secs: f64,
}

pub(in crate::control) fn use_phone_params(p: &Args<'_>) -> Result<UsePhoneParams, ControlError> {
    let selector = p.string("phone").unwrap_or_default();
    let session_key = p.string("sessionKey").filter(|s| !s.is_empty());
    let client = p
        .string("client")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Agent".into());
    let title = p
        .string("title")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Phone".into());
    let user_instruction = p
        .string("userInstruction")
        .map(|w| access::user_instruction(&w))
        .transpose()
        .map_err(ControlError::invalid)?;
    let purpose = crate::control::turn::purpose_arg(p.0)?;
    let expect_secs = crate::control::turn::expect_seconds_arg(p.0)?;
    let reason = p
        .string("reason")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| purpose.clone());
    let timeout_secs = p.number("timeoutSeconds").unwrap_or(60.0).clamp(5.0, 300.0);
    Ok(UsePhoneParams {
        selector,
        session_key,
        client,
        title,
        user_instruction,
        purpose,
        expect_secs,
        reason,
        timeout_secs,
    })
}

#[derive(Clone, Copy)]
pub(in crate::control) struct ScreenshotParams {
    pub(in crate::control) format: Format,
    pub(in crate::control) settle: bool,
    pub(in crate::control) news: bool,
}

pub(in crate::control) fn screenshot_params(p: &Args<'_>) -> ScreenshotParams {
    let format = if p.string("format").as_deref() == Some("png") {
        Format::Png
    } else {
        Format::Jpeg
    };
    ScreenshotParams {
        format,
        settle: p.flag("settle"),
        news: p.flag("news"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::control) struct ClickParams {
    pub(in crate::control) button: Button,
    pub(in crate::control) modifiers: Modifiers,
    pub(in crate::control) count: i64,
    pub(in crate::control) real_input: bool,
}

pub(in crate::control) fn click_params(p: &Args<'_>) -> Result<ClickParams, ControlError> {
    let button =
        Button::parse(p.string("button").as_deref().unwrap_or("left")).ok_or_else(|| {
            ControlError::invalid(format!(
                "unknown button {}",
                p.string("button").unwrap_or_default()
            ))
        })?;
    Ok(ClickParams {
        button,
        modifiers: modifiers(p)?,
        count: p.int("count").unwrap_or(1),
        real_input: p.flag("realInput"),
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::control) struct DragParams {
    pub(in crate::control) from: (f64, f64),
    pub(in crate::control) to: (f64, f64),
    pub(in crate::control) modifiers: Modifiers,
    pub(in crate::control) real_input: bool,
}

pub(in crate::control) fn drag_params(p: &Args<'_>) -> Result<DragParams, ControlError> {
    Ok(DragParams {
        from: (p.require("fromX")?, p.require("fromY")?),
        to: (p.require("toX")?, p.require("toY")?),
        modifiers: modifiers(p)?,
        real_input: p.flag("realInput"),
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::control) struct MouseButtonParams {
    pub(in crate::control) point: Option<(f64, f64)>,
    pub(in crate::control) modifiers: Modifiers,
    pub(in crate::control) real_input: bool,
}

pub(in crate::control) fn mouse_button_params(
    p: &Args<'_>,
) -> Result<MouseButtonParams, ControlError> {
    let point = match (p.number("x"), p.number("y")) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
    Ok(MouseButtonParams {
        point,
        modifiers: modifiers(p)?,
        real_input: p.flag("realInput"),
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::control) struct ScrollParams {
    pub(in crate::control) delta: (f64, f64),
    pub(in crate::control) modifiers: Modifiers,
}

pub(in crate::control) fn scroll_params(p: &Args<'_>) -> Result<ScrollParams, ControlError> {
    Ok(ScrollParams {
        delta: (
            p.number("deltaX").unwrap_or(0.0),
            p.number("deltaY").unwrap_or(0.0),
        ),
        modifiers: modifiers(p)?,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct TypeParams {
    pub(in crate::control) text: String,
    pub(in crate::control) via_input_method: bool,
    pub(in crate::control) input_source: Option<String>,
}

pub(in crate::control) fn type_params(p: &Args<'_>) -> Result<TypeParams, ControlError> {
    let text = p
        .string("text")
        .ok_or_else(|| ControlError::invalid("text is required"))?;
    Ok(TypeParams {
        text,
        via_input_method: p.flag("viaInputMethod"),
        input_source: p.string("inputSource"),
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct KeyParams {
    pub(in crate::control) keys: String,
    pub(in crate::control) chords: Vec<KeyChord>,
    pub(in crate::control) via_input_method: bool,
    pub(in crate::control) input_source: Option<String>,
    pub(in crate::control) repeat: i64,
}

pub(in crate::control) fn key_params(p: &Args<'_>) -> Result<KeyParams, ControlError> {
    let keys = p
        .string("keys")
        .ok_or_else(|| ControlError::invalid("keys is required"))?;
    let chords =
        KeyChord::parse_sequence(&keys).map_err(|e| ControlError::invalid(e.to_string()))?;
    Ok(KeyParams {
        keys,
        chords,
        via_input_method: p.flag("viaInputMethod"),
        input_source: p.string("inputSource"),
        repeat: p.int("repeat").unwrap_or(1),
    })
}

#[derive(Debug, PartialEq)]
pub(in crate::control) struct HoldKeyParams {
    pub(in crate::control) keys: String,
    pub(in crate::control) chord: KeyChord,
    pub(in crate::control) seconds: f64,
}

pub(in crate::control) fn hold_key_params(p: &Args<'_>) -> Result<HoldKeyParams, ControlError> {
    let keys = p
        .string("keys")
        .ok_or_else(|| ControlError::invalid("keys is required"))?;
    let chord = KeyChord::parse(&keys).map_err(|e| ControlError::invalid(e.to_string()))?;
    Ok(HoldKeyParams {
        keys,
        chord,
        seconds: p.number("seconds").unwrap_or(1.0),
    })
}

pub(in crate::control) fn list_windows_strays(p: &Args<'_>) -> bool {
    p.flag("strays")
}

#[derive(Debug, PartialEq)]
pub(in crate::control) struct PlaceTargetParams {
    pub(in crate::control) wanted: Option<i64>,
    pub(in crate::control) app: Option<String>,
    pub(in crate::control) asked: FrameRequest,
}

pub(in crate::control) fn place_target_params(
    p: &Args<'_>,
) -> Result<PlaceTargetParams, ControlError> {
    let wanted = p.int("windowId");
    let app = p.string("app").filter(|a| !a.is_empty());
    if wanted.is_none() && app.is_none() {
        return Err(ControlError::invalid("window_id or app is required"));
    }
    let asked = FrameRequest {
        x: p.number("x"),
        y: p.number("y"),
        width: p.number("width"),
        height: p.number("height"),
    };
    if asked.width.is_some_and(|w| w <= 0.0) || asked.height.is_some_and(|h| h <= 0.0) {
        return Err(ControlError::invalid("width and height must be above 0"));
    }
    Ok(PlaceTargetParams { wanted, app, asked })
}

#[derive(Debug, PartialEq)]
pub(in crate::control) struct PlaceConsentParams {
    pub(in crate::control) words: Option<String>,
    pub(in crate::control) timeout: Option<f64>,
    pub(in crate::control) intent: window_turn::Intent,
}

pub(in crate::control) fn place_consent_params(
    p: &Args<'_>,
) -> Result<PlaceConsentParams, ControlError> {
    Ok(PlaceConsentParams {
        words: p
            .string("userInstruction")
            .map(|w| access::user_instruction(&w))
            .transpose()
            .map_err(ControlError::invalid)?,
        timeout: p.number("timeoutSeconds"),
        intent: window_turn::Intent {
            purpose: crate::control::turn::purpose_arg(p.0)?,
            expect_secs: crate::control::turn::expect_seconds_arg(p.0)?,
        },
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct LaunchTargetParams {
    pub(in crate::control) app: String,
    pub(in crate::control) open: Option<String>,
}

pub(in crate::control) fn launch_target_params(
    p: &Args<'_>,
) -> Result<LaunchTargetParams, ControlError> {
    let app = p
        .string("app")
        .ok_or_else(|| ControlError::invalid("app is required"))?;
    let open = p.string("open").map(|t| open_target(&t)).transpose()?;
    Ok(LaunchTargetParams { app, open })
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct WindowAccessParams {
    pub(in crate::control) action: String,
    pub(in crate::control) words: Option<String>,
    pub(in crate::control) all: bool,
    pub(in crate::control) apps: Vec<String>,
    pub(in crate::control) window_id: Option<i64>,
}

pub(in crate::control) fn window_access_params(
    p: &Args<'_>,
) -> Result<WindowAccessParams, ControlError> {
    let action = p
        .string("action")
        .ok_or_else(|| ControlError::invalid("action is required"))?;
    let words = p
        .string("userInstruction")
        .map(|w| access::user_instruction(&w))
        .transpose()
        .map_err(ControlError::invalid)?;
    let all = p.flag("all");
    let apps: Vec<String> =
        p.0.get("apps")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
    Ok(WindowAccessParams {
        action,
        words,
        all,
        apps,
        window_id: p.int("windowId"),
    })
}

pub(in crate::control) fn disposition_arg(p: &Args<'_>) -> Result<Disposition, ControlError> {
    p.string("disposition")
        .and_then(|d| Disposition::parse(&d))
        .ok_or_else(|| ControlError::invalid("disposition must be keep or close"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::control) struct WindowStateParams {
    pub(in crate::control) scope: Scope,
    pub(in crate::control) want_image: bool,
    pub(in crate::control) window_id: Option<i64>,
}

pub(in crate::control) fn window_state_params(
    p: &Args<'_>,
) -> Result<WindowStateParams, ControlError> {
    Ok(WindowStateParams {
        scope: read_scope(p)?,
        want_image: p.0.get("image") != Some(&Value::Bool(false)),
        window_id: p.int("windowId"),
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct ElementActionBody {
    pub(in crate::control) element: i64,
    pub(in crate::control) action: String,
    pub(in crate::control) value: Option<String>,
}

pub(in crate::control) fn element_action_body(
    p: &Args<'_>,
) -> Result<ElementActionBody, ControlError> {
    let element = p
        .int("element")
        .ok_or_else(|| ControlError::invalid("element is required"))?;
    Ok(ElementActionBody {
        element,
        action: p.string("action").unwrap_or_else(|| "press".into()),
        value: p.string("value"),
    })
}

pub(in crate::control) fn wait_id_arg(p: &Args<'_>) -> Option<u64> {
    p.int("waitId").map(cast::id64)
}

pub(in crate::control) fn cancel_wait_params(p: &Args<'_>) -> Result<u64, ControlError> {
    wait_id_arg(p).ok_or_else(|| ControlError::invalid("waitId is required"))
}

#[derive(Debug)]
pub(in crate::control) struct WaitForChangeParams {
    pub(in crate::control) window_id: Option<u32>,
    pub(in crate::control) scope: Scope,
    pub(in crate::control) conditions: watch::Conditions,
    pub(in crate::control) timeout: Duration,
    pub(in crate::control) baseline: Option<String>,
    pub(in crate::control) baseline_truncated: bool,
}

pub(in crate::control) fn wait_for_change_params(
    p: &Args<'_>,
) -> Result<WaitForChangeParams, ControlError> {
    let scope = read_scope(p)?;
    let conditions = watch::Conditions::from_json(p.0.get("conditions").unwrap_or(&Value::Null))
        .map_err(ControlError::invalid)?;
    let timeout = watch::timeout(p.number("timeoutSeconds")).map_err(ControlError::invalid)?;
    Ok(WaitForChangeParams {
        window_id: p.int("windowId").map(cast::id32),
        scope,
        conditions,
        timeout,
        baseline: p.string("baseline"),
        baseline_truncated: p.flag("baselineTruncated"),
    })
}

#[derive(Debug, PartialEq)]
pub(in crate::control) struct InputQueueParams {
    pub(in crate::control) action: Action,
    pub(in crate::control) operation: Option<String>,
    pub(in crate::control) reason: Option<String>,
    pub(in crate::control) after: Option<String>,
    pub(in crate::control) timeout: f64,
    pub(in crate::control) purpose: Option<String>,
    pub(in crate::control) expect_secs: Option<u64>,
}

pub(in crate::control) fn input_queue_params(
    p: &Args<'_>,
) -> Result<InputQueueParams, ControlError> {
    let request = p
        .int("requestId")
        .map(|id| {
            u64::try_from(id)
                .ok()
                .filter(|id| *id != 0)
                .ok_or_else(|| ControlError::invalid("requestId must be a positive integer"))
        })
        .transpose()?;
    let action = Action::parse(
        &p.string("action").unwrap_or_else(|| "status".into()),
        request,
    )
    .map_err(ControlError::invalid)?;
    let purpose = crate::control::turn::purpose_arg(p.0)?;
    let expect_secs = crate::control::turn::expect_seconds_arg(p.0)?;
    let operation = match action {
        Action::Request => Some(
            p.string("operation")
                .ok_or_else(|| ControlError::invalid("operation is required"))?,
        ),
        _ => p.string("operation"),
    };
    let reason = match action {
        Action::Request => Some(
            p.string("reason")
                .ok_or_else(|| ControlError::invalid("reason is required"))?,
        ),
        _ => p.string("reason"),
    };
    let after = match action {
        Action::Defer(_) => Some(
            p.string("after")
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| ControlError::invalid("after peer label is required for defer"))?,
        ),
        _ => p.string("after").filter(|s| !s.trim().is_empty()),
    };
    let waits = matches!(action, Action::Request | Action::Wait(_));
    let timeout = if waits {
        p.number("timeout").unwrap_or(60.0).clamp(0.0, 60.0)
    } else {
        0.0
    };
    Ok(InputQueueParams {
        action,
        operation,
        reason,
        after,
        timeout,
        purpose,
        expect_secs,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct RequestHelpParams {
    pub(in crate::control) reason: String,
    pub(in crate::control) steps: Vec<String>,
    pub(in crate::control) answers: bool,
}

pub(in crate::control) fn request_help_params(
    p: &Args<'_>,
) -> Result<RequestHelpParams, ControlError> {
    let reason = p
        .string("reason")
        .filter(|r| !r.is_empty())
        .ok_or_else(|| ControlError::invalid("reason is required"))?;
    let steps = match p.0.get("steps") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(String::from)
                    .ok_or_else(|| ControlError::invalid("steps are strings"))
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(ControlError::invalid("steps is a list of strings")),
    };
    let steps = agent_screen_model::model::help_steps(steps).map_err(ControlError::invalid)?;
    Ok(RequestHelpParams {
        reason,
        steps,
        answers: p.flag("answers"),
    })
}

pub(in crate::control) fn answer_help_params(p: &Args<'_>) -> Result<String, ControlError> {
    p.string("userInstruction")
        .filter(|w| !w.trim().is_empty())
        .ok_or_else(|| ControlError::invalid("userInstruction is required"))
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) enum RequestControlParams {
    Chat {
        words: String,
        control: Option<String>,
    },
    Resume {
        signal: u64,
        reason: String,
    },
    Ask {
        reason: String,
    },
}

pub(in crate::control) fn request_control_is_chat(p: &Args<'_>) -> bool {
    p.string("userInstruction").is_some()
}

pub(in crate::control) fn request_control_params(
    p: &Args<'_>,
) -> Result<RequestControlParams, ControlError> {
    if let Some(words) = p.string("userInstruction") {
        return Ok(RequestControlParams::Chat {
            words,
            control: p.string("control"),
        });
    }
    if let Some(reason) = p.string("resume").filter(|r| !r.trim().is_empty()) {
        let signal = p
            .int("signalId")
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| ControlError::invalid("signalId is required with resume"))?;
        return Ok(RequestControlParams::Resume { signal, reason });
    }
    let reason = p
        .string("reason")
        .filter(|r| !r.is_empty())
        .ok_or_else(|| ControlError::invalid("reason is required"))?;
    Ok(RequestControlParams::Ask { reason })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::control) struct WaitForControlParams {
    pub(in crate::control) timeout_seconds: Option<f64>,
    pub(in crate::control) done_signals: bool,
}

pub(in crate::control) fn wait_for_control_params(p: &Args<'_>) -> WaitForControlParams {
    WaitForControlParams {
        timeout_seconds: p.number("timeoutSeconds"),
        done_signals: p.flag("doneSignals"),
    }
}

pub(in crate::control) fn agent_ready_client(p: &Args<'_>) -> String {
    p.string("client")
        .unwrap_or_else(|| crate::control::ui_bridge::UNNAMED_CLIENT.into())
}

pub(in crate::control) fn report_context_session_key(p: &Args<'_>) -> String {
    p.string("sessionKey").unwrap_or_default()
}

pub(in crate::control) fn file_report_params(p: &Args<'_>) -> Result<(Filing, Via), ControlError> {
    let prefix = format!(
        "https://github.com/{}/issues/new?template={}&",
        report::REPO,
        report::TEMPLATE
    );
    let filing = Filing {
        agent: p.string("agent").unwrap_or_else(|| "An agent".into()),
        title: p
            .string("title")
            .ok_or_else(|| ControlError::invalid("title is required"))?,
        fingerprint: p.string("fingerprint").unwrap_or_default(),
        url: p
            .string("url")
            .filter(|u| u.starts_with(&prefix) && u.len() <= report::MAX_URL)
            .ok_or_else(|| ControlError::invalid(format!("url must start with {prefix}")))?,
        body: p
            .string("body")
            .unwrap_or_default()
            .chars()
            .take(20_000)
            .collect(),
    };
    let via = match p.string("via").as_deref() {
        Some("relay") => Via::Relay,
        _ => Via::Form,
    };
    Ok((filing, via))
}
