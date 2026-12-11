//! Helpers for the test scripts in `src/bin`: the debug app, the control
//! socket, the MCP server, real pointer input and screen captures.
//!
//! Some scripts drive the real cursor, so they wait for the user to leave
//! the keyboard and pointer alone, and put everything back: the cursor, the
//! front app, the AeroSpace workspace and the installed Agent Screen.

mod app;
mod commands;
mod display_budget;
mod fixtures;
mod input;
mod runner;
mod screen;
mod state;
mod viewer;
mod windows;

pub mod agentbrowser_cases;
mod agentbrowser_server;
pub mod budget;
pub mod control;
pub mod manifest;
pub mod mcp;
pub mod plan;
pub mod select;
pub mod sharedbrowser_cases;
mod sharedbrowser_queue;
pub mod visual;

pub use app::*;
pub use commands::*;
pub use control::Control;
pub use display_budget::*;
pub use fixtures::*;
pub use input::*;
pub use mcp::{McpClient, ToolResult, Window};
pub use runner::*;
pub use screen::*;
pub use serde_json::{Value, json};
pub use state::*;
pub use viewer::*;
pub use windows::*;

use std::path::{Path, PathBuf};
use std::time::Duration;

/// The repository root.
pub fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
}

/// Where tools, captures and copies of the app go: `target/e2e`.
pub fn out() -> PathBuf {
    root().join("target/e2e")
}

pub fn env_is(name: &str, value: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v == value)
}

/// A count from the environment: unset or empty is the fallback, and
/// anything that isn't a number runs nothing.
pub fn env_count(name: &str, fallback: f64) -> f64 {
    match std::env::var(name) {
        Ok(v) if !v.is_empty() => v.trim().parse().unwrap_or(f64::NAN),
        _ => fallback,
    }
}

/// Milliseconds since 1970, to make names unique.
pub fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub fn sleep_ms(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// A string as JSON writes it.
pub fn quoted(s: &str) -> String {
    Value::from(s).to_string()
}

/// The first `n` characters of `s`.
pub fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}
