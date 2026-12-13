use crate::control::{ControlError, Object};
use agent_screen_model::tree::Scope;
use serde_json::Value;

/// Typed access to a tool's arguments. Errors read like the TypeScript
/// server's schema failures, so the model gets the same feedback.
pub(super) struct Args<'a>(pub(super) &'a Object);

impl Args<'_> {
    pub(super) fn int(&self, key: &str) -> Result<Option<i64>, ControlError> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value
                .as_i64()
                .or_else(|| {
                    // Integers a double holds exactly, which is what a client
                    // that sends 3.0 for 3 means.
                    const EXACT: f64 = 9_007_199_254_740_992.0; // 2^53
                    value
                        .as_f64()
                        .filter(|f| f.fract() == 0.0 && f.abs() <= EXACT)
                        .map(|f| {
                            #[expect(
                                clippy::cast_possible_truncation,
                                reason = "a whole number within 2^53 fits an i64"
                            )]
                            let whole = f as i64;
                            whole
                        })
                })
                .map(Some)
                .ok_or_else(|| ControlError::invalid(format!("{key} must be an integer"))),
        }
    }

    pub(super) fn require_int(&self, key: &str) -> Result<i64, ControlError> {
        self.int(key)?
            .ok_or_else(|| ControlError::invalid(format!("{key} is required")))
    }

    pub(super) fn number(&self, key: &str) -> Result<Option<f64>, ControlError> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value
                .as_f64()
                .filter(|f| f.is_finite())
                .map(Some)
                .ok_or_else(|| ControlError::invalid(format!("{key} must be a finite number"))),
        }
    }

    pub(super) fn string(&self, key: &str) -> Result<Option<String>, ControlError> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(ControlError::invalid(format!("{key} must be a string"))),
        }
    }

    pub(super) fn bool(&self, key: &str) -> Result<Option<bool>, ControlError> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => Err(ControlError::invalid(format!(
                "{key} must be true or false"
            ))),
        }
    }

    pub(super) fn flag(&self, key: &str) -> bool {
        self.0.get(key) == Some(&Value::Bool(true))
    }

    pub(super) fn user_instruction(&self) -> Result<Option<String>, ControlError> {
        self.string("user_instruction")?
            .map(|w| agent_screen_model::access::user_instruction(&w))
            .transpose()
            .map_err(ControlError::invalid)
    }

    pub(super) fn one_of(
        &self,
        key: &str,
        allowed: &[&str],
    ) -> Result<Option<String>, ControlError> {
        let value = self.string(key)?;
        if let Some(v) = &value
            && !allowed.contains(&v.as_str())
        {
            return Err(ControlError::invalid(format!(
                "{key} must be one of {}",
                allowed.join(", ")
            )));
        }
        Ok(value)
    }

    pub(super) fn coordinate(&self, key: &str) -> Result<Option<(f64, f64)>, ControlError> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Array(items)) if items.len() == 2 => {
                match (
                    items[0].as_f64().filter(|f| f.is_finite()),
                    items[1].as_f64().filter(|f| f.is_finite()),
                ) {
                    (Some(x), Some(y)) => Ok(Some((x, y))),
                    _ => Err(ControlError::invalid(format!(
                        "{key} must be [x, y] numbers"
                    ))),
                }
            }
            Some(_) => Err(ControlError::invalid(format!("{key} must be [x, y]"))),
        }
    }
}

pub(super) fn require_coordinate(
    value: Option<(f64, f64)>,
    action: &str,
) -> Result<(f64, f64), ControlError> {
    value.ok_or_else(|| ControlError::invalid(format!("coordinate is required for {action}")))
}

pub(super) fn require_text(value: Option<String>, action: &str) -> Result<String, ControlError> {
    value
        .filter(|t| !t.is_empty())
        .ok_or_else(|| ControlError::invalid(format!("text is required for {action}")))
}

pub(super) fn parse_purpose(a: &Args<'_>) -> Result<Option<String>, ControlError> {
    let Some(raw) = a.string("purpose")? else {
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

pub(super) fn parse_expect_seconds(a: &Args<'_>) -> Result<Option<u64>, ControlError> {
    let Some(v) = a.int("expect_seconds")? else {
        return Ok(None);
    };
    negotiation_seconds("expect_seconds", v).map(Some)
}

/// A seconds argument that sets how long a turn negotiation may run.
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
    a: &Args<'_>,
    turn: Option<&str>,
) -> Result<(Option<u64>, bool), ControlError> {
    let in_seconds = match a.int("in_seconds")? {
        None => None,
        Some(v) => Some(negotiation_seconds("in_seconds", v)?),
    };
    let at_step_end = a.bool("at_step_end")?.unwrap_or(false);
    if (in_seconds.is_some() || at_step_end) && turn != Some("free") {
        return Err(ControlError::invalid(
            "in_seconds and at_step_end require turn: \"free\"",
        ));
    }
    Ok((in_seconds, at_step_end))
}

fn max_depth_arg(a: &Args<'_>) -> Result<Option<usize>, ControlError> {
    match a.int("max_depth")? {
        Some(d) if d < 0 => Err(ControlError::invalid("max_depth must be 0 or more")),
        d => Ok(d.map(|d| usize::try_from(d).unwrap_or(usize::MAX))),
    }
}

pub(super) fn scope_arg(a: &Args<'_>) -> Result<Scope, ControlError> {
    let root = match a.0.get("root") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| ControlError::invalid("root must be a non-negative integer"))?,
        ),
    };
    Ok(Scope {
        root,
        max_depth: max_depth_arg(a)?,
    })
}

/// computer's duration for `action`: 1 s by default, refused past `max`
/// instead of cut short without a word.
pub(super) fn duration(a: &Args<'_>, action: &str, max: f64) -> Result<f64, ControlError> {
    let seconds = a.number("duration")?.unwrap_or(1.0);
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
