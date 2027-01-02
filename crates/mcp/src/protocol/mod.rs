//! Shared ADR 0005 control-socket protocol methods and typed request payloads.
//!
//! The MCP host serializes every request from these types, and the Linux and
//! Windows apps read them back with [`parse`]. The macOS app reads parameters
//! through `control/agent/wire/`, which cross-side tests pin to these types.

pub mod requests;

pub use agent_screen_model::control_method::ControlMethod;
pub use requests::*;

/// The request `T` in a method's `params`, or what is wrong with them.
pub fn parse<T: serde::de::DeserializeOwned>(
    params: &serde_json::Map<String, serde_json::Value>,
) -> Result<T, String> {
    T::deserialize(params).map_err(|error| format!("invalid request parameters: {error}"))
}

#[cfg(test)]
mod tests;
