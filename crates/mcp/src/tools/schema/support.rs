//! Tools for diagnostics and bug reports.

use super::{OPEN_WORLD, READ_ONLY, tool};
use crate::control::ControlError;
use agent_screen_model::report::{Draft, Reproducible, Step};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value};

#[derive(Deserialize, JsonSchema)]
#[expect(
    clippy::empty_structs_with_brackets,
    reason = "braced empty struct derives an empty JSON object schema instead of null"
)]
pub(crate) struct EmptyParams {}

#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReproducibleParam {
    Always,
    Sometimes,
    Once,
    Unknown,
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct ReportCallParam {
    pub(crate) tool: String,
    pub(crate) arguments: Option<Map<String, Value>>,
    /// What the call returned, shortened.
    pub(crate) result: Option<String>,
}

/// A `steps` item: advertised as a string in the tool schema, while also
/// accepting a `{tool, arguments, result}` call object from lenient clients.
#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum StepParam {
    Note(String),
    Call(ReportCallParam),
}

impl JsonSchema for StepParam {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        String::schema_name()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        String::json_schema(generator)
    }
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct ReportIssueParams {
    /// Write in English. One line naming the failure, such as "computer left_click on a Safari tab does nothing".
    pub(crate) title: String,
    /// Write in English. What you did, in order, as sentences about Agent Screen's tools.
    pub(crate) steps: Option<Vec<StepParam>>,
    /// The Agent Screen tool calls that led to the failure, in order. Arguments keep only handles, coordinates, actions and sizes; text, titles, URLs and paths are removed.
    pub(crate) calls: Option<Vec<ReportCallParam>>,
    /// Write in English. What you expected to happen.
    pub(crate) expected: String,
    /// Write in English. What happened instead.
    pub(crate) actual: String,
    /// Whether doing it again fails again. Default unknown.
    pub(crate) reproducible: Option<ReproducibleParam>,
    /// The Agent Screen tool that failed, such as computer.
    pub(crate) tool: Option<String>,
    /// The error text that tool returned, exactly. Reports with the same tool and error count as the same failure.
    pub(crate) error: Option<String>,
}

impl ReportIssueParams {
    pub(crate) fn into_draft(self) -> Result<Draft, ControlError> {
        let notes = self.steps.unwrap_or_default().into_iter().map(|s| match s {
            StepParam::Note(note) => Step::Note(note),
            StepParam::Call(c) => Step::Call {
                tool: c.tool,
                arguments: c.arguments.unwrap_or_default(),
                result: c.result,
            },
        });
        let calls = self
            .calls
            .unwrap_or_default()
            .into_iter()
            .map(|c| Step::Call {
                tool: c.tool,
                arguments: c.arguments.unwrap_or_default(),
                result: c.result,
            });
        let reproducible = match self.reproducible.unwrap_or(ReproducibleParam::Unknown) {
            ReproducibleParam::Always => Reproducible::Always,
            ReproducibleParam::Sometimes => Reproducible::Sometimes,
            ReproducibleParam::Once => Reproducible::Once,
            ReproducibleParam::Unknown => Reproducible::Unknown,
        };
        Draft {
            title: self.title,
            steps: notes.chain(calls).collect(),
            expected: self.expected,
            actual: self.actual,
            reproducible,
            tool: self.tool,
            error: self.error,
        }
        .validate()
        .map_err(ControlError::invalid)
    }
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
                "Write every prose field (title, steps, expected, actual) in English, even when you chat with the user or operate an app in another language: the issue tracker is public and English, and reports are deduplicated by fingerprint. Keep tool and error names verbatim.",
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
