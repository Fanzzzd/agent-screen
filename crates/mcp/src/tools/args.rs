use super::schema::parameters::{
    AtStepEndParam, Coordinate, InSecondsParam, PurposeParam, TurnParam,
};
use crate::control::{ControlError, Object};
use serde::Deserialize;
use serde::de::{DeserializeOwned, Deserializer, Error as _, Visitor};
use serde_json::Value;

/// Validated Window Turn + negotiation intent parsed once per tool call (ADR 0030).
pub(crate) struct ValidatedTurn {
    pub(crate) turn: Option<TurnParam>,
    pub(crate) purpose: Option<String>,
    pub(crate) in_seconds: Option<u64>,
    pub(crate) at_step_end: bool,
}

impl ValidatedTurn {
    pub(crate) fn parse(
        turn: Option<TurnParam>,
        purpose: Option<PurposeParam>,
        in_seconds: Option<InSecondsParam>,
        at_step_end: Option<AtStepEndParam>,
    ) -> Result<Self, ControlError> {
        let purpose = parse_purpose(purpose.map(|p| p.0))?;
        let (in_seconds, at_step_end) =
            parse_turn_promise(turn, in_seconds.map(|s| s.0), at_step_end.map(|b| b.0))?;
        Ok(Self {
            turn,
            purpose,
            in_seconds,
            at_step_end,
        })
    }
}

/// Deserialize a tool's typed parameter struct from the incoming MCP argument map,
/// preserving the JSON field path on failure.
pub(crate) fn decode<T: DeserializeOwned>(args: &Object) -> Result<T, ControlError> {
    serde_path_to_error::deserialize(Value::Object(args.clone())).map_err(|err| {
        let path = err.path().to_string();
        let inner = err.into_inner();
        let message = if path.is_empty() || path == "." {
            inner.to_string()
        } else {
            format!("{path}: {inner}")
        };
        ControlError::invalid(message)
    })
}

/// Accepts JSON integers and exact whole floats (e.g. `3.0` from JS/Python clients).
pub(crate) fn whole_i64<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    struct Whole;
    impl Visitor<'_> for Whole {
        type Value = i64;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an integer")
        }
        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<i64, E> {
            Ok(v)
        }
        fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<i64, E> {
            i64::try_from(v).map_err(|_| E::custom("integer out of range"))
        }
        fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<i64, E> {
            const EXACT: f64 = 9_007_199_254_740_992.0; // 2^53
            if v.fract() == 0.0 && v.abs() <= EXACT {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "a whole number within 2^53 fits an i64"
                )]
                Ok(v as i64)
            } else {
                Err(E::custom("expected an integer"))
            }
        }
    }
    d.deserialize_any(Whole)
}

#[derive(Deserialize)]
struct WholeNum(#[serde(deserialize_with = "whole_i64")] i64);

pub(crate) fn opt_whole_i64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Option::<WholeNum>::deserialize(d).map(|v| v.map(|n| n.0))
}

pub(crate) fn whole_u32<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let n = whole_i64(d)?;
    u32::try_from(n).map_err(|_| D::Error::custom("must be a non-negative integer"))
}

pub(super) fn require_coordinate(
    value: Option<Coordinate>,
    action: &str,
) -> Result<(f64, f64), ControlError> {
    value
        .map(|c| (c.0[0], c.0[1]))
        .ok_or_else(|| ControlError::invalid(format!("coordinate is required for {action}")))
}

pub(super) fn require_text(value: Option<String>, action: &str) -> Result<String, ControlError> {
    value
        .filter(|t| !t.is_empty())
        .ok_or_else(|| ControlError::invalid(format!("text is required for {action}")))
}

pub(super) fn parse_user_instruction(raw: Option<String>) -> Result<Option<String>, ControlError> {
    raw.map(|w| agent_screen_model::access::user_instruction(&w))
        .transpose()
        .map_err(ControlError::invalid)
}

pub(super) fn parse_purpose(raw: Option<String>) -> Result<Option<String>, ControlError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > agent_screen_model::window_turn::PURPOSE_MAX {
        return Err(ControlError::invalid(format!(
            "purpose must be at most {} characters",
            agent_screen_model::window_turn::PURPOSE_MAX
        )));
    }
    Ok(Some(trimmed.to_string()))
}

pub(super) fn parse_expect_seconds(value: Option<i64>) -> Result<Option<u64>, ControlError> {
    value
        .map(|v| negotiation_seconds("expect_seconds", v))
        .transpose()
}

fn negotiation_seconds(key: &str, value: i64) -> Result<u64, ControlError> {
    let max = agent_screen_model::window_turn::MAX_NEGOTIATION_SECS;
    match u64::try_from(value) {
        Ok(seconds) if (1..=max).contains(&seconds) => Ok(seconds),
        _ => Err(ControlError::invalid(format!(
            "{key} must be between 1 and {max}"
        ))),
    }
}

pub(super) fn parse_turn_promise(
    turn: Option<TurnParam>,
    in_seconds: Option<i64>,
    at_step_end: Option<bool>,
) -> Result<(Option<u64>, bool), ControlError> {
    let in_seconds = in_seconds
        .map(|v| negotiation_seconds("in_seconds", v))
        .transpose()?;
    let at_step_end = at_step_end.unwrap_or(false);
    if (in_seconds.is_some() || at_step_end) && turn != Some(TurnParam::Free) {
        return Err(ControlError::invalid(
            "in_seconds and at_step_end require turn: \"free\"",
        ));
    }
    Ok((in_seconds, at_step_end))
}

/// computer's duration for `action`: 1 s by default, refused past `max`
/// instead of cut short without a word.
pub(super) fn duration(seconds: Option<f64>, action: &str, max: f64) -> Result<f64, ControlError> {
    let seconds = seconds.unwrap_or(1.0);
    if !(0.0..=max).contains(&seconds) {
        let more = if action == "wait" {
            "; call wait again to wait longer"
        } else {
            ""
        };
        return Err(ControlError::invalid(format!(
            "duration for {action} is 0 to {max} seconds{more}"
        )));
    }
    Ok(seconds)
}
