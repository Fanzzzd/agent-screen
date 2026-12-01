//! The side of the user's screens Agent Displays park on (ADR 0026), the
//! user's setting in Settings. Kept in `park-side-<instance>.json` in the
//! state folder, so the e2e instance never changes the developer's side.
//!
//! The file holds `{"side": "left"}` or `{"side": "right"}`. A value this
//! version doesn't know, such as a later "auto", reads as the default,
//! right, and stays in the file until the user picks a side.

use agent_screen_model::arrangement::Side;
use serde_json::{Value, json};
use std::path::PathBuf;

fn path() -> PathBuf {
    let instance = agent_screen_mcp::endpoint::instance().unwrap_or_else(|| "default".into());
    agent_screen_mcp::endpoint::state_dir().join(format!("park-side-{instance}.json"))
}

/// The side in the file, right without one.
pub fn load() -> Side {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|v| v.get("side").and_then(Value::as_str).and_then(Side::parse))
        .unwrap_or_default()
}

pub fn save(side: Side) {
    let path = path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let text = json!({ "side": side.as_str() }).to_string();
    if let Err(error) = std::fs::write(&path, text) {
        log::warn!("park side: {}: {error}", path.display());
    }
}
