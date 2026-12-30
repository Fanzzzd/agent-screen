mod format;

pub(super) use format::{WindowState, wait_output};

use self::format::menu_truncation_note;
use super::args::parse_expect_seconds;
use super::feedback::Feedback;
use super::queue::{note_text, unseen_note};
use super::schema::elements::{
    ActOnElementParams, ElementActionParam, ElementResultParam, GetWindowStateParams,
    WaitForChangeParams,
};
use super::schema::parameters::tree_scope;
use super::windows::strayed_note;
use super::{Answer, Output, reply_image, text};
use crate::control::{Control, ControlError, Object, SeenTree};
use crate::protocol::{
    CancelWaitForChangeRequest, ControlMethod, ElementActionRequest, WaitConditionsRequest,
    WaitElementMatchRequest, WaitForChangeRequest, WindowStateRequest,
};
use crate::session::Session;
use agent_screen_model::tree::{BaselineKey, Completeness, Delivery, TreeSnapshot};
use serde_json::Value;
use std::fmt::Write as _;
use tokio_util::sync::CancellationToken;

pub(super) async fn get_window_state(
    p: GetWindowStateParams,
    session: &Session,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Answer, ControlError> {
    let scope = tree_scope(p.root, p.max_depth);
    window_state(
        control,
        (p.display_id.0, p.window_id.0, scope),
        p.image.unwrap_or(true),
        ReadResult::Inspect(session),
        cancel,
    )
    .await
    .map(|(content, pending)| (Output::Content(content), pending))
}

pub(super) async fn wait_for_change(
    p: WaitForChangeParams,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Answer, ControlError> {
    let display = p.display_id.0;
    let window = p.window_id.0;
    let scope = tree_scope(p.root, p.max_depth);
    let pattern = |m: super::schema::parameters::ElementMatchParam| WaitElementMatchRequest {
        role: m.role,
        text: m.text,
    };
    let conditions = WaitConditionsRequest {
        changed: p.changed,
        appears: p.appears.map(pattern),
        disappears: p.disappears.map(pattern),
    };
    let conditions_json = serde_json::to_value(&conditions).expect("conditions");
    // The app checks the same rules, before it reads anything.
    agent_screen_model::watch::Conditions::from_json(&conditions_json)
        .map_err(ControlError::invalid)?;
    let timeout =
        agent_screen_model::watch::timeout(p.timeout_seconds).map_err(ControlError::invalid)?;
    let wait = super::next_wait_id();
    let baseline = control.last_tree(display, window, scope);
    let epoch = control.tree_epoch();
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
        .call_with_cancel_method(
            ControlMethod::WaitForChange,
            &wait_request,
            ControlMethod::CancelWaitForChange,
            &CancelWaitForChangeRequest { wait_id: wait },
            cancel,
        )
        .await
        .inspect_err(window_error(control, display, window))?;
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
    let (message, next) = wait_output(display, window, scope.root, &reply, baseline.as_ref());
    let pending = next.map(|snapshot| Pending {
        seen: SeenTree {
            epoch,
            key: (display, window, scope),
            snapshot,
            delivery: Delivery::WaitOnly,
        },
        rows: None,
    });
    Ok((Output::Content(vec![text(message)]), pending))
}

pub(super) async fn act_on_element(
    mut p: ActOnElementParams,
    purpose: Option<String>,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Answer, ControlError> {
    let reply = send(&mut p, purpose, control, cancel).await?;
    if p.action == ElementActionParam::ReadText {
        return Ok((format_read_text_reply(&reply), None));
    }
    if let Some(menu) = format_menu_reply(&reply) {
        return Ok((menu, None));
    }
    let display = p.display_id.0;
    Feedback::Element { request: &p, reply }
        .read(control, display, cancel)
        .await
}

/// Sends one action and returns the app's reply to it.
pub(super) async fn send(
    p: &mut ActOnElementParams,
    purpose: Option<String>,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Object, ControlError> {
    let (display, window) = (p.display_id.0, p.window_id.0);
    let scope = tree_scope(p.root, p.max_depth);
    if p.real_input == Some(true)
        && !matches!(
            p.action,
            ElementActionParam::Press | ElementActionParam::RightClick
        )
    {
        return Err(ControlError::invalid(
            "real_input applies to right_click or press on a menu item of an Electron app's menu bar",
        ));
    }
    let expect_seconds = parse_expect_seconds(p.expect_seconds.as_ref().map(|v| v.0))?;
    control
        .call_cancellable_wait(
            ControlMethod::ElementAction,
            &ElementActionRequest {
                display_id: display,
                window_id: window,
                element: p.element,
                action: p.action.as_ref().to_string(),
                value: p.value.take(),
                real_input: p.real_input,
                root: scope.root,
                max_depth: scope.max_depth,
                purpose,
                expect_seconds,
            },
            cancel,
        )
        .await
        .inspect_err(window_error(control, display, window))
}

#[derive(Clone, Copy)]
pub(super) enum ReadResult<'a> {
    Inspect(&'a Session),
    /// For `operate`, whose description says how to read a tree.
    Operate(&'a Session),
    After(Option<ElementResultParam>),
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

pub(super) fn format_menu_reply(reply: &Object) -> Option<Output> {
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

fn window_error(control: &Control, display: i64, window: i64) -> impl FnOnce(&ControlError) + '_ {
    move |error| match error.code.as_str() {
        "ended" | "takeover" => control.invalidate_display_trees(display),
        "not_found" => control.invalidate_window_trees(display, window),
        _ => {}
    }
}

type Render = fn(WindowState, Option<usize>) -> Vec<Value>;

/// The tree of an answer, held back until nothing can cancel the call or come between it
/// and the tree the agent saw last. A wait's has no rows, for its text says what changed.
pub(super) struct Pending {
    pub(super) seen: SeenTree,
    /// Where they go in the content.
    rows: Option<(usize, WindowState, Render)>,
}

impl Pending {
    pub(super) fn finish(self, control: &Control, output: &mut Output) {
        let depth = self.seen.key.2.max_depth;
        let before = control.saw(self.seen);
        if let Some((at, view, render)) = self.rows
            && let Output::Content(content) = output
        {
            content.splice(at..at, render(WindowState { before, ..view }, depth));
        }
    }
}

pub(super) fn put_first(
    content: &mut Vec<Value>,
    pending: &mut Option<Pending>,
    note: impl Into<String>,
) {
    content.insert(0, text(note));
    if let Some((at, ..)) = pending.as_mut().and_then(|p| p.rows.as_mut()) {
        *at += 1;
    }
}

/// Read a window. Its tree goes into the content as the call ends.
pub(super) async fn window_state(
    control: &Control,
    key @ (display, window, scope): BaselineKey,
    want_image: bool,
    read: ReadResult<'_>,
    cancel: &CancellationToken,
) -> Result<(Vec<Value>, Option<Pending>), ControlError> {
    let epoch = control.tree_epoch();
    let mut state = control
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
        .inspect_err(window_error(control, display, window))?;
    let mut pending = None;
    let image = want_image.then(|| reply_image(&state)).flatten();
    let mut strayed = strayed_note(&state);
    let window_label = state.remove("window").unwrap_or(Value::Null);
    let mut content = if let Some(reason) = state.get("treeError").and_then(Value::as_str) {
        let Some(image) = image else {
            return Err(ControlError::new("tree_unavailable", reason));
        };
        vec![
            text(format!(
                "Window {window}: {window_label}. Tree unavailable: {reason}. This image shows the window only. Use computer(screenshot) for display coordinates.{strayed}"
            )),
            image,
        ]
    } else {
        if image.is_some() {
            if !matches!(read, ReadResult::Operate(_)) {
                strayed.push_str(" The image shows just this window.");
            }
        } else if want_image {
            strayed.push_str(" Window screenshot unavailable.");
        }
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
        let Some(Value::String(tree)) = state.remove("tree") else {
            return Err(ControlError::new(
                "failed",
                "windowState reply is missing a string tree",
            ));
        };
        let snapshot = TreeSnapshot::new(tree, completeness);
        let root_note = scope
            .root
            .map(|root| format!(" Subtree root [{root}]."))
            .unwrap_or_default();
        let elements = state.get("elements").unwrap_or(&Value::Null);
        let (delivery, render): (_, Render) = match read {
            ReadResult::After(None) => (Delivery::State, WindowState::automatic),
            ReadResult::After(Some(ElementResultParam::Changes)) => {
                (Delivery::Changes, WindowState::changes)
            }
            ReadResult::Operate(_) => (Delivery::State, WindowState::brief),
            _ => (Delivery::State, WindowState::content),
        };
        let seen = SeenTree {
            epoch,
            key,
            snapshot: snapshot.clone(),
            delivery,
        };
        let view = WindowState {
            window,
            root: scope.root,
            depth_limited: state.get("depthLimited") == Some(&Value::Bool(true)),
            header: if matches!(read, ReadResult::Operate(_)) {
                let (title, app) = (&window_label["title"], &window_label["app"]);
                format!("Window {window} {title} of {app}{truncated}.")
            } else {
                format!(
                    "Window {window}: {window_label} {elements} elements{truncated}.{root_note}"
                )
            },
            strayed,
            before: None,
            snapshot,
            image,
        };
        pending = Some(Pending {
            seen,
            rows: Some((0, view, render)),
        });
        Vec::new()
    };
    if let ReadResult::Inspect(session) | ReadResult::Operate(session) = read
        && let Some(note) = unseen_note(state.get("appNote"), session, control)
    {
        put_first(&mut content, &mut pending, note_text(&note));
    }
    Ok((content, pending))
}
