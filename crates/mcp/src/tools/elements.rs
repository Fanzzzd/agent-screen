use super::args::parse_expect_seconds;
use super::queue::{note_text, unseen_note};
use super::schema::elements::{
    ActOnElementParams, ElementActionParam, ElementResultParam, GetWindowStateParams,
    WaitForChangeParams,
};
use super::schema::parameters::tree_scope;
use super::windows::strayed_note;
use super::{Output, reply_image, text};
use crate::control::{Control, ControlError, ErrorCode, Object};
use crate::protocol::{
    CancelWaitForChangeRequest, ControlMethod, DisplayOnlyRequest, ElementActionRequest,
    WaitConditionsRequest, WaitElementMatchRequest, WaitForChangeRequest, WindowStateRequest,
};
use crate::session::Session;
use agent_screen_model::tree::{Completeness, Scope, TreeSnapshot, TruncationReasons};
use serde_json::Value;
use std::fmt::Write as _;
use tokio_util::sync::CancellationToken;

pub(super) async fn get_window_state(
    p: GetWindowStateParams,
    session: &Session,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let scope = tree_scope(p.root, p.max_depth);
    let depth = scope.max_depth;
    let state = window_state(
        control,
        p.display_id.0,
        p.window_id.0,
        scope,
        p.image.unwrap_or(true),
        cancel,
    )
    .await?;
    let mut content = state.content(depth);
    if let Some(note) = unseen_note(state.app_note.as_ref(), session, control) {
        content.insert(0, text(note_text(&note)));
    }
    Ok(Output::Content(content))
}

pub(super) async fn wait_for_change(
    p: WaitForChangeParams,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let display = p.display_id.0;
    let window = p.window_id.0;
    let scope = tree_scope(p.root, p.max_depth);
    let conditions = WaitConditionsRequest {
        changed: p.changed,
        appears: p.appears.map(|m| WaitElementMatchRequest {
            role: m.role,
            text: m.text,
        }),
        disappears: p.disappears.map(|m| WaitElementMatchRequest {
            role: m.role,
            text: m.text,
        }),
    };
    let conditions_json = serde_json::to_value(&conditions).expect("conditions");
    // The app checks the same rules, before it reads anything.
    agent_screen_model::watch::Conditions::from_json(&conditions_json)
        .map_err(ControlError::invalid)?;
    let timeout =
        agent_screen_model::watch::timeout(p.timeout_seconds).map_err(ControlError::invalid)?;
    let wait = super::next_wait_id();
    let baseline = control.last_tree(display, window, scope);
    let wait_request = WaitForChangeRequest {
        display_id: display,
        window_id: window,
        root: scope.root,
        max_depth: scope.max_depth,
        conditions,
        timeout_seconds: timeout.as_secs_f64(),
        baseline: baseline.as_ref().map(|b| b.tree.clone()),
        baseline_truncated: baseline.as_ref().is_some_and(TreeSnapshot::is_truncated),
        baseline_truncation_reasons: baseline
            .as_ref()
            .map_or_else(Vec::new, |b| b.completeness.wire_owned_tags()),
        wait_id: wait,
    };
    // The client cancelled the call: stop the app's reads too.
    let reply = control
        .call_cancellable_wait(
            ControlMethod::WaitForChange,
            &wait_request,
            ControlMethod::CancelWaitForChange,
            &CancelWaitForChangeRequest { wait_id: wait },
            cancel,
        )
        .await?;
    // Drop cached baselines when the window or display leaves scope so reused
    // IDs never diff against stale state.
    let outcome = reply.get("outcome").and_then(Value::as_str);
    match outcome {
        Some("windowClosed" | "windowLeft" | "gone") => {
            control.invalidate_window_trees(display, window);
        }
        Some("displayEnded") => control.invalidate_display_trees(display),
        _ => {}
    }
    // The tree becomes the one the agent got only if it saw every
    // change; otherwise the next comparison still shows the rest.
    let fired = outcome == Some("fired");
    let changes = reply.get("changes").and_then(Value::as_str);
    if let Some(tree) = reply.get("tree").and_then(Value::as_str)
        && (fired || agent_screen_model::watch::shown_whole(changes))
    {
        // The tree's own read, not whether any read of the wait was cut.
        let completeness = Completeness::from_wire_json(
            reply.get("treeTruncated").and_then(Value::as_bool),
            reply.get("treeTruncationReasons"),
        );
        control.record_tree(
            display,
            window,
            scope,
            TreeSnapshot::new(tree, completeness),
        );
    }
    Ok(Output::Content(vec![text(wait_output(
        display, window, scope.root, &reply,
    ))]))
}

pub(super) async fn act_on_element(
    p: ActOnElementParams,
    purpose: Option<String>,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let display = p.display_id.0;
    let window = p.window_id.0;
    let result = p.result.unwrap_or(ElementResultParam::State);
    let scope = tree_scope(p.root, p.max_depth);
    if p.real_input.is_some()
        && !matches!(
            p.action,
            ElementActionParam::Press | ElementActionParam::RightClick
        )
    {
        return Err(ControlError::invalid(
            "real_input applies to right_click or press on a menu item of an Electron app's menu bar",
        ));
    }
    let expect_seconds = parse_expect_seconds(p.expect_seconds.map(|v| v.0))?;
    let reply = control
        .call_cancellable(
            ControlMethod::ElementAction,
            &ElementActionRequest {
                display_id: display,
                window_id: window,
                element: p.element,
                action: p.action.as_ref().to_string(),
                value: p.value,
                real_input: p.real_input,
                root: scope.root,
                max_depth: scope.max_depth,
                purpose,
                expect_seconds,
            },
            cancel,
        )
        .await?;
    if p.action == ElementActionParam::ReadText {
        let field = |key: &str| reply.get(key).and_then(Value::as_str).map(String::from);
        let mut out = String::new();
        if let Some(selected) = field("selected") {
            write!(out, "Selected:\n{selected}\n\n").ok();
        }
        if let Some(value) = field("text") {
            write!(out, "Value:\n{value}").ok();
        }
        return Ok(Output::Content(vec![text(out.trim_end().to_string())]));
    }
    if let Some(menu) = reply.get("menu").and_then(Value::as_str) {
        return Ok(Output::Content(vec![text(format!(
            "The menu's items, still closed; press one to choose it. Numbers continue the window's tree.\n\n{menu}"
        ))]));
    }
    if cancel.is_cancelled() {
        return Err(ControlError::cancelled());
    }
    // A word on how the app took the action, before what it shows.
    let note = reply.get("note").and_then(Value::as_str).map(String::from);
    let noted = |output: Result<Output, ControlError>| match (output, &note) {
        (Ok(Output::Content(mut content)), Some(note)) => {
            content.insert(0, text(note.clone()));
            Ok(Output::Content(content))
        }
        (output, _) => output,
    };
    // Read the tree first. Capture the display last so the menu snapshot
    // used for the next click matches the image the agent saw (ADR 0028).
    if p.action == ElementActionParam::RightClick
        && p.real_input == Some(true)
        && result != ElementResultParam::None
    {
        let mut output =
            noted(read_after_action(control, display, window, scope, result, false, cancel).await)?;
        if cancel.is_cancelled() {
            return Err(ControlError::cancelled());
        }
        let shot = control
            .call_cancellable(
                ControlMethod::Screenshot,
                &crate::protocol::FollowUpRequest {
                    display_id: display,
                    settle: true,
                    news: true,
                },
                cancel,
            )
            .await;
        if cancel.is_cancelled() {
            return Err(ControlError::cancelled());
        }
        if let Output::Content(content) = &mut output {
            if let Some(image) = shot.ok().as_ref().and_then(reply_image) {
                content.push(text(format!("Screenshot of display {display}.")));
                content.push(image);
            } else {
                content.push(text(
                    "The right click ran. Take a display screenshot before choosing a menu item.",
                ));
            }
        }
        return Ok(output);
    }
    // The window state shows the action's result once the display
    // stops changing. Skip the window picture when result is "none".
    if let Err(error) = control
        .call_cancellable(
            ControlMethod::Settle,
            &DisplayOnlyRequest {
                display_id: display,
            },
            cancel,
        )
        .await
    {
        if cancel.is_cancelled() {
            return Err(error);
        }
        return noted(Ok(Output::Content(vec![text(format!(
            "Done. The action ran, but waiting for the display to settle failed: {}. Do not repeat the action; check with get_window_state.",
            error.message
        ))])));
    }
    let need_image = result != ElementResultParam::None;
    noted(read_after_action(control, display, window, scope, result, need_image, cancel).await)
}

async fn read_after_action(
    control: &Control,
    display: i64,
    window: i64,
    scope: Scope,
    result: ElementResultParam,
    need_image: bool,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let depth = scope.max_depth;
    match window_state(control, display, window, scope, need_image, cancel).await {
        Err(error) if cancel.is_cancelled() => Err(error),
        // The action ran: a stale or busy root afterward must not
        // read as a failure the agent would retry.
        Err(error)
            if scope.root.is_some()
                && error.code_kind() != ErrorCode::NotFound
                && result == ElementResultParam::None =>
        {
            Ok(Output::Content(vec![text("Done.")]))
        }
        Err(error) if scope.root.is_some() && error.code_kind() != ErrorCode::NotFound => {
            Ok(Output::Content(vec![text(format!(
                "Done. The action ran, but its requested subtree could not be read afterward: {}. Call get_window_state without root to find the current tree.",
                error.message
            ))]))
        }
        // The action took its own window out of sight, as Minimize
        // does: it ran, and the window is still open.
        Err(error) if error.code_kind() == ErrorCode::OffScreen => Ok(Output::Content(vec![text(
            format!("Done. Afterwards {}.", error.message),
        )])),
        // OK, Save or Close took its own window away: that is the
        // action working, so show what is on the display now. A
        // window the user gave to another session says so itself.
        Err(error)
            if error.code_kind() == ErrorCode::NotFound
                && !error.message.contains("to another agent session") =>
        {
            control.invalidate_window_trees(display, window);
            match control
                .call_cancellable(
                    ControlMethod::ListWindows,
                    &DisplayOnlyRequest {
                        display_id: display,
                    },
                    cancel,
                )
                .await
            {
                Ok(list) => match control
                    .call_cancellable(
                        ControlMethod::Screenshot,
                        &DisplayOnlyRequest {
                            display_id: display,
                        },
                        cancel,
                    )
                    .await
                {
                    Ok(shot) => {
                        let mut content = vec![text(closed_window_text(window, &list, &shot))];
                        if let Some(img) = reply_image(&shot) {
                            content.push(img);
                        }
                        Ok(Output::Content(content))
                    }
                    Err(err) if cancel.is_cancelled() => Err(err),
                    Err(err) => Ok(Output::Content(vec![text(format!(
                        "Done; the action closed window {window}. Windows on the display now: {}{} Taking a follow-up screenshot failed: {}. Do not repeat the action; check with computer(screenshot).",
                        list.get("windows").cloned().unwrap_or(Value::Null),
                        strayed_note(&list),
                        err.message
                    ))])),
                },
                Err(err) if cancel.is_cancelled() => Err(err),
                Err(err) => Ok(Output::Content(vec![text(format!(
                    "Done; the action closed window {window}, but listing the remaining windows failed: {}. Do not repeat the action; check with list_windows.",
                    err.message
                ))])),
            }
        }
        // Any other failed read: the action ran, so do not report it
        // as a failure the agent would retry.
        Err(error) => Ok(Output::Content(vec![text(format!(
            "Done. The action ran, but reading the window state afterward failed: {}. Do not repeat the action; check with get_window_state.",
            error.message
        ))])),
        Ok(state) => Ok(Output::Content(match result {
            ElementResultParam::None => vec![text(format!("Done.{}", state.strayed))],
            ElementResultParam::Changes => state.changes(depth),
            ElementResultParam::State => state.content(depth),
        })),
    }
}

/// `act_on_element`'s answer when the action took its own window away: the
/// windows left, and the notes of both replies. The list reply carries a
/// window the user gave to another session (ADR 0017), and only once.
pub(super) fn closed_window_text(window: i64, list: &Object, shot: &Object) -> String {
    format!(
        "Done; the action closed window {window}. Windows on the display now: {}{}{}",
        list.get("windows").cloned().unwrap_or(Value::Null),
        strayed_note(list),
        strayed_note(shot)
    )
}

/// One window's state from the app, and the snapshot it had before.
pub(super) struct WindowState {
    pub(super) window: i64,
    pub(super) root: Option<usize>,
    pub(super) depth_limited: bool,
    /// The window and its element count.
    pub(super) header: String,
    pub(super) strayed: String,
    pub(super) snapshot: TreeSnapshot,
    pub(super) before: Option<TreeSnapshot>,
    pub(super) image: Option<Value>,
    /// The window's App Note, as the app sent it (ADR 0037).
    pub(super) app_note: Option<Value>,
}

impl WindowState {
    /// The tree as text, then the window image when requested.
    pub(super) fn content(&self, depth: Option<usize>) -> Vec<Value> {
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

    /// What changed since the window's last tree, then the window image.
    /// With no tree before, the whole state.
    pub(super) fn changes(&self, depth: Option<usize>) -> Vec<Value> {
        let Some(before) = &self.before else {
            return self.content(depth);
        };
        let window = self.window;
        let scope = self
            .root
            .map(|root| format!(", subtree [{root}]"))
            .unwrap_or_default();
        let truncation_note = truncation_diff_note(self.snapshot.completeness);
        let body = match before.diff(&self.snapshot) {
            Some(changes) => {
                let legend = if self.snapshot.is_complete() {
                    "+ new, ~ changed, - gone"
                } else {
                    "+ new, ~ changed; deletions omitted while truncated"
                };
                format!(
                    "Done. Changes in window {window}{scope} since its last tree in the same scope ({legend}):{truncation_note}{}\n\n{changes}",
                    self.strayed
                )
            }
            None if self.snapshot.is_truncated() => format!(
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

fn truncation_diff_note(completeness: Completeness) -> String {
    if completeness.is_complete() {
        return String::new();
    }
    let reasons = completeness.reasons();
    if reasons.is_empty() {
        " Read was truncated, so unvisited elements were not checked for deletions.".into()
    } else {
        format!(
            " Read was truncated ({}), so unvisited elements were not checked for deletions.",
            reasons.describe()
        )
    }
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
pub(super) fn wait_output(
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
    let wait = Wait {
        reply,
        window,
        waited,
        scope,
        since,
        takeover,
        cut,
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
}

impl Wait<'_> {
    fn changes(&self) -> Option<&str> {
        self.reply.get("changes").and_then(Value::as_str)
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
        format!(
            "{} after {waited} s in window {window}{scope}.{matched}{takeover}{cut} Changes {since} (+ new, ~ changed, - gone):\n\n{}",
            fired.join(" and "),
            self.changes().unwrap_or_default()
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
                " These changes {since} matched no condition (+ new, ~ changed, - gone):\n\n{}",
                agent_screen_model::watch::first_lines(
                    changes,
                    agent_screen_model::watch::SUMMARY_LINES
                )
            ),
            None if read_ok => format!(" Nothing changed {since}."),
            None => String::new(),
        };
        format!(
            "timed_out after {waited} s in window {window}{scope}: no condition fired.{elements}{unanswered}{absent}{takeover}{cut}{rest}"
        )
    }
}

async fn window_state(
    control: &Control,
    display: i64,
    window: i64,
    scope: Scope,
    want_image: bool,
    cancel: &CancellationToken,
) -> Result<WindowState, ControlError> {
    let state = control
        .call_cancellable(
            ControlMethod::WindowState,
            &WindowStateRequest {
                display_id: display,
                window_id: window,
                root: scope.root,
                max_depth: scope.max_depth,
                image: (!want_image).then_some(false),
            },
            cancel,
        )
        .await?;
    let completeness = Completeness::from_wire_json(
        state.get("truncated").and_then(Value::as_bool),
        state.get("truncationReasons"),
    );
    let truncated = if completeness.is_complete() {
        String::new()
    } else if completeness.reasons().is_empty() {
        " (truncated)".into()
    } else {
        format!(" (truncated: {})", completeness.reasons().describe())
    };
    let tree = state
        .get("tree")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let snapshot = TreeSnapshot::new(tree, completeness);
    let root_note = scope
        .root
        .map(|root| format!(" Subtree root [{root}]."))
        .unwrap_or_default();
    let window_label = state.get("window").unwrap_or(&Value::Null);
    let elements = state.get("elements").unwrap_or(&Value::Null);
    let before = control.record_tree(display, window, scope, snapshot.clone());
    Ok(WindowState {
        window,
        root: scope.root,
        depth_limited: state.get("depthLimited") == Some(&Value::Bool(true)),
        header: format!(
            "Window {window}: {window_label} {elements} elements{truncated}.{root_note}"
        ),
        strayed: strayed_note(&state),
        before,
        snapshot,
        image: reply_image(&state),
        app_note: state.get("appNote").cloned(),
    })
}
