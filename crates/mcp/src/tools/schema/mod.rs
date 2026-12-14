//! Schemas are written out as JSON so the model reads exactly what is here.

mod apps;
mod computer;
mod displays;
mod elements;
mod input_queue;
mod parameters;
mod support;
mod windows;

use serde_json::{Value, json};

/// The MCP annotation hints of a tool, which are four booleans by definition.
#[derive(Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "MCP defines exactly these four tool annotation hints"
)]
pub(super) struct Hints {
    pub(super) read_only: bool,
    pub(super) destructive: bool,
    pub(super) idempotent: bool,
    /// Reaches beyond the Mac: a URL in a browser, or GitHub.
    pub(super) open_world: bool,
}

pub(super) const PLAIN: Hints = Hints {
    read_only: false,
    destructive: false,
    idempotent: false,
    open_world: false,
};
pub(super) const READ_ONLY: Hints = Hints {
    read_only: true,
    ..PLAIN
};
pub(super) const OPEN_WORLD: Hints = Hints {
    open_world: true,
    ..PLAIN
};

/// Whether tool `name` only reads, so a call cut off midway is safe to
/// repeat.
pub(crate) fn read_only(name: &str) -> bool {
    definitions()
        .iter()
        .find(|t| t["name"] == name)
        .is_some_and(|t| t["annotations"]["readOnlyHint"] == true)
}

pub(super) fn tool(
    name: &str,
    title: &str,
    description: &[&str],
    input: Value,
    hints: Hints,
) -> Value {
    let mut tool = json!({
        "name": name,
        "title": title,
        "description": description.join(" "),
        "annotations": {
            "title": title,
            "readOnlyHint": hints.read_only,
            "destructiveHint": hints.destructive,
            "idempotentHint": hints.idempotent,
            "openWorldHint": hints.open_world
        }
    });
    tool["inputSchema"] = input;
    tool
}

/// Claude Code defers MCP tools behind its tool search and shows only their
/// names. A tool marked here loads upfront, so the model sees what it is for
/// before it reaches for open -a or `AppleScript`.
pub(super) fn always_load(mut tool: Value) -> Value {
    tool["_meta"] = json!({ "anthropic/alwaysLoad": true });
    tool
}

pub(crate) fn definitions() -> Vec<Value> {
    [
        support::tools(),
        displays::tools(),
        computer::tools(),
        input_queue::tools(),
        windows::tools(),
        apps::tools(),
        elements::tools(),
    ]
    .concat()
}
