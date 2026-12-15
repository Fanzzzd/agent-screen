//! Display lifecycle and screenshot parameter decoders.

use super::Args;
use crate::control::server::{ControlError, cast};
use crate::mac::screenshot::Format;
use crate::model::DisplayId;
use agent_screen_model::access;
use agent_screen_model::physical_display::Selector;
use agent_screen_model::session::Orphans;
use agent_screen_model::window_turn;
use serde_json::Value;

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
    if let Some(groups) = p.raw().get("adoptGroups").and_then(Value::as_array) {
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
    let bare = p.raw().get("adopt").map(pids).unwrap_or_default();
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
    let session_key =
        super::session_key_arg(p).ok_or_else(|| ControlError::invalid("sessionKey is required"))?;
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
    p.raw()
        .get("turns")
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
    let session_key =
        super::session_key_arg(p).ok_or_else(|| ControlError::invalid("sessionKey is required"))?;
    let selector = Selector {
        screen: p.string("screen"),
        screen_id: p
            .int("screenId")
            .or_else(|| p.int("displayId"))
            .map(cast::display_id),
    };
    let (purpose, expect_secs) = super::turn_intent_arg(p)?;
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
    let session_key = super::session_key_arg(p);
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
    let (purpose, expect_secs) = super::turn_intent_arg(p)?;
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

/// Optional `[x0, y0, x1, y1]` screenshot zoom region.
pub(in crate::control) fn region_arg(p: &Args<'_>) -> Result<Option<[f64; 4]>, ControlError> {
    match p.raw().get("region") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(r)) => {
            let nums: Vec<f64> = r.iter().filter_map(Value::as_f64).collect();
            if r.len() != 4 || nums.len() != 4 {
                return Err(ControlError::invalid("region is [x0, y0, x1, y1]"));
            }
            Ok(Some([nums[0], nums[1], nums[2], nums[3]]))
        }
        Some(_) => Err(ControlError::invalid("region is [x0, y0, x1, y1]")),
    }
}
