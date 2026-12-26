//! The git commit this build comes from, for diagnostics and crash reports.
//! Any edit changes the answer and rebuilds this crate, so only the apps
//! depend on it and hand it to `agent_screen_mcp::diagnostics`.

/// The full hash of the commit, or `unknown` outside a git checkout.
pub const REVISION: &str = env!("AGENTSCREEN_REVISION");
/// Whether the checkout had uncommitted changes: `true`, `false` or `unknown`.
pub const DIRTY: &str = env!("AGENTSCREEN_DIRTY");
