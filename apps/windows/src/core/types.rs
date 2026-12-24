//! Public core data structures and control error types for [`super::WindowsCore`].

use crate::win::background::Press;
use crate::win::capture::CaptureCapabilities;
use crate::win::ccd::ScreenRect;
use crate::win::sudovda::{AdapterLuid, ProtocolVersion, WinGuid};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use thiserror::Error;

/// Control dispatch error returned over the Named Pipe wire protocol.
#[derive(Debug, Clone, Error)]
#[error("{code}: {message}")]
pub struct CoreError {
    pub code: &'static str,
    pub message: String,
    pub extra: Option<Map<String, Value>>,
}

impl CoreError {
    pub fn invalid(msg: impl Into<String>) -> Self {
        Self {
            code: "invalid",
            message: msg.into(),
            extra: None,
        }
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self {
            code: "not_found",
            message: msg.into(),
            extra: None,
        }
    }

    pub fn forbidden(msg: impl Into<String>) -> Self {
        Self {
            code: "forbidden",
            message: msg.into(),
            extra: None,
        }
    }

    pub fn failed(msg: impl Into<String>) -> Self {
        Self {
            code: "failed",
            message: msg.into(),
            extra: None,
        }
    }

    pub fn input_pending(
        request_id: u64,
        waiting_on: &'static str,
        msg: impl Into<String>,
        queue: Vec<Value>,
    ) -> Self {
        let mut extra = Map::new();
        extra.insert("requestId".into(), json!(request_id));
        extra.insert("waitingOn".into(), json!(waiting_on));
        extra.insert("queue".into(), Value::Array(queue));
        Self {
            code: "input_pending",
            message: msg.into(),
            extra: Some(extra),
        }
    }

    pub fn into_wire(self) -> Value {
        let mut obj = Map::new();
        obj.insert("code".into(), json!(self.code));
        obj.insert("message".into(), json!(self.message));
        if let Some(extra) = self.extra {
            for (k, v) in extra {
                obj.insert(k, v);
            }
        }
        Value::Object(obj)
    }
}

/// A live virtual display created by this Windows host process.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedDisplay {
    pub display_id: u64,
    pub monitor_guid: WinGuid,
    pub adapter_luid: AdapterLuid,
    pub target_id: u32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub bounds: ScreenRect,
    pub session_key: String,
    #[serde(skip)]
    pub label: String,
    #[serde(skip)]
    pub client: String,
    #[serde(skip)]
    pub owner_connection: u64,
    #[serde(skip)]
    pub authorized_windows: HashMap<u64, u32>,
    #[serde(skip)]
    pub(super) handovers: HashMap<u64, super::handover::Home>,
    #[serde(skip)]
    pub focused_window: Option<u64>,
    /// The agent's mouseDown that waits for its mouseUp.
    #[serde(skip)]
    pub(super) pressed: Option<Pressed>,
    #[serde(skip)]
    pub cursor_pos: Option<(f64, f64)>,
}

/// A held button.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Pressed {
    pub(super) hwnd: u64,
    /// The app that had the window then. Windows may give its number to another one.
    pub(super) pid: u32,
    pub(super) press: Press,
}

/// Machine-readable host diagnostics snapshot.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowsDiagnostics {
    pub platform: &'static str,
    pub version: &'static str,
    pub pipe_endpoint: String,
    pub state_dir: String,
    pub sudovda_available: bool,
    pub sudovda_protocol: Option<ProtocolVersion>,
    pub sudovda_error: Option<String>,
    pub capture: CaptureCapabilities,
    pub active_displays: usize,
    pub managed_displays: usize,
    pub pending_cleanup: usize,
    pub watchdog_error: Option<String>,
}

impl ManagedDisplay {
    /// What `createDisplay` answers.
    pub(super) fn created_reply(&self, reused: bool) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert("displayId".into(), json!(self.display_id));
        out.insert("width".into(), json!(self.width));
        out.insert("height".into(), json!(self.height));
        out.insert("scale".into(), json!(1.0));
        out.insert("reused".into(), json!(reused));
        out.insert("bounds".into(), json!(self.bounds));
        out.insert("monitorGuid".into(), json!(self.monitor_guid));
        out.insert("adapterLuid".into(), json!(self.adapter_luid));
        out.insert("targetId".into(), json!(self.target_id));
        out
    }
}
