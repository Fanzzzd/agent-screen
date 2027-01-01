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
}

impl WindowState {
    /// The tree as text, then the window image when requested.
    pub(in crate::tools) fn content(self, depth: Option<usize>) -> Vec<Value> {
        let note = match depth {
            Some(d) if self.depth_limited => format!(
                " Deeper elements were not read; use a larger max_depth than {d}, or omit it, to read them."
            ),
            _ => String::new(),
        };
        let body = if self.snapshot.tree.trim().is_empty() {
            format!(
                "{} No controls returned.{note}{} Use computer(screenshot) for display coordinates.",
                self.header, self.strayed
            )
        } else {
            format!(
                "{} \"at (x,y)\" is an element's center in display screenshot pixels.{note}{}\n\n{}",
                self.header, self.strayed, self.snapshot.tree
            )
        };
        self.with_image(body)
    }

    /// The tree under one line that names the window, then the image.
    pub(super) fn brief(self, _depth: Option<usize>) -> Vec<Value> {
        let tree = self.snapshot.tree.trim_end();
        let body = if tree.is_empty() {
            format!(
                "{}{} It lists no elements: use at.",
                self.header, self.strayed
            )
        } else {
            format!("{}{}\n{tree}", self.header, self.strayed)
        };
        self.with_image(body)
    }

    pub(super) fn automatic(self, depth: Option<usize>) -> Vec<Value> {
        let Some(before) = &self.before else {
            return self.content(depth);
        };
        let current = &self.snapshot;
        if before.is_truncated() || current.is_truncated() || current.tree.is_empty() {
            return self.content(depth);
        }
        let update = if before == current {
            "Tree unchanged.".to_owned()
        } else if before.same_layout(current)
            && let Some(diff) = before.diff(current)
            && diff.lines().count() < current.tree.lines().count()
            && diff.len() < current.tree.len()
        {
            format!("Changed rows:\n{diff}")
        } else {
            return self.content(depth);
        };
        let body = format!("{}{} {update}", self.header, self.strayed);
        self.with_image(body)
    }

    /// What changed since the window's last tree, plus the window image when
    /// captured. With no tree before, the whole state.
    pub(in crate::tools) fn changes(self, depth: Option<usize>) -> Vec<Value> {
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
            None if before.tree != self.snapshot.tree => return self.content(depth),
            None => format!(
                "Done. Window {window}{scope}'s elements didn't change.{}",
                self.strayed
            ),
        };
        self.with_image(body)
    }

    fn with_image(self, body: String) -> Vec<Value> {
        let mut content = vec![text(body)];
        content.extend(self.image);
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

fn reason_suffix(c: Completeness) -> String {
    let reasons = c.reasons();
    if reasons.is_empty() {
        String::new()
    } else {
        format!(" ({})", reasons.describe())
    }
}

fn truncation_diff_note(before: Completeness, after: Completeness) -> String {
    let mut note = String::new();
    if before.is_truncated() {
        write!(
            note,
            " Previous baseline was truncated{}, so newly visible elements were not checked as additions.",
            reason_suffix(before)
        )
        .expect("writing to a String cannot fail");
    }
    if after.is_truncated() {
        write!(
            note,
            " Read was truncated{}, so unvisited elements were not checked for deletions.",
            reason_suffix(after)
        )
        .expect("writing to a String cannot fail");
    }
    note
}

pub(super) fn menu_truncation_note(completeness: Completeness) -> String {
    if completeness.is_complete() {
        return String::new();
    }
    format!(
        " Menu read was truncated{}, so some items or submenus may be missing.",
        reason_suffix(completeness)
    )
}

fn final_tree_completeness(reply: &Object) -> Completeness {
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

fn wait_changes(reply: &Object, prior: Option<&TreeSnapshot>, end: Completeness) -> Option<String> {
    let raw = reply.get("changes").and_then(Value::as_str);
    if end.is_complete() {
        return raw.filter(|s| !s.is_empty()).map(str::to_owned);
    }
    let aware =
        reply.contains_key("treeTruncationReasons") || reply.contains_key("truncationReasons");
    if (raw.is_none() || !aware)
        && reply.get("baselineFromAgent") == Some(&Value::Bool(true))
        && let (Some(before), Some(tree)) = (prior, reply.get("tree").and_then(Value::as_str))
    {
        return before.diff(&TreeSnapshot::new(tree, end));
    }
    let kept: Vec<_> = raw?.lines().filter(|l| !l.starts_with("- ")).collect();
    (!kept.is_empty()).then(|| kept.join("\n"))
}

fn wait_truncation_note(completeness: Completeness) -> String {
    if completeness.is_complete() {
        return String::new();
    }
    let reasons = completeness.reasons();
    if reasons.is_empty() || reasons == TruncationReasons::NODE_CAP {
        format!(
            " A read reached its budget of {} elements, so the ones it left out are not watched and none counts as gone; pass root to watch the part you need.",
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
    prior: Option<&TreeSnapshot>,
) -> (String, Option<TreeSnapshot>) {
    let waited = reply
        .get("waitedSeconds")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let text = match reply.get("outcome").and_then(Value::as_str) {
        Some(outcome @ ("fired" | "timedOut")) => {
            return wait_report(reply, prior, window, root, waited, outcome == "fired");
        }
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
    };
    (text, None)
}

fn wait_report(
    reply: &Object,
    prior: Option<&TreeSnapshot>,
    window: i64,
    root: Option<usize>,
    waited: f64,
    fired: bool,
) -> (String, Option<TreeSnapshot>) {
    let scope = root
        .map(|root| format!(", subtree [{root}]"))
        .unwrap_or_default();
    let from_agent = reply.get("baselineFromAgent") == Some(&Value::Bool(true));
    let since = if from_agent {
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
    let changes = wait_changes(reply, prior, final_completeness);
    let next = reply
        .get("tree")
        .and_then(Value::as_str)
        .filter(|_| fired || agent_screen_model::watch::shown_whole(changes.as_deref()))
        .map(|tree| TreeSnapshot::new(tree, final_completeness));
    let when = format!("after {waited} s in window {window}{scope}");
    let legend = diff_legend(Completeness::Complete, final_completeness);
    let headline = if fired {
        fired_text(reply, &when)
    } else {
        timeout_text(reply, &when)
    };
    let rest = match changes {
        Some(changes) if fired => format!(" Changes {since} ({legend}):\n\n{changes}"),
        Some(changes) => format!(
            " These changes {since} matched no condition ({legend}):\n\n{}",
            agent_screen_model::watch::first_lines(
                &changes,
                agent_screen_model::watch::SUMMARY_LINES
            )
        ),
        None if fired && final_completeness.is_truncated() => {
            format!(" No provable changes in visited elements {since}.")
        }
        None if fired => format!(" Changes {since} ({legend}):\n\n"),
        None if reply.get("elements").is_none_or(Value::is_null) => String::new(),
        None if final_completeness.is_truncated() => {
            format!(" No observed changes in visited elements {since}.")
        }
        None => format!(" Nothing changed {since}."),
    };
    (format!("{headline}{takeover}{cut}{rest}"), next)
}

fn fired_text(reply: &Object, when: &str) -> String {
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
    format!("{} {when}.{matched}", fired.join(" and "))
}

fn timeout_text(reply: &Object, when: &str) -> String {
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
    format!("timed_out {when}: no condition fired.{elements}{unanswered}{absent}")
}
