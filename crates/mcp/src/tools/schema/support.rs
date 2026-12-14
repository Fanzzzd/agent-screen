//! Tools for diagnostics and bug reports.

use super::parameters::object;
use super::{OPEN_WORLD, READ_ONLY, tool};
use serde_json::{Value, json};

pub(super) fn tools() -> Vec<Value> {
    vec![
        tool(
            "get_diagnostics",
            "Collect bug report diagnostics",
            &[
                "Collect build metadata for THIS MCP process and the responding Agent Screen app, for a bug report a person files by hand.",
                "To report an Agent Screen bug yourself, call report_issue, which includes this report.",
                "Works before create_display. Starts nothing, changes nothing and uploads nothing.",
            ],
            object(json!({}), &[]),
            READ_ONLY,
        ),
        tool(
            "report_issue",
            "Report an Agent Screen bug",
            &[
                "Report a bug in Agent Screen itself: one of its tools failed, hung or did something other than its description says.",
                "Not for bugs in the app you operate, and not for your own mistakes. Call it once per failure, in the session where it happened.",
                "Agent Screen adds its versions, your client's name, this session's diagnostics and its log lines.",
                "Reports are public. Known private patterns are redacted, but not every private word can be:",
                "write only about Agent Screen's behavior, never what the user typed or what a window showed.",
                "The report waits on a card under Agent Screen's menu bar icon until the user reviews and submits it; nothing leaves the Mac before.",
                "The result shows the report as it would be sent and a status: waiting_for_user, duplicate (with the known issue's number),",
                "fixed_in_newer_release (ask the user to update), already_reported, too_many or off. Tell the user what happened.",
            ],
            object(
                json!({
                    "title": { "type": "string", "description": "One line naming the failure, such as \"computer left_click on a Safari tab does nothing\"." },
                    "steps": {
                        "type": "array",
                        "description": "What you did, in order, as sentences about Agent Screen's tools.",
                        "items": { "type": "string" }
                    },
                    "calls": {
                        "type": "array",
                        "description": "The Agent Screen tool calls that led to the failure, in order. Arguments keep only handles, coordinates, actions and sizes; text, titles, URLs and paths are removed.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "tool": { "type": "string" },
                                "arguments": { "type": "object" },
                                "result": { "type": "string", "description": "What the call returned, shortened." }
                            },
                            "required": ["tool"]
                        }
                    },
                    "expected": { "type": "string", "description": "What you expected to happen." },
                    "actual": { "type": "string", "description": "What happened instead." },
                    "reproducible": { "type": "string", "enum": ["always", "sometimes", "once", "unknown"], "description": "Whether doing it again fails again. Default unknown." },
                    "tool": { "type": "string", "description": "The Agent Screen tool that failed, such as computer." },
                    "error": { "type": "string", "description": "The error text that tool returned, exactly. Reports with the same tool and error count as the same failure." }
                }),
                &["title", "expected", "actual"],
            ),
            OPEN_WORLD,
        ),
    ]
}
