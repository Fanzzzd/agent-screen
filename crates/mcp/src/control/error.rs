use super::Object;
use serde_json::{Value, json};

/// Control-socket error codes dispatched on by `crates/mcp` (ADR 0005).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    NotFound,
    OffScreen,
    Ended,
    Unavailable,
    Other,
}

impl ErrorCode {
    pub fn parse(code: &str) -> Self {
        match code {
            "not_found" => Self::NotFound,
            "off_screen" => Self::OffScreen,
            "ended" => Self::Ended,
            "unavailable" => Self::Unavailable,
            _ => Self::Other,
        }
    }
}

/// A request the Agent Screen app refused or could not serve.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ControlError {
    /// `invalid`, `not_found`, `ended`, `takeover`, `failed`, or
    /// `unavailable` when the app is not running.
    pub code: String,
    pub message: String,
    /// For `ended`: true when the current running app confirmed this ending
    /// applies to the calling session (its own display or closed by the user),
    /// so a surviving v1 host must not rewrite it as a prior-run app quit.
    pub current_run: bool,
    /// For `input_pending`: structured shared Input Queue summary across sessions (#412).
    pub queue: Option<Vec<Value>>,
    /// The `turns` entries and `turnsNote` an error reply carried (ADR
    /// 0030), as a result's: collected the same way (#542).
    pub turns: Option<Box<Object>>,
}

impl ControlError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            current_run: false,
            queue: None,
            turns: None,
        }
    }

    #[must_use]
    pub fn with_current_run(mut self, current_run: bool) -> Self {
        self.current_run = current_run;
        self
    }

    /// The error reply's `turns` and `turnsNote`, when it has entries.
    pub(crate) fn with_turns_of(mut self, error: &Value) -> Self {
        if let Some(entries) = error.get("turns").filter(|t| t.is_array()) {
            let mut turns = Object::new();
            turns.insert("turns".into(), entries.clone());
            if let Some(note) = error.get("turnsNote").filter(|n| n.is_string()) {
                turns.insert("turnsNote".into(), note.clone());
            }
            self.turns = Some(Box::new(turns));
        }
        self
    }

    #[must_use]
    pub fn with_queue(mut self, queue: Option<Vec<Value>>) -> Self {
        self.queue = queue;
        self
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("not_found", message)
    }

    pub fn takeover(message: impl Into<String>) -> Self {
        Self::new("takeover", message)
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::new("failed", message)
    }

    pub fn cancelled() -> Self {
        Self::failed("the call was cancelled")
    }

    /// The `error` object of a reply on the wire.
    pub fn into_wire(self) -> Value {
        let mut error = json!({ "code": self.code, "message": self.message });
        if self.current_run {
            error["currentRun"] = json!(true);
        }
        if let Some(queue) = self.queue {
            error["queue"] = json!(queue);
        }
        if let (Some(turns), Value::Object(error)) = (self.turns, &mut error) {
            error.extend(*turns);
        }
        error
    }

    pub fn code_kind(&self) -> ErrorCode {
        ErrorCode::parse(&self.code)
    }
}

/// Task handle that can be aborted when an [`AbortOnDrop`] guard is dropped.
pub trait Abortable {
    fn abort_task(&self);
}

impl Abortable for tokio::task::AbortHandle {
    fn abort_task(&self) {
        self.abort();
    }
}

impl<T> Abortable for tokio::task::JoinHandle<T> {
    fn abort_task(&self) {
        self.abort();
    }
}

/// Aborts a spawned Tokio task on drop unless awaited to completion first.
pub struct AbortOnDrop<H: Abortable>(pub H);

impl<H: Abortable> Drop for AbortOnDrop<H> {
    fn drop(&mut self) {
        self.0.abort_task();
    }
}
