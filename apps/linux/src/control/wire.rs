//! Typed parameter helpers for reading ADR 0005 control-socket JSON objects.

use crate::control::ControlError;
use agent_screen_model::model::DisplayId;
use serde_json::{Map, Value};

pub(crate) struct Args<'a>(&'a Map<String, Value>);

impl<'a> Args<'a> {
    pub(crate) const fn new(map: &'a Map<String, Value>) -> Self {
        Self(map)
    }

    pub(crate) fn raw(&self) -> &'a Map<String, Value> {
        self.0
    }

    pub(crate) fn opt_str(&self, key: &str) -> Option<&'a str> {
        self.0.get(key).and_then(Value::as_str)
    }

    pub(crate) fn req_str(&self, key: &str) -> Result<&'a str, ControlError> {
        self.opt_str(key)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ControlError::invalid(format!("{key} is required")))
    }

    pub(crate) fn opt_bool(&self, key: &str) -> Option<bool> {
        self.0.get(key).and_then(Value::as_bool)
    }

    pub(crate) fn opt_i64(&self, key: &str) -> Option<i64> {
        self.0.get(key).and_then(Value::as_i64)
    }

    pub(crate) fn req_i64(&self, key: &str) -> Result<i64, ControlError> {
        self.opt_i64(key)
            .ok_or_else(|| ControlError::invalid(format!("{key} is required")))
    }

    pub(crate) fn opt_u64(&self, key: &str) -> Option<u64> {
        self.0.get(key).and_then(Value::as_u64)
    }

    pub(crate) fn opt_usize(&self, key: &str) -> Option<usize> {
        self.opt_u64(key).and_then(|v| usize::try_from(v).ok())
    }

    pub(crate) fn opt_f64(&self, key: &str) -> Option<f64> {
        self.0.get(key).and_then(Value::as_f64)
    }

    pub(crate) fn req_f64(&self, key: &str) -> Result<f64, ControlError> {
        self.opt_f64(key)
            .ok_or_else(|| ControlError::invalid(format!("{key} is required")))
    }

    pub(crate) fn opt_display_id(&self) -> Option<DisplayId> {
        self.opt_i64("displayId")
            .and_then(|v| DisplayId::try_from(v).ok())
    }

    pub(crate) fn req_display_id(&self) -> Result<DisplayId, ControlError> {
        self.opt_display_id()
            .ok_or_else(|| ControlError::invalid("displayId is required"))
    }

    pub(crate) fn string_list(&self, key: &str) -> Vec<String> {
        self.0
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect()
    }

    pub(crate) fn opt_region(&self) -> Option<[f64; 4]> {
        let arr = self.0.get("region")?.as_array()?;
        if arr.len() != 4 {
            return None;
        }
        Some([
            arr[0].as_f64()?,
            arr[1].as_f64()?,
            arr[2].as_f64()?,
            arr[3].as_f64()?,
        ])
    }
}
