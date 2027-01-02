//! Window management, launch, accessibility element, and watch parameter decoders.

use super::Args;
use crate::control::agent::Params;
use crate::control::agent::launch::open_target;
use crate::control::server::{ControlError, cast};
use crate::model::{DisplayId, Disposition, FrameRequest};
use agent_screen_mcp::protocol::OwnWindowRequest;
use agent_screen_model::access;
use agent_screen_model::tree::{Completeness, Scope};
use agent_screen_model::{watch, window_turn};
use serde_json::{Value, json};
use std::time::Duration;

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
    let (purpose, expect_secs) = super::turn_intent_arg(p)?;
    Ok(PlaceConsentParams {
        words: p
            .string("userInstruction")
            .map(|w| access::user_instruction(&w))
            .transpose()
            .map_err(ControlError::invalid)?,
        timeout: p.number("timeoutSeconds"),
        intent: window_turn::Intent {
            purpose,
            expect_secs,
        },
    })
}

/// Raw `app` and `open` fields shared by desktop and phone `launchApp`.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct LaunchFields {
    pub(in crate::control) app: Option<String>,
    pub(in crate::control) open: Option<String>,
}

pub(in crate::control) fn launch_fields(p: &Args<'_>) -> LaunchFields {
    LaunchFields {
        app: p.string("app").filter(|s| !s.is_empty()),
        open: p.string("open"),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct LaunchTargetParams {
    pub(in crate::control) app: String,
    pub(in crate::control) open: Option<String>,
}

pub(in crate::control) fn launch_target_params(
    p: &Args<'_>,
) -> Result<LaunchTargetParams, ControlError> {
    let fields = launch_fields(p);
    let app = fields
        .app
        .ok_or_else(|| ControlError::invalid("app is required"))?;
    let open = fields.open.map(|t| open_target(&t)).transpose()?;
    Ok(LaunchTargetParams { app, open })
}

/// What an `OwnWindowRequest` asks for.
pub(in crate::control) struct OwnWindow {
    pub(in crate::control) app: Option<String>,
    pub(in crate::control) window: Option<u32>,
    pub(in crate::control) first: Option<DisplayId>,
}

pub(in crate::control) fn own_window(p: &Args<'_>) -> Option<OwnWindow> {
    let id = |key| {
        let id = p.raw().get(key)?.as_u64()?;
        u32::try_from(id).ok()
    };
    OwnWindowRequest::is(p.raw()).then(|| OwnWindow {
        app: p.string("ownWindowOf").filter(|s| !s.is_empty()),
        window: id("ownWindow"),
        first: id("firstDisplay"),
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct LaunchProcessParams {
    pub(in crate::control) arguments: Vec<String>,
    pub(in crate::control) environment: Vec<(String, String)>,
}

pub(in crate::control) fn launch_process_params(
    p: &Args<'_>,
) -> Result<LaunchProcessParams, ControlError> {
    let arguments = match p.raw().get("arguments") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(String::from)
                    .ok_or_else(|| ControlError::invalid("arguments are strings"))
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(ControlError::invalid("arguments is a list of strings")),
    };
    let environment = match p.raw().get("environment") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(k, v)| {
                v.as_str()
                    .map(|v| (k.clone(), v.to_string()))
                    .ok_or_else(|| ControlError::invalid("environment values are strings"))
            })
            .collect::<Result<_, _>>()?,
        Some(_) => {
            return Err(ControlError::invalid(
                "environment maps variable names to strings",
            ));
        }
    };
    if environment
        .iter()
        .any(|(k, _)| k.is_empty() || k.contains('='))
    {
        return Err(ControlError::invalid(
            "environment names are non-empty, without =",
        ));
    }
    Ok(LaunchProcessParams {
        arguments,
        environment,
    })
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
    let apps: Vec<String> = p
        .raw()
        .get("apps")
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

pub(in crate::control) fn has_disposition(p: &Args<'_>) -> bool {
    p.raw().contains_key("disposition")
}

pub(in crate::control) fn disposition_arg(p: &Args<'_>) -> Result<Disposition, ControlError> {
    p.string("disposition")
        .and_then(|d| Disposition::parse(&d))
        .ok_or_else(|| ControlError::invalid("disposition must be keep or close"))
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) enum SetDispositionParams {
    TurnOnly,
    Disposition {
        window_id: Option<i64>,
        disposition: Disposition,
    },
}

pub(in crate::control) fn set_disposition_params(
    p: &Args<'_>,
) -> Result<SetDispositionParams, ControlError> {
    if !has_disposition(p) {
        if super::turn_arg(p)?.is_none() && super::purpose_arg(p)?.is_none() {
            return Err(ControlError::invalid(
                "disposition, turn, or purpose is required",
            ));
        }
        return Ok(SetDispositionParams::TurnOnly);
    }
    Ok(SetDispositionParams::Disposition {
        window_id: p.int("windowId"),
        disposition: disposition_arg(p)?,
    })
}

/// Optional traversal scope is strict even on the raw control socket,
/// matching `int_gate::whole` so whole floats such as `2.0` behave the same
/// as integer literals.
pub(in crate::control) fn read_scope(p: &Args<'_>) -> Result<Scope, ControlError> {
    let number = |key: &str| match p.raw().get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => crate::control::agent::int_gate::whole(value)
            .and_then(|n| usize::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| ControlError::invalid(format!("{key} must be a non-negative integer"))),
    };
    Ok(Scope {
        root: number("root")?,
        max_depth: number("maxDepth")?,
    })
}

/// The one element to number instead of the whole tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::control) struct FindParams {
    pub(in crate::control) name: String,
    /// The row the element is in, where it is in one.
    pub(in crate::control) row: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::control) struct WindowStateParams {
    pub(in crate::control) scope: Scope,
    pub(in crate::control) want_image: bool,
    pub(in crate::control) find: Option<FindParams>,
    pub(in crate::control) window_id: Option<i64>,
}

pub(in crate::control) fn window_state_params(
    p: &Args<'_>,
) -> Result<WindowStateParams, ControlError> {
    Ok(WindowStateParams {
        scope: read_scope(p)?,
        want_image: p.raw().get("image") != Some(&Value::Bool(false)),
        find: p.string("find").map(|name| FindParams {
            name,
            row: p.raw().get("row") == Some(&Value::Bool(true)),
        }),
        window_id: p.int("windowId"),
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::control) struct ElementActionBody {
    pub(in crate::control) element: i64,
    pub(in crate::control) action: String,
    pub(in crate::control) value: Option<String>,
}

pub(in crate::control) fn reads_element(p: &Args<'_>) -> bool {
    use agent_screen_model::direct_input::{ElementOpKind, classify_element_action};
    p.raw()
        .get("action")
        .and_then(Value::as_str)
        .and_then(classify_element_action)
        == Some(ElementOpKind::ReadOnly)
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

pub(in crate::control) fn real_input_param(
    p: &Args<'_>,
    action: &str,
) -> Result<Option<bool>, ControlError> {
    let real_input = match p.raw().get("realInput") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err(ControlError::invalid("realInput must be true or false")),
    };
    if real_input == Some(true) && !matches!(action, "press" | "right_click") {
        return Err(ControlError::invalid(
            "real_input applies to right_click or press on a menu item of an Electron app's menu bar",
        ));
    }
    Ok(real_input)
}

/// The windows a queued element action's click may go to (`element_click`):
/// None for an agent's own click, which goes wherever its point is.
pub(in crate::control) fn own_windows(p: &Args<'_>) -> Option<Vec<u32>> {
    let own = p.raw().get("ownWindows")?.as_array()?;
    Some(
        own.iter()
            .filter_map(|w| w.as_u64().and_then(|w| u32::try_from(w).ok()))
            .collect(),
    )
}

/// What names an element action in the Input Queue, so the same call
/// again finds the click it waits as (`front_queue::rejoin`).
pub(in crate::control) fn element_operation(p: &Args<'_>) -> String {
    let field = |key: &str| p.raw().get(key).cloned().unwrap_or(Value::Null);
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

/// Copy the session, the pictures it has and negotiation metadata from an `elementAction` request into
/// the synthesized `click` parameters queued on its behalf.
pub(in crate::control) fn copy_element_click_context(p: &Args<'_>, params: &mut Params) {
    for key in ["sessionKey", super::SAW_SHOTS, "purpose", "expectSeconds"] {
        if let Some(value) = p.raw().get(key) {
            params.insert(key.into(), value.clone());
        }
    }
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
    pub(in crate::control) baseline_completeness: Completeness,
}

pub(in crate::control) fn wait_for_change_params(
    p: &Args<'_>,
) -> Result<WaitForChangeParams, ControlError> {
    let scope = read_scope(p)?;
    let conditions =
        watch::Conditions::from_json(p.raw().get("conditions").unwrap_or(&Value::Null))
            .map_err(ControlError::invalid)?;
    let timeout = watch::timeout(p.number("timeoutSeconds")).map_err(ControlError::invalid)?;
    let baseline_completeness = Completeness::from_wire_json(
        p.raw().get("baselineTruncated").and_then(Value::as_bool),
        p.raw().get("baselineTruncationReasons"),
    );
    Ok(WaitForChangeParams {
        window_id: p.int("windowId").map(cast::id32),
        scope,
        conditions,
        timeout,
        baseline: p.string("baseline"),
        baseline_completeness,
    })
}
