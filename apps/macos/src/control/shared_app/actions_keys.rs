use super::actions_pointer::{Watcher, outcome, press_check};
use super::focus_guard::{FocusGuard, check_around, check_focus};
use super::{
    Beside, ControlError, PICKED, Picked, ROUTES, ax, beside, blocked, keep_selection, names, off,
    refusal, resolve,
};
use crate::keychord::KeyChord;
use crate::mac::shared_app::{Selection, WriteError};
use crate::model::DisplayId;
use agent_screen_model::shared_app::Watch;
use agent_screen_model::shared_app::{Front, KeyRoute, TextRoute, key_route, text_route};
use gpui::AsyncApp;
use serde_json::{Value, json};

/// Text into the picked field beside the user's window. `posted` is how
/// many characters went out as keys before the app came to the front.
pub(crate) async fn type_text(
    id: DisplayId,
    b: Beside,
    text: &str,
    posted: usize,
    forwarder: &crate::mac::input::Forwarder,
    cx: &AsyncApp,
) -> Result<Value, ControlError> {
    let stopped_err = || {
        ControlError::takeover(format!(
            "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
        ))
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let n = names(b);
    let before = match posted {
        0 => String::new(),
        n => format!("{n} characters went in as keys, then "),
    };
    // Nothing sent yet: the text waits in the queue for the app to leave
    // the front. Some of it sent: it stops with what went in.
    let refuse = |message: String| match posted {
        0 => blocked(b.target, message),
        _ => ControlError::failed(message),
    };
    if text_route(Front::OtherFocused, text) == TextRoute::RefuseKeysInText {
        return Err(refuse(format!(
            "{before}{app} is the user's front app with their window {user} focused, and Return and Tab in text are keys, which would reach {user}; nothing more was sent. Type the text without them, then press key Return or Tab on its own. {ROUTES}",
            app = n.app,
            user = n.user,
        )));
    }
    let fail = |why: String| {
        refuse(format!(
            "{before}{app} is the user's front app with their window {user} focused, so keys would reach {user}, and the text couldn't go in through accessibility instead: {why}. Nothing reached the user's window. Click the text field in your window first, which picks it, then type again.",
            app = n.app,
            user = n.user,
        ))
    };
    let (field, last) = resolve(id, b, cx).await.map_err(&fail)?;
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let target = b.target;
    let typed = text.to_string();
    let stop_check = forwarder.clone();
    let (result, field, label) = off(cx, move || {
        let is_stopped = || stop_check.agent_stopped();
        let stopped_err_worker = || {
            ControlError::takeover(format!(
                "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
            ))
        };
        if is_stopped() {
            return (Ok(Err(WriteError::Stopped)), field, String::new());
        }
        if !beside::takes_text(field.get(), target) {
            let label = beside::label(field.get());
            return (
                Ok(Err(WriteError::Refused(format!(
                    "\"{label}\" is no text field that says what it holds, as a password field doesn't"
                )))),
                field,
                label,
            );
        }
        let label = beside::label(field.get());
        let guard = std::cell::RefCell::new(None::<FocusGuard>);
        let outcome = beside::insert(
            field.get(),
            &typed,
            last.as_ref(),
            &is_stopped,
            || {
                FocusGuard::refresh(&mut guard.borrow_mut(), b);
            },
            || {
                guard
                    .borrow()
                    .as_ref()
                    .expect("before_write captures FocusGuard before check_focus")
                    .check_sync("The text", &is_stopped, &stopped_err_worker)
            },
        );
        (outcome, field, label)
    })
    .await;
    let selection = match result? {
        Ok(selection) => selection,
        Err(WriteError::Stopped) => return Err(stopped_err()),
        Err(WriteError::Refused(why)) => return Err(fail(why)),
        Err(WriteError::Unverified(why)) => {
            return Err(ControlError::failed(format!(
                "{before}{app} is the user's front app with their window {user} focused, so keys would reach {user}, and the text write through accessibility could not be verified: {why}. Take a screenshot before you retry.",
                app = n.app,
                user = n.user,
            )));
        }
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    keep_selection(id, &field, selection);
    Ok(json!({
        "route": "accessibility",
        "note": format!(
            "{before}{app} is the user's front app with their window {user} focused, so no key events were sent: the text went into the field \"{label}\" of your window through accessibility, and reads back with it. A page that acts on each key, such as a search box's suggestions, saw no keys.",
            app = n.app,
            user = n.user,
        ),
    }))
}

/// One key chord beside the user's window: Return, Escape, Backspace,
/// cmd+a, Tab and shift+Tab through accessibility, anything else refused.
/// A note for the reply, when the key went in, and for Return's press
/// whether anything changed after it.
pub(crate) async fn key(
    id: DisplayId,
    b: Beside,
    chord: KeyChord,
    name: &str,
    forwarder: &crate::mac::input::Forwarder,
    cx: &AsyncApp,
) -> Result<(String, Option<bool>), ControlError> {
    let stopped_err = move || {
        ControlError::takeover(format!(
            "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
        ))
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let route = key_route(Front::OtherFocused, chord);
    if route == KeyRoute::Refuse {
        return Err(refusal(b, &format!("the key {name}")));
    }
    let n = names(b);
    let fail = |why: String| {
        blocked(
            b.target,
            format!(
                "{app} is the user's front app with their window {user} focused, so the key {name} was not posted, and it couldn't go in through accessibility: {why}. Nothing reached either window. {ROUTES}",
                app = n.app,
                user = n.user,
            ),
        )
    };
    if let KeyRoute::FocusNext | KeyRoute::FocusPrevious = route {
        return tab(id, b, route == KeyRoute::FocusNext, name, forwarder, cx)
            .await
            .map(|note| (note, None))
            .map_err(|e| e.unwrap_or_else(fail));
    }
    let (element, last) = resolve(id, b, cx).await.map_err(&fail)?;
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let (watcher, before) = match press_watch(id, b, route, &element, forwarder, cx).await? {
        Some((w, before)) => (Some(w), Some(before)),
        None => (None, None),
    };
    let what_key = format!("The key {name}");
    let what_for_worker = what_key.clone();
    let stop_check = forwarder.clone();
    let (done, element, guard, already_checked) = off(cx, move || {
        write_key(
            id,
            b,
            route,
            element,
            last.as_ref(),
            &what_for_worker,
            &stop_check,
        )
    })
    .await;
    let ((how, selection, answer), label) = match done? {
        Ok(ok) => ok,
        Err(WriteError::Stopped) => return Err(stopped_err()),
        Err(WriteError::Refused(why)) => return Err(fail(why)),
        Err(WriteError::Unverified(why)) => {
            return Err(ControlError::failed(format!(
                "{app} is the user's front app with their window {user} focused, so the key {name} was not posted, and the accessibility action could not be verified: {why}. Take a screenshot before you retry.",
                app = n.app,
                user = n.user,
            )));
        }
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    if let Some(selection) = selection {
        keep_selection(id, &element, selection);
    }
    let watch = match (before, answer, &watcher) {
        (Some(before), Some(_), Some(w)) => Some(w.after(before, forwarder, cx)),
        _ => None,
    };
    let seen = if already_checked && watch.is_none() {
        None
    } else {
        match check_around(
            || async {
                if forwarder.agent_stopped() {
                    return Err(stopped_err());
                }
                match &guard {
                    Some(g) => check_focus(g, &what_key, forwarder, stopped_err, cx).await,
                    None => Ok(()),
                }
            },
            watch,
        )
        .await?
        {
            Some(Ok(seen)) => Some(seen),
            Some(Err(())) => return Err(stopped_err()),
            None => None,
        }
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let what = format!(
        "{app} is the user's front app with their window {user} focused, so {name} was not posted: it went to \"{label}\" in your window through accessibility, by {how}",
        app = n.app,
        user = n.user,
    );
    match (answer, seen) {
        (Some(answer), Some(seen)) => outcome(&what, answer, seen),
        _ => Ok((format!("{what}."), None)),
    }
}

/// For a Return that will press something: the watcher and its reading
/// from before the key, so the press's effect can be told after. None when
/// no press is watched.
async fn press_watch(
    id: DisplayId,
    b: Beside,
    route: KeyRoute,
    element: &ax::Sendable,
    forwarder: &crate::mac::input::Forwarder,
    cx: &AsyncApp,
) -> Result<Option<(Watcher, Watch)>, ControlError> {
    let stopped = || {
        ControlError::takeover(format!(
            "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
        ))
    };
    if forwarder.agent_stopped() {
        return Err(stopped());
    }
    let presses = route == KeyRoute::Confirm && press_check() && {
        let e = ax::Sendable(element.get().clone());
        off(cx, move || beside::confirm_acts(e.get())).await
    };
    if forwarder.agent_stopped() {
        return Err(stopped());
    }
    if !presses {
        return Ok(None);
    }
    let watcher = Watcher::new(id, b.target, element, cx).await;
    if forwarder.agent_stopped() {
        return Err(stopped());
    }
    let before = watcher.read(true, true, cx).await;
    if forwarder.agent_stopped() {
        return Err(stopped());
    }
    Ok(Some((watcher, before)))
}

/// What the key's accessibility write did: how, the selection to keep and
/// the action taken, with the field's label.
type Written = ((String, Option<Selection>, Option<ax::Action>), String);

/// The key write's outcome, the element, the focus guard it used, and
/// whether the guard was checked already.
type KeyWrite = (
    Result<Result<Written, WriteError>, ControlError>,
    ax::Sendable,
    Option<FocusGuard>,
    bool,
);

/// The key's accessibility write, run off the main thread: what it did,
/// the element and focus guard it used, and whether the guard was checked
/// already.
fn write_key(
    id: DisplayId,
    b: Beside,
    route: KeyRoute,
    element: ax::Sendable,
    last: Option<&Selection>,
    what_for_worker: &str,
    stop_check: &crate::mac::input::Forwarder,
) -> KeyWrite {
    let target = b.target;
    let is_stopped = || stop_check.agent_stopped();
    let stopped_err_worker = || {
        ControlError::takeover(format!(
            "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
        ))
    };
    if is_stopped() {
        return (Ok(Err(WriteError::Stopped)), element, None, false);
    }
    let e = element.get();
    let label = beside::label(e);
    let guard = std::cell::RefCell::new(None::<FocusGuard>);
    let capture = || {
        FocusGuard::refresh(&mut guard.borrow_mut(), b);
    };
    let check_now = || {
        guard
            .borrow()
            .as_ref()
            .expect("before_write captures FocusGuard before check_focus")
            .check_sync(what_for_worker, &is_stopped, &stopped_err_worker)
    };
    let mut already_checked = false;
    let done = match route {
        KeyRoute::Confirm => Ok(beside::confirm(e, &is_stopped, capture)
            .map(|(action, answer)| (format!("its {action} action"), None, Some(answer)))),
        KeyRoute::Cancel => {
            already_checked = true;
            beside::cancel(e, &label, &is_stopped, capture, check_now)
                .map(|res| res.map(|()| ("its AXCancel action".to_string(), None, None)))
        }
        KeyRoute::SelectAll | KeyRoute::DeleteBackward if !beside::takes_text(e, target) => Ok(
            Err(WriteError::Refused(format!("\"{label}\" is no text field"))),
        ),
        KeyRoute::SelectAll => Ok(beside::select_all(e, &is_stopped, capture)
            .map(|s| ("selecting its text".into(), Some(s), None))),
        KeyRoute::DeleteBackward => {
            already_checked = true;
            beside::delete_backward(e, last, &is_stopped, capture, check_now)
                .map(|res| res.map(|s| ("deleting through its value".into(), Some(s), None)))
        }
        KeyRoute::Post | KeyRoute::Refuse | KeyRoute::FocusNext | KeyRoute::FocusPrevious => {
            Ok(Err(WriteError::Refused("no route".into())))
        }
    };
    (
        done.map(|res| res.map(|d| (d, label))),
        element,
        guard.into_inner(),
        already_checked,
    )
}

/// Complete `tab` after `AXFocused` lands: read the element's frame point and
/// run `check_focus` again so asynchronous focus theft during the final
/// `ax::frame` read is always caught.
pub(super) fn finish_tab_with<T, E>(
    stopped: &dyn Fn() -> bool,
    read_point: impl FnOnce() -> T,
    mut check_focus: impl FnMut() -> Result<(), E>,
) -> Result<Result<T, WriteError>, E> {
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    let point = read_point();
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    check_focus()?;
    Ok(Ok(point))
}

/// Tab or shift+Tab beside the user's window: focus moves to the next or
/// previous element of the agent's page through accessibility, and that
/// element is picked for the keys and text after. Err(Ok) when focus went
/// in but the app moved its focused window or verification failed after
/// writing, Err(Err) a refusal before any mutation for the caller to word.
async fn tab(
    id: DisplayId,
    b: Beside,
    forward: bool,
    name: &str,
    forwarder: &crate::mac::input::Forwarder,
    cx: &AsyncApp,
) -> Result<String, Result<ControlError, String>> {
    let stopped_err = || {
        Ok(ControlError::takeover(format!(
            "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
        )))
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    // From what the last click or Tab picked; with nothing picked, from
    // the page's focused element or its start.
    let from = resolve(id, b, cx).await.ok().map(|(e, _)| e);
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let target = b.target;
    let what_key = format!("The key {name}");
    let stop_check = forwarder.clone();
    let moved = off(cx, move || {
        let is_stopped = || stop_check.agent_stopped();
        let stopped_err_worker = || {
            ControlError::takeover(format!(
                "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
            ))
        };
        if is_stopped() {
            return Ok(Err(WriteError::Stopped));
        }
        let guard = std::cell::RefCell::new(None::<FocusGuard>);
        let check_now = || {
            guard
                .borrow()
                .as_ref()
                .expect("before_write captures FocusGuard before check_focus")
                .check_sync(&what_key, &is_stopped, &stopped_err_worker)
        };
        let (element, label) = match beside::tab(
            target,
            from.as_ref().map(ax::Sendable::get),
            forward,
            &is_stopped,
            || {
                FocusGuard::refresh(&mut guard.borrow_mut(), b);
            },
            check_now,
        )? {
            Ok(ok) => ok,
            Err(err) => return Ok(Err(err)),
        };
        let point = match finish_tab_with(
            &is_stopped,
            || {
                ax::frame(&element)
                    .map(|f| (f.x + f.width / 2.0, f.y + f.height / 2.0))
                    .unwrap_or_default()
            },
            check_now,
        )? {
            Ok(point) => point,
            Err(err) => return Ok(Err(err)),
        };
        Ok(Ok((ax::Sendable(element), label, point)))
    })
    .await;
    let (element, label, point) = match moved.map_err(Ok)? {
        Ok(ok) => ok,
        Err(WriteError::Stopped) => return Err(stopped_err()),
        Err(WriteError::Refused(why)) => return Err(Err(why)),
        Err(WriteError::Unverified(why)) => {
            let n = names(b);
            return Err(Ok(ControlError::failed(format!(
                "{app} is the user's front app with their window {user} focused, so the key {name} was not posted, and accessibility focus could not be verified: {why}. Take a screenshot before you retry.",
                app = n.app,
                user = n.user,
            ))));
        }
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    PICKED.with(|p| {
        p.borrow_mut().insert(
            id,
            Picked {
                window: target,
                point,
                element: Some(element.get().clone()),
                selection: None,
            },
        )
    });
    let n = names(b);
    Ok(format!(
        "{app} is the user's front app with their window {user} focused, so {name} was not posted: focus moved to \"{label}\", the {which} element of the page in your window that takes focus, through accessibility, and it is picked for the keys and text after. This order is an approximation of the page's tab order: elements in accessibility tree order whose focus can be set, so a page's tabindex order, and elements it keeps out of the order, can differ. The page saw no Tab key event.",
        app = n.app,
        user = n.user,
        which = if forward { "next" } else { "previous" },
    ))
}
