//! Local NDJSON Unix control socket server, in-process MCP host pipe, and method dispatch.

pub(crate) mod dispatch;
#[cfg(test)]
mod element_tests;
pub(crate) mod server;
mod takeover;

pub(crate) use agent_screen_mcp::ControlError;
use serde_json::{Map, Value};

pub(crate) type Params = Map<String, Value>;

pub(crate) type Reply = Result<Map<String, Value>, ControlError>;

/// The request `T` in a method's `params`.
fn parse<T: serde::de::DeserializeOwned>(params: &Params) -> Result<T, ControlError> {
    agent_screen_mcp::protocol::parse(params).map_err(ControlError::invalid)
}
