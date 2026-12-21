//! Formatting and truncation-safe diff presentation for `get_window_state`,
//! `act_on_element`, and `wait_for_change`.

use super::super::text;
use crate::control::Object;
use agent_screen_model::tree::{Completeness, TreeSnapshot, TruncationReasons};
use serde_json::Value;
use std::fmt::Write as _;

/// One window's state from the app, and the snapshot it had before.
pub(in crate::tools) struct WindowState {
    pub(in crate::tools) window: i64,
    pub(in crate::tools) root: Option<usize>,
    pub(in crate::tools) depth_limited: bool,
    /// The window and its element count.
    pub(in crate::tools) header: String,
    pub(in crate::tools) strayed: String,
    pub(in crate::tools) snapshot: TreeSnapshot,
    pub(in crate::tools) before: Option<TreeSnapshot>,
    pub(in crate::tools) image: Option<Value>,
    /// The window's App Note, as the app sent it (ADR 0037).
    pub(in crate::tools) app_note: Option<Value>,
}

impl WindowState {
    /// The tree as text, then the window image when requested.
    pub(in crate::tools) fn content(&self, depth: Option<usize>) -> Vec<Value> {
        let note = match depth {
            Some(d) if self.depth_limited => format!(
                " Deeper elements were not read; use a larger max_depth than {d}, or omit it, to read them."
            ),
            _ => String::new(),
        };
        let pictured = self.image.is_some();
        let mut content = vec![text(format!(
            "{} \"at (x,y)\" is an element's center in screenshot pixels, where the computer tool clicks{}.{note}{}\n\n{}",
            self.header,
            if pictured {
                "; the image shows just this window"
            } else {
                ""
            },
            self.strayed,
            self.snapshot.tree
        ))];
        if let Some(img) = &self.image {
            content.push(img.clone());
        }
        content
    }

    /// What changed since the window's last tree, plus the window image when
    /// captured. With no tree before, the whole state.
    pub(in crate::tools) fn changes(&self, depth: Option<usize>) -> Vec<Value> {
        let Some(before) = &self.before else {
            return self.content(depth);
        };
        let window = self.window;
        let scope = self
            .root
            .map(|root| format!(", subtree [{root}]"))
            .unwrap_or_default();
        let truncation_note = truncation_diff_note(before.completeness, self.snapshot.completeness);
        let body = match before.diff(&self.snapshot) {
            Some(changes) => {
                let legend = diff_legend(before.completeness, self.snapshot.completeness);
                format!(
                    "Done. Changes in window {window}{scope} since its last tree in the same scope ({legend}):{truncation_note}{}\n\n{changes}",
                    self.strayed
                )
            }
            None if self.snapshot.is_truncated() || before.is_truncated() => format!(
                "Done. No visited elements in window {window}{scope} changed.{truncation_note}{}",
                self.strayed
            ),
            None => format!(
                "Done. Window {window}{scope}'s elements didn't change.{}",
                self.strayed
            ),
        };
        let mut content = vec![text(body)];
        if let Some(img) = &self.image {
            content.push(img.clone());
        }
        content
    }
}

fn diff_legend(before: Completeness, after: Completeness) -> &'static str {
    match (before.is_complete(), after.is_complete()) {
        (true, true) => "+ new, ~ changed, - gone",
        (true, false) => "+ new, ~ changed; deletions omitted while truncated",
        (false, true) => "~ changed, - gone; additions omitted because baseline was truncated",
        (false, false) => "~ changed; additions and deletions omitted while truncated",
    }
}

fn truncation_diff_note(before: Completeness, after: Completeness) -> String {
    let mut note = String::new();
    if before.is_truncated() {
        let reasons = before.reasons();
        if reasons.is_empty() {
            note.push_str(
                " Previous baseline was truncated, so newly visible elements were not checked as additions.",
            );
        } else {
            write!(
                note,
                " Previous baseline was truncated ({}), so newly visible elements were not checked as additions.",
                reasons.describe()
            )
            .expect("writing to a String cannot fail");
        }
    }
    if after.is_truncated() {
        let reasons = after.reasons();
        if reasons.is_empty() {
            note.push_str(
                " Read was truncated, so unvisited elements were not checked for deletions.",
            );
        } else {
            write!(
                note,
                " Read was truncated ({}), so unvisited elements were not checked for deletions.",
                reasons.describe()
            )
            .expect("writing to a String cannot fail");
        }
    }
    note
}

pub(super) fn menu_truncation_note(completeness: Completeness) -> String {
    if completeness.is_complete() {
        return String::new();
    }
    let reasons = completeness.reasons();
    if reasons.is_empty() {
        " Menu read was truncated, so some items or submenus may be missing.".into()
    } else {
        format!(
            " Menu read was truncated ({}), so some items or submenus may be missing.",
            reasons.describe()
        )
    }
}

pub(super) fn final_tree_completeness(reply: &Object) -> Completeness {
    if reply.contains_key("treeTruncated") || reply.contains_key("treeTruncationReasons") {
        Completeness::from_wire_json(
            reply.get("treeTruncated").and_then(Value::as_bool),
            reply.get("treeTruncationReasons"),
        )
    } else {
        Completeness::from_wire_json(
            reply.get("truncated").and_then(Value::as_bool),
            reply.get("truncationReasons"),
        )
    }
}

pub(super) fn sanitize_wait_changes(
    raw: Option<&str>,
    final_completeness: Completeness,
) -> Option<String> {
    let raw = raw.filter(|s| !s.is_empty())?;
    if final_completeness.is_complete() {
        return Some(raw.to_string());
    }
    let kept: Vec<&str> = raw.lines().filter(|l| !l.starts_with("- ")).collect();
    (!kept.is_empty()).then(|| kept.join("\n"))
}

fn wait_truncation_note(completeness: Completeness) -> String {
    if completeness.is_complete() {
        return String::new();
    }
    let reasons = completeness.reasons();
    if reasons.is_empty() || reasons == TruncationReasons::NODE_CAP {
        format!(
            " A read stopped at its budget of {} elements, so elements past it are not watched and none counts as gone; pass root to watch the part you need.",
            agent_screen_model::tree::MAX_ELEMENTS
        )
    } else {
        format!(
            " A read was truncated ({}), so unvisited elements are not watched and none counts as gone; pass root to watch a smaller subtree.",
            reasons.describe()
        )
    }
}

/// What `wait_for_change` came to, for the agent: the outcome's name first,
/// then the elements, in `act_on_element`'s changes form.
pub(in crate::tools) fn wait_output(
    display: i64,
    window: i64,
    root: Option<usize>,
    reply: &Object,
) -> String {
    let waited = reply
        .get("waitedSeconds")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let scope = root
        .map(|root| format!(", subtree [{root}]"))
        .unwrap_or_default();
    let since = if reply.get("baselineFromAgent") == Some(&Value::Bool(true)) {
        "since its last tree you got in the same scope"
    } else {
        "since the call started"
    };
    let takeover = if reply.get("takeover") == Some(&Value::Bool(true)) {
        " The user is operating the display, so these changes may be theirs."
    } else {
        ""
    };
    let completeness = Completeness::from_wire_json(
        reply.get("truncated").and_then(Value::as_bool),
        reply.get("truncationReasons"),
    );
    let mut cut = wait_truncation_note(completeness);
    if reply.get("depthLimited") == Some(&Value::Bool(true)) {
        cut.push_str(" Elements deeper than max_depth are not watched.");
    }
    let final_completeness = final_tree_completeness(reply);
    let wait = Wait {
        reply,
        window,
        waited,
        scope,
        since,
        takeover,
        cut,
        final_completeness,
    };
    match reply.get("outcome").and_then(Value::as_str) {
        Some("fired") => wait.fired(),
        Some("timedOut") => wait.timed_out(),
        Some("windowClosed") => format!(
            "window_closed after {waited} s: window {window} closed during the wait. See list_windows."
        ),
        // Still open, but out of sight: never reported as closed.
        Some(outcome @ ("windowOnOtherSpace" | "windowMinimized" | "windowHidden")) => {
            let word = match outcome {
                "windowOnOtherSpace" => "window_on_other_space",
                "windowMinimized" => "window_minimized",
                _ => "window_hidden",
            };
            let advice = agent_screen_model::presence::Presence::of_outcome(outcome)
                .zip(u32::try_from(display).ok())
                .and_then(|(p, display)| p.advice(window, display))
                .unwrap_or_default();
            format!("{word} after {waited} s: {advice}.")
        }
        Some("windowLeft") => format!(
            "window_left after {waited} s: window {window} moved off display {display} and shows elsewhere. See list_windows with strays: true."
        ),
        // Window Turn (ADR 0030): it left on a visit, came back, or won't.
        Some("went") => format!(
            "went after {waited} s: window {window} went to another agent session for a while and comes back by itself (see turns). Call wait_for_change on it again: it waits until the window is back."
        ),
        Some("back") => format!(
            "back after {waited} s: window {window} is back on display {display}. It changed while away: look before you act."
        ),
        Some("gone") => format!(
            "gone after {waited} s: window {window} will not come back to you (see turns). See list_windows."
        ),
        Some("rootGone") => format!(
            "root_gone after {waited} s: element [{}] left window {window}. Call get_window_state without root to find the current tree.",
            root.unwrap_or_default()
        ),
        // Why, from an app that says (#326).
        Some("displayEnded")
            if let Some(why) = reply.get("endedMessage").and_then(Value::as_str) =>
        {
            format!("display_ended after {waited} s: {why}.")
        }
        Some("displayEnded") => format!(
            "display_ended after {waited} s: display {display} has ended. Call create_display for a new one."
        ),
        other => format!("The app answered an unknown outcome {other:?}; update Agent Screen."),
    }
}

struct Wait<'a> {
    reply: &'a Object,
    window: i64,
    waited: f64,
    /// ", subtree [n]" when the wait watched a subtree.
    scope: String,
    /// Which tree the changes are measured from.
    since: &'static str,
    takeover: &'static str,
    /// How the read was cut short, if it was.
    cut: String,
    final_completeness: Completeness,
}

impl Wait<'_> {
    fn changes(&self) -> Option<String> {
        sanitize_wait_changes(
            self.reply.get("changes").and_then(Value::as_str),
            self.final_completeness,
        )
    }

    fn legend(&self) -> &'static str {
        if self.final_completeness.is_complete() {
            "+ new, ~ changed, - gone"
        } else {
            "+ new, ~ changed; deletions omitted while truncated"
        }
    }

    fn fired(&self) -> String {
        let Self {
            reply,
            window,
            waited,
            scope,
            since,
            takeover,
            cut,
            ..
        } = self;
        let strings = |key: &str| -> Vec<&str> {
            reply
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect()
        };
        let fired = strings("fired");
        let matched = strings("matched");
        let matched = if matched.is_empty() {
            String::new()
        } else {
            format!(" Matching: {}.", matched.join("; "))
        };
        let rest = match self.changes() {
            Some(changes) => format!(" Changes {since} ({}):\n\n{changes}", self.legend()),
            None if self.final_completeness.is_truncated() => {
                format!(" No provable changes in visited elements {since}.")
            }
            None => format!(" Changes {since} ({}):\n\n", self.legend()),
        };
        format!(
            "{} after {waited} s in window {window}{scope}.{matched}{takeover}{cut}{rest}",
            fired.join(" and "),
        )
    }

    fn timed_out(&self) -> String {
        let Self {
            reply,
            window,
            waited,
            scope,
            since,
            takeover,
            cut,
            final_completeness,
        } = self;
        let elements = match reply.get("elements").and_then(Value::as_u64) {
            Some(n) => format!(" The window has {n} elements."),
            None => " The app answered no read of the window's accessibility tree: it may be busy, or Accessibility is off.".into(),
        };
        let read_ok = reply.get("elements").is_some_and(|e| !e.is_null());
        let unanswered = match reply.get("unanswered").and_then(Value::as_u64) {
            Some(n) if n > 0 && read_ok => format!(" {n} reads got no answer from the app."),
            _ => String::new(),
        };
        let absent = if reply.get("disappearsAbsent") == Some(&Value::Bool(true)) {
            " No element matched disappears in the tree it compared with, so nothing could disappear."
        } else {
            ""
        };
        let rest = match self.changes() {
            Some(changes) => format!(
                " These changes {since} matched no condition ({}):\n\n{}",
                self.legend(),
                agent_screen_model::watch::first_lines(
                    &changes,
                    agent_screen_model::watch::SUMMARY_LINES
                )
            ),
            None if read_ok && final_completeness.is_truncated() => {
                format!(" No observed changes in visited elements {since}.")
            }
            None if read_ok => format!(" Nothing changed {since}."),
            None => String::new(),
        };
        format!(
            "timed_out after {waited} s in window {window}{scope}: no condition fired.{elements}{unanswered}{absent}{takeover}{cut}{rest}"
        )
    }
}
