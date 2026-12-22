mod format;

pub(super) use format::{WindowState, wait_output};

use self::format::{final_tree_completeness, menu_truncation_note, sanitize_wait_changes};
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
    FollowUpRequest, WaitConditionsRequest, WaitElementMatchRequest, WaitForChangeRequest,
    WindowStateRequest,
};
use crate::session::Session;
use agent_screen_model::tree::{Completeness, Scope, TreeSnapshot};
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
    let mut reply = match control
        .call_with_cancel_method(
            ControlMethod::WaitForChange,
            &wait_request,
            ControlMethod::CancelWaitForChange,
            &CancelWaitForChangeRequest { wait_id: wait },
            cancel,
        )
        .await
    {
        Ok(reply) => reply,
        Err(error) => {
            invalidate_on_window_call_error(control, display, window, &error);
            return Err(error);
        }
    };
    // Drop cached baselines when the window or display leaves scope so reused
    // IDs never diff against stale state.
    let outcome = reply.get("outcome").and_then(Value::as_str);
    match outcome {
        Some("windowClosed" | "windowLeft" | "gone" | "went") => {
            control.invalidate_window_trees(display, window);
        }
        Some("displayEnded") => control.invalidate_display_trees(display),
        _ => {}
    }
    let final_completeness = final_tree_completeness(&reply);
    // Preserve completeness-aware daemons' promoted-baseline diffs while
    // sanitizing any `-` deletions on truncated final reads; only recompute
    // against our pre-wait baseline when the daemon omitted `changes` or is a
    // legacy peer without structured truncation reasons.
    if final_completeness.is_truncated() {
        let daemon_changes = reply.get("changes").and_then(Value::as_str);
        let completeness_aware_daemon =
            reply.contains_key("treeTruncationReasons") || reply.contains_key("truncationReasons");
        let cleaned = if daemon_changes.is_some() && completeness_aware_daemon {
            sanitize_wait_changes(daemon_changes, final_completeness)
        } else {
            match (
                reply.get("baselineFromAgent") == Some(&Value::Bool(true)),
                baseline.as_ref(),
                reply.get("tree").and_then(Value::as_str),
            ) {
                (true, Some(before), Some(tree)) => {
                    before.diff(&TreeSnapshot::new(tree, final_completeness))
                }
                _ => sanitize_wait_changes(daemon_changes, final_completeness),
            }
        };
        match cleaned {
            Some(c) => {
                reply.insert("changes".into(), Value::String(c));
            }
            None => {
                reply.remove("changes");
            }
        }
    }
    // The tree becomes the one the agent got only if it saw every
    // change; otherwise the next comparison still shows the rest.
    let fired = reply.get("outcome").and_then(Value::as_str) == Some("fired");
    let changes = reply.get("changes").and_then(Value::as_str);
    if let Some(tree) = reply.get("tree").and_then(Value::as_str)
        && (fired || agent_screen_model::watch::shown_whole(changes))
    {
        control.record_tree(
            display,
            window,
            scope,
            TreeSnapshot::new(tree, final_completeness),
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
    let reply = match control
        .call_cancellable_wait(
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
        .await
    {
        Ok(reply) => reply,
        Err(error) => {
            invalidate_on_action_error(control, display, window, &error);
            return Err(error);
        }
    };
    if p.action == ElementActionParam::ReadText {
        return Ok(format_read_text_reply(&reply));
    }
    if let Some(menu) = format_menu_reply(&reply) {
        return Ok(menu);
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
        && let Some(read_result) = ReadResult::from_param(result)
    {
        return noted(
            right_click_follow_up(control, display, window, scope, read_result, cancel).await,
        );
    }
    let Some(read_result) = ReadResult::from_param(result) else {
        // `result: "none"` settles the display and collects any strayed-window
        // news without reading the accessibility tree or mutating `TreeBaselines`.
        return noted(settle_only_follow_up(control, display, cancel).await);
    };
    // The window state shows the action's result once the display
    // stops changing. Only `result: "state"` requests the window picture;
    // `result: "changes"` reads the accessibility tree without a screenshot.
    if let Some(output) = settle_before_read(control, display, cancel).await {
        return noted(output);
    }
    let need_image = read_result == ReadResult::State;
    noted(
        read_after_action(
            control,
            display,
            window,
            scope,
            read_result,
            need_image,
            cancel,
        )
        .await,
    )
}

async fn right_click_follow_up(
    control: &Control,
    display: i64,
    window: i64,
    scope: Scope,
    read_result: ReadResult,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let mut output =
        read_after_action(control, display, window, scope, read_result, false, cancel).await?;
    if cancel.is_cancelled() {
        return Err(ControlError::cancelled());
    }
    let shot = control
        .call_cancellable(
            ControlMethod::Screenshot,
            &FollowUpRequest {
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
        match shot {
            Ok(shot) => {
                let mut notice = strayed_note(&shot);
                append_popup_note(&mut notice, &shot);
                if let Some(image) = reply_image(&shot) {
                    content.push(text(format!("Screenshot of display {display}.{notice}")));
                    content.push(image);
                } else {
                    content.push(text(format!(
                        "The right click ran. Take a display screenshot before choosing a menu item.{notice}"
                    )));
                }
            }
            Err(_) => {
                content.push(text(
                    "The right click ran. Take a display screenshot before choosing a menu item.",
                ));
            }
        }
    }
    Ok(output)
}

async fn settle_only_follow_up(
    control: &Control,
    display: i64,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    match control
        .call_cancellable(
            ControlMethod::Settle,
            &FollowUpRequest {
                display_id: display,
                settle: true,
                news: true,
            },
            cancel,
        )
        .await
    {
        Ok(settled) => {
            let mut reply = format!("Done.{}", strayed_note(&settled));
            append_popup_note(&mut reply, &settled);
            Ok(Output::Content(vec![text(reply)]))
        }
        Err(error) => settle_failure_output(control, display, error, cancel),
    }
}

fn append_popup_note(reply: &mut String, payload: &Object) {
    if let Some(popup) = payload
        .get("popupNote")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        reply.push(' ');
        reply.push_str(popup);
    }
}

async fn settle_before_read(
    control: &Control,
    display: i64,
    cancel: &CancellationToken,
) -> Option<Result<Output, ControlError>> {
    match control
        .call_cancellable(
            ControlMethod::Settle,
            &DisplayOnlyRequest {
                display_id: display,
            },
            cancel,
        )
        .await
    {
        Ok(_) => None,
        Err(error) => Some(settle_failure_output(control, display, error, cancel)),
    }
}

fn settle_failure_output(
    control: &Control,
    display: i64,
    error: ControlError,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    if error.code_kind() == ErrorCode::Ended {
        control.invalidate_display_trees(display);
    }
    if cancel.is_cancelled() {
        return Err(error);
    }
    Ok(Output::Content(vec![text(format!(
        "Done. The action ran, but waiting for the display to settle failed: {}. Do not repeat the action; check with get_window_state.",
        error.message
    ))]))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadResult {
    State,
    Changes,
}

impl ReadResult {
    fn from_param(param: ElementResultParam) -> Option<Self> {
        match param {
            ElementResultParam::State => Some(Self::State),
            ElementResultParam::Changes => Some(Self::Changes),
            ElementResultParam::None => None,
        }
    }
}

fn format_read_text_reply(reply: &Object) -> Output {
    let field = |key: &str| reply.get(key).and_then(Value::as_str).map(String::from);
    let mut out = String::new();
    if let Some(selected) = field("selected") {
        write!(out, "Selected:\n{selected}\n\n").ok();
    }
    if let Some(value) = field("text") {
        write!(out, "Value:\n{value}").ok();
    }
    Output::Content(vec![text(out.trim_end().to_string())])
}

fn format_menu_reply(reply: &Object) -> Option<Output> {
    let menu = reply.get("menu").and_then(Value::as_str)?;
    let completeness = Completeness::from_wire_json(
        reply.get("truncated").and_then(Value::as_bool),
        reply.get("truncationReasons"),
    );
    let cut = menu_truncation_note(completeness);
    Some(Output::Content(vec![text(format!(
        "The menu's items, still closed; press one to choose it. Numbers continue the window's tree.{cut}\n\n{menu}"
    ))]))
}

async fn read_after_action(
    control: &Control,
    display: i64,
    window: i64,
    scope: Scope,
    result: ReadResult,
    need_image: bool,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let depth = scope.max_depth;
    match window_state(control, display, window, scope, need_image, cancel).await {
        Err(error) if cancel.is_cancelled() => Err(error),
        // The action ran: a stale or busy root afterward must not
        // read as a failure the agent would retry.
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
                Ok(list) if !need_image => Ok(Output::Content(vec![text(closed_window_text(
                    window,
                    &list,
                    &Object::new(),
                ))])),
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
            ReadResult::Changes => state.changes(depth),
            ReadResult::State => state.content(depth),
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

fn invalidate_on_window_call_error(
    control: &Control,
    display: i64,
    window: i64,
    error: &ControlError,
) {
    match error.code_kind() {
        ErrorCode::Ended => control.invalidate_display_trees(display),
        ErrorCode::NotFound => {
            if is_missing_display_message(&error.message) {
                control.invalidate_display_trees(display);
            } else {
                control.invalidate_window_trees(display, window);
            }
        }
        _ => {}
    }
}

fn invalidate_on_action_error(control: &Control, display: i64, window: i64, error: &ControlError) {
    match error.code_kind() {
        ErrorCode::Ended => control.invalidate_display_trees(display),
        ErrorCode::NotFound if is_missing_display_message(&error.message) => {
            control.invalidate_display_trees(display);
        }
        ErrorCode::NotFound if error.message.starts_with("no window ") => {
            control.invalidate_window_trees(display, window);
        }
        _ => {}
    }
}

fn is_missing_display_message(message: &str) -> bool {
    message.starts_with("no display") || message.contains("display not found")
}

async fn window_state(
    control: &Control,
    display: i64,
    window: i64,
    scope: Scope,
    want_image: bool,
    cancel: &CancellationToken,
) -> Result<WindowState, ControlError> {
    let state = match control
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
        .await
    {
        Ok(state) => state,
        Err(error) => {
            invalidate_on_window_call_error(control, display, window, &error);
            return Err(error);
        }
    };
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
    let Some(tree) = state.get("tree").and_then(Value::as_str) else {
        return Err(ControlError::new(
            "failed",
            "windowState reply is missing a string tree",
        ));
    };
    let snapshot = TreeSnapshot::new(tree.to_string(), completeness);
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
        image: want_image.then(|| reply_image(&state)).flatten(),
        app_note: state.get("appNote").cloned(),
    })
}
