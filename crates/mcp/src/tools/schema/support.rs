//! Tools for diagnostics and bug reports.

use super::{OPEN_WORLD, READ_ONLY, tool};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::empty_structs_with_brackets,
    reason = "braced empty struct derives an empty JSON object schema instead of null"
)]
struct EmptyParams {}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ReproducibleParam {
    Always,
    Sometimes,
    Once,
    Unknown,
}

#[derive(Deserialize, JsonSchema)]
#[expect(dead_code, reason = "fields exist to derive the MCP tool JSON schema")]
struct ReportCallParam {
    tool: String,
    arguments: Option<Map<String, Value>>,
    #[schemars(description = "What the call returned, shortened.")]
    result: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "fields exist to derive the MCP tool JSON schema")]
struct ReportIssueParams {
    #[schemars(
        description = "One line naming the failure, such as \"computer left_click on a Safari tab does nothing\"."
    )]
    title: String,
    #[schemars(description = "What you did, in order, as sentences about Agent Screen's tools.")]
    steps: Option<Vec<String>>,
    #[schemars(
        description = "The Agent Screen tool calls that led to the failure, in order. Arguments keep only handles, coordinates, actions and sizes; text, titles, URLs and paths are removed."
    )]
    calls: Option<Vec<ReportCallParam>>,
    #[schemars(description = "What you expected to happen.")]
    expected: String,
    #[schemars(description = "What happened instead.")]
    actual: String,
    #[schemars(description = "Whether doing it again fails again. Default unknown.")]
    reproducible: Option<ReproducibleParam>,
    #[schemars(description = "The Agent Screen tool that failed, such as computer.")]
    tool: Option<String>,
    #[schemars(
        description = "The error text that tool returned, exactly. Reports with the same tool and error count as the same failure."
    )]
    error: Option<String>,
}

pub(super) fn tools() -> Vec<Value> {
    vec![
        tool::<EmptyParams>(
            "get_diagnostics",
            "Collect bug report diagnostics",
            &[
                "Collect build metadata for THIS MCP process and the responding Agent Screen app, for a bug report a person files by hand.",
                "To report an Agent Screen bug yourself, call report_issue, which includes this report.",
                "Works before create_display. Starts nothing, changes nothing and uploads nothing.",
            ],
            READ_ONLY,
        ),
        tool::<ReportIssueParams>(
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
            OPEN_WORLD,
        ),
    ]
}
