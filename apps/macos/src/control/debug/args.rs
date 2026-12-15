//! Loosely typed JSON parameter reader restricted to test-only `control/debug`
//! methods (`debugShow`, `debugTakeover`, `debugSnapshot`, ...).
//!
//! Production control handlers under `control/agent` and `control/phone` never
//! receive `DebugArgs`; they receive the sealed `agent::Args` wrapper and must
//! decode every field through `control/agent/wire`.

use crate::control::agent::{Args, Params, whole_int};
use crate::control::server::ControlError;
use serde_json::Value;

pub(in crate::control) struct DebugArgs<'a>(pub(super) &'a Params);

impl<'a> DebugArgs<'a> {
    pub(super) fn new(params: &'a Params) -> Self {
        Self(params)
    }

    pub(super) fn as_args(&self) -> Args<'a> {
        Args::new(self.0)
    }

    pub(in crate::control) fn string(&self, key: &str) -> Option<String> {
        self.0.get(key)?.as_str().map(String::from)
    }

    pub(in crate::control) fn number(&self, key: &str) -> Option<f64> {
        self.0.get(key)?.as_f64()
    }

    pub(in crate::control) fn int(&self, key: &str) -> Option<i64> {
        whole_int(self.0.get(key)?)
    }

    pub(in crate::control) fn bool(&self, key: &str) -> Option<bool> {
        self.0.get(key)?.as_bool()
    }

    pub(in crate::control) fn flag(&self, key: &str) -> bool {
        self.bool(key) == Some(true)
    }

    pub(in crate::control) fn require(&self, key: &str) -> Result<f64, ControlError> {
        self.number(key)
            .ok_or_else(|| ControlError::invalid(format!("{key} is required")))
    }

    /// A string a debug method cannot run without: missing, empty or not a
    /// string is an error, never an empty default.
    pub(in crate::control) fn require_str(&self, key: &str) -> Result<&str, ControlError> {
        self.0
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ControlError::invalid(format!("{key} must be a non-empty string")))
    }

    /// An integer a debug method cannot run without: missing or not a number
    /// is an error, never `0`.
    pub(in crate::control) fn require_int(&self, key: &str) -> Result<i64, ControlError> {
        self.int(key)
            .ok_or_else(|| ControlError::invalid(format!("{key} must be an integer")))
    }
}
