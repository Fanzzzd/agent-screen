//! Local NDJSON Unix control socket server, in-process MCP host pipe, and method dispatch.

pub(crate) mod dispatch;
#[cfg(test)]
mod element_tests;
pub(crate) mod server;
mod takeover;
pub(crate) mod wire;

use serde_json::{Map, Value, json};

pub(crate) type Reply = Result<Map<String, Value>, ControlError>;

/// Error returned over the ADR 0005 control socket.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{code}: {message}")]
pub(crate) struct ControlError {
    pub code: &'static str,
    pub message: String,
    pub current_run: bool,
}

impl ControlError {
    pub(crate) fn with_code(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            current_run: false,
        }
    }

    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::with_code("invalid", message)
    }

    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self::with_code("not_found", message)
    }

    pub(crate) fn ended(message: impl Into<String>, current_run: bool) -> Self {
        Self {
            code: "ended",
            message: message.into(),
            current_run,
        }
    }

    pub(crate) fn takeover(message: impl Into<String>) -> Self {
        Self::with_code("takeover", message)
    }

    pub(crate) fn failed(message: impl Into<String>) -> Self {
        Self::with_code("failed", message)
    }

    pub(crate) fn into_wire(self) -> Value {
        let mut obj = json!({
            "code": self.code,
            "message": self.message,
        });
        if self.current_run {
            obj["currentRun"] = json!(true);
        }
        obj
    }
}
