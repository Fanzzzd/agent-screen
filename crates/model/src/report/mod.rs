//! Bug reports an agent files with `report_issue` (ADR 0024): what the
//! agent said, redacted, with the facts the app adds, as the fields of the
//! repository's bug report form; the duplicate and "already fixed" checks;
//! and the menu bar's queue of reports waiting for the user's consent.
//!
//! Reports are public. Redaction replaces the user's data it can recognize:
//! known names and window titles, quoted text, links, host names,
//! addresses, paths, file names, email addresses, keys and encoded data.
//! Tool-call arguments keep only Agent Screen's own values. Free text it
//! can't recognize stays, so the user reviews a report before it is sent.

use serde_json::{Map, Value, json};
use std::fmt::Write as _;

mod filing;
mod redactor;

pub use filing::{
    Filed, Filing, Found, Pending, Reported, Reports, State, Verdict, Via, judge, older,
    parse_search, search_query,
};
pub use redactor::{
    DATA, EMAIL, FILE, HOST, LINK, PATH, PRIVATE, REMOVED, Redactor, SECRET, TEXT, TITLE,
};

/// The public repository reports go to.
pub const REPO: &str = "Fanzzzd/agent-screen";
/// The bug report form whose fields a report fills.
pub const TEMPLATE: &str = "bug_report.yml";
/// GitHub answers a longer new-issue URL with an error page.
pub const MAX_URL: usize = 8000;
const MAX_TITLE: usize = 120;
const MAX_FIELD: usize = 2000;
const MAX_STEPS: usize = 30;
const MAX_LOG: usize = 30;

fn cap(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

// MARK: The agent's draft

/// Whether the agent can make the failure happen again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reproducible {
    Always,
    Sometimes,
    Once,
    Unknown,
}

impl Reproducible {
    pub fn parse(s: Option<&str>) -> Result<Self, String> {
        match s {
            None | Some("unknown") => Ok(Self::Unknown),
            Some("always") => Ok(Self::Always),
            Some("sometimes") => Ok(Self::Sometimes),
            Some("once") => Ok(Self::Once),
            Some(other) => Err(format!(
                "reproducible must be always, sometimes, once or unknown, not {other}"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Sometimes => "sometimes",
            Self::Once => "once",
            Self::Unknown => "unknown",
        }
    }
}

/// One step the agent took: a tool call, or a sentence.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Call {
        tool: String,
        arguments: Map<String, Value>,
        result: Option<String>,
    },
    Note(String),
}

/// What the agent wrote, before redaction.
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub title: String,
    pub steps: Vec<Step>,
    pub expected: String,
    pub actual: String,
    pub reproducible: Reproducible,
    /// The Agent Screen tool that misbehaved.
    pub tool: Option<String>,
    /// The error text the tool returned, exactly.
    pub error: Option<String>,
}

fn required(args: &Map<String, Value>, key: &str) -> Result<String, String> {
    optional(args, key)?
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("{key} is required"))
}

fn optional(args: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

impl Draft {
    /// The tool's arguments, checked.
    pub fn from_args(args: &Map<String, Value>) -> Result<Self, String> {
        // `steps` are sentences and `calls` tool calls: plain lists, as
        // every client's schema converter takes. A call in `steps` works too.
        let list = |key: &str| match args.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(items)) => Ok(items.clone()),
            Some(_) => Err(format!("{key} must be a list")),
        };
        let items: Vec<Value> = list("steps")?.into_iter().chain(list("calls")?).collect();
        let steps = items
            .iter()
            .take(MAX_STEPS)
            .map(|item| match item {
                Value::String(s) => Ok(Step::Note(s.clone())),
                Value::Object(o) => {
                    let tool = o
                        .get("tool")
                        .and_then(Value::as_str)
                        .ok_or("each call needs tool")?
                        .to_string();
                    let arguments = match o.get("arguments") {
                        None | Some(Value::Null) => Map::new(),
                        Some(Value::Object(a)) => a.clone(),
                        Some(_) => return Err("a call's arguments must be an object".into()),
                    };
                    let result = o.get("result").and_then(Value::as_str).map(String::from);
                    Ok(Step::Call {
                        tool,
                        arguments,
                        result,
                    })
                }
                _ => Err(
                    "each step is a string, and each call {tool, arguments, result}".to_string(),
                ),
            })
            .collect::<Result<_, String>>()?;
        Ok(Self {
            title: required(args, "title")?,
            steps,
            expected: required(args, "expected")?,
            actual: required(args, "actual")?,
            reproducible: Reproducible::parse(optional(args, "reproducible")?.as_deref())?,
            tool: optional(args, "tool")?,
            error: optional(args, "error")?,
        })
    }
}

// MARK: The app's facts

/// What the app adds that the agent can't know.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Facts {
    pub version: String,
    pub revision: Option<String>,
    pub dirty: Option<bool>,
    pub macos: Option<String>,
    pub client: Option<String>,
    pub client_version: Option<String>,
    pub aerospace: Option<bool>,
    /// The session's `get_diagnostics` report: compiled build fields only.
    pub diagnostics: Value,
    /// Display-log lines about the session's displays, newest last,
    /// before redaction.
    pub log: Vec<String>,
}

/// A client's name or version as it said it, kept only when plain.
fn label(s: Option<&str>) -> String {
    s.map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 60
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" ._()+-/".contains(&b))
        })
        .unwrap_or("unknown")
        .to_string()
}

// MARK: The report

/// A field of the bug report form, as its id in the template, its label as
/// GitHub shows it, and its text.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub id: &'static str,
    pub label: &'static str,
    pub text: String,
}

/// A redacted report: exactly what leaves the Mac.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub title: String,
    pub fields: Vec<Field>,
    /// Names the failure across reports: the tool and its error, with
    /// numbers and user data taken out. Duplicates share it.
    pub fingerprint: String,
    pub version: String,
}

impl Report {
    pub fn field(&self, id: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|f| f.id == id)
            .map(|f| f.text.as_str())
    }

    /// The issue body GitHub makes from the form: a heading per field.
    pub fn body(&self) -> String {
        self.fields
            .iter()
            .filter(|f| !f.text.is_empty())
            .map(|f| format!("### {}\n\n{}", f.label, f.text))
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// The report for the user to review on the card: the title and what
    /// the agent wrote first, where the user's words could be, then the
    /// app's facts. The same text as `body`, in another order.
    pub fn review(&self) -> String {
        const AGENT: &[&str] = &["steps", "expected", "actual", "logs", "more"];
        let agent = self.fields.iter().filter(|f| AGENT.contains(&f.id));
        let facts = self.fields.iter().filter(|f| !AGENT.contains(&f.id));
        std::iter::once(format!("### Title\n\n{}", self.title))
            .chain(
                agent
                    .chain(facts)
                    .filter(|f| !f.text.is_empty())
                    .map(|f| format!("### {}\n\n{}", f.label, f.text)),
            )
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    pub fn to_json(&self) -> Value {
        let fields: Map<String, Value> = self
            .fields
            .iter()
            .map(|f| (f.id.to_string(), json!(f.text)))
            .collect();
        json!({
            "title": self.title,
            "fields": fields,
            "fingerprint": self.fingerprint,
            "version": self.version,
        })
    }
}

/// The draft's numbered steps, redacted, one per line.
fn redacted_steps(draft: &Draft, redactor: &Redactor) -> String {
    draft
        .steps
        .iter()
        .enumerate()
        .map(|(i, step)| match step {
            Step::Note(note) => format!("{}. {}", i + 1, redactor.text(note)),
            Step::Call {
                tool,
                arguments,
                result,
            } => {
                let tool = if redactor.known_word(tool) {
                    tool.as_str()
                } else {
                    "[another tool]"
                };
                let mut line = format!(
                    "{}. `{tool}` {}",
                    i + 1,
                    Value::Object(redactor.arguments(arguments))
                );
                if let Some(result) = result {
                    write!(line, " → {}", cap(&redactor.text(result), 300))
                        .expect("writing to a String cannot fail");
                }
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Redact the draft and fill the form's fields.
pub fn prepare(draft: &Draft, facts: &Facts, redactor: &Redactor) -> Report {
    let title = cap(&redactor.text(draft.title.trim()), MAX_TITLE);
    let steps = redacted_steps(draft, redactor);
    let tool = draft
        .tool
        .as_deref()
        .filter(|t| redactor.known_word(t))
        .map(String::from);
    let error = draft.error.as_deref().map(|e| redactor.text(e));
    let mut actual = redactor.text(&draft.actual);
    if let Some(error) = &error {
        write!(
            actual,
            "\n\nError from `{}`:\n\n```text\n{}\n```",
            tool.as_deref().unwrap_or("Agent Screen"),
            cap(error, 600)
        )
        .expect("writing to a String cannot fail");
    }
    let log: Vec<String> = facts
        .log
        .iter()
        .rev()
        .take(MAX_LOG)
        .rev()
        .map(|l| cap(&redactor.text(l), 300))
        .collect();
    let fingerprint = fingerprint(tool.as_deref(), error.as_deref(), &title);
    let diagnostics = serde_json::to_string_pretty(&facts.diagnostics).unwrap_or_default();
    let fields = vec![
        Field {
            id: "diagnostics",
            label: "App and MCP diagnostics, versions and builds",
            text: format!(
                "Agent Screen {} ({}{})\n\n{}",
                label(Some(&facts.version)),
                facts
                    .revision
                    .as_deref()
                    .map(|r| r.chars().take(12).collect::<String>())
                    .unwrap_or_else(|| "revision unknown".into()),
                if facts.dirty == Some(true) {
                    ", dirty"
                } else {
                    ""
                },
                diagnostics
            ),
        },
        Field {
            id: "macos",
            label: "macOS version",
            text: label(facts.macos.as_deref()),
        },
        Field {
            id: "agent",
            label: "MCP client and agent",
            text: format!(
                "{} {}",
                label(facts.client.as_deref()),
                label(facts.client_version.as_deref())
            ),
        },
        Field {
            id: "steps",
            label: "Steps to reproduce",
            text: cap(if steps.is_empty() { "unknown" } else { &steps }, MAX_FIELD),
        },
        Field {
            id: "expected",
            label: "Expected",
            text: cap(&redactor.text(&draft.expected), MAX_FIELD),
        },
        Field {
            id: "actual",
            label: "Actual",
            text: cap(&actual, MAX_FIELD),
        },
        Field {
            id: "logs",
            label: "Logs",
            text: log.join("\n"),
        },
        Field {
            id: "more",
            label: "Anything else",
            text: format!(
                "Filed by the agent with report_issue. Reproducible: {}. AeroSpace: {}.\nReport fingerprint: {fingerprint}",
                draft.reproducible.as_str(),
                match facts.aerospace {
                    Some(true) => "yes",
                    Some(false) => "no",
                    None => "unknown",
                }
            ),
        },
    ];
    Report {
        title,
        fields,
        fingerprint,
        version: facts.version.clone(),
    }
}

/// `agentscreen-` and 12 hex digits of an FNV-1a hash over the tool and its
/// error with digits and markers folded, or over the title when the agent
/// named neither.
pub fn fingerprint(tool: Option<&str>, error: Option<&str>, title: &str) -> String {
    fn fold(s: &str) -> String {
        let mut out = String::new();
        let mut space = false;
        for c in s.to_lowercase().chars() {
            if c.is_ascii_digit() {
                if !out.ends_with('#') {
                    out.push('#');
                }
                space = false;
            } else if c.is_whitespace() {
                if !space && !out.is_empty() {
                    out.push(' ');
                }
                space = true;
            } else {
                out.push(c);
                space = false;
            }
        }
        out.trim().to_string()
    }
    let source = match (tool, error) {
        (None, None) => fold(title),
        _ => format!("{}|{}", tool.unwrap_or(""), fold(error.unwrap_or(""))),
    };
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in source.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("agentscreen-{:012x}", hash >> 16)
}

// MARK: The new-issue URL

/// Percent-encoding for a URL's query value.
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            write!(out, "%{b:02X}").expect("writing to a String cannot fail");
        }
    }
    out
}

fn form_url_of(title: &str, fields: &[(&str, &str)]) -> String {
    let mut url = format!(
        "https://github.com/{REPO}/issues/new?template={TEMPLATE}&title={}",
        encode(title)
    );
    for (id, text) in fields {
        if !text.is_empty() {
            write!(url, "&{id}={}", encode(text)).expect("writing to a String cannot fail");
        }
    }
    url
}

/// The prefilled bug report form, at most `MAX_URL` long. A long report
/// loses its log lines first, then its diagnostics, then the end of its
/// longest field; the URL says so.
pub fn form_url(report: &Report) -> (String, bool) {
    const CUT: &str = "(Shortened to fit GitHub's link. The agent has the full report.)";
    let mut fields: Vec<(&str, String)> = report
        .fields
        .iter()
        .map(|f| (f.id, f.text.clone()))
        .collect();
    let build = |fields: &[(&str, String)]| {
        let pairs: Vec<(&str, &str)> = fields.iter().map(|(i, t)| (*i, t.as_str())).collect();
        form_url_of(&report.title, &pairs)
    };
    let url = build(&fields);
    if url.len() <= MAX_URL {
        return (url, false);
    }
    for id in ["logs", "diagnostics"] {
        if let Some(field) = fields.iter_mut().find(|(i, _)| *i == id) {
            field.1 = if id == "diagnostics" {
                field.1.lines().next().unwrap_or_default().to_string() + "\n\n" + CUT
            } else {
                CUT.into()
            };
        }
        let url = build(&fields);
        if url.len() <= MAX_URL {
            return (url, true);
        }
    }
    // Cut the longest field until it fits.
    loop {
        let longest = fields
            .iter_mut()
            .max_by_key(|(_, t)| t.len())
            .expect("fields");
        let keep = longest.1.chars().count() * 3 / 4;
        longest.1 = longest.1.chars().take(keep).collect::<String>() + "…";
        let url = build(&fields);
        if url.len() <= MAX_URL || keep == 0 {
            return (url, true);
        }
    }
}

#[cfg(test)]
mod tests;
