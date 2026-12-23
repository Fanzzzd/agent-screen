//! Shared ADR 0005 control-socket protocol methods and typed request payloads.
//!
//! The MCP host (`crates/mcp`) serializes every production request through these
//! typed definitions, and the menu bar app (`apps/macos`) parses and routes
//! production methods through [`ControlMethod`] and its predicates, backed by
//! cross-side wire tests pinning app-side parameter reads against serialized
//! request structs.

pub mod requests;

pub use agent_screen_model::control_method::ControlMethod;
pub use requests::*;

#[cfg(test)]
mod tests;
