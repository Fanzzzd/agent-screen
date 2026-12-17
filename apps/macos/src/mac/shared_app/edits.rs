use super::{
    Selection, WriteError, ancestors, descendants, flag, label, menu_refusal, opens_menu, role,
};
use crate::{mac::ax, model::WindowTarget};
use agent_screen_model::shared_app::{self as rules, ElementUse};
use agent_screen_model::typing::landed;
use objc2_core_foundation::{CFBoolean, CFString};
use std::time::{Duration, Instant};

/// The selection to edit: the agent's own, while the field still holds
/// what its last edit left; else the end of the field's text.
fn current(field: &ax::Element, last: Option<&Selection>) -> Selection {
    let value = ax::string_attribute(field, "AXValue").unwrap_or_default();
    let range = last
        .filter(|l| l.value == value)
        .map(|l| l.range)
        .unwrap_or_else(|| (value.encode_utf16().count(), 0));
    Selection { value, range }
}

/// Run a write-then-poll cycle while checking focus immediately after the
/// write succeeds (before any poll sleep) and again when polling ends or
/// times out, so verification failures can never delay or bypass focus
/// restoration. Stops immediately without touching Accessibility or restoring
/// focus once `stopped()` becomes true (Takeover).
pub(super) fn poll_after_write_with<T, E>(
    stopped: &dyn Fn() -> bool,
    mut check_focus: impl FnMut() -> Result<(), E>,
    mut poll_once: impl FnMut() -> Option<T>,
    mut sleep: impl FnMut(Duration),
    mut elapsed: impl FnMut() -> Duration,
    timeout: Duration,
    on_timeout: impl FnOnce() -> String,
) -> Result<Result<T, WriteError>, E> {
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    check_focus()?;
    loop {
        if stopped() {
            return Ok(Err(WriteError::Stopped));
        }
        if let Some(done) = poll_once() {
            if stopped() {
                return Ok(Err(WriteError::Stopped));
            }
            check_focus()?;
            return Ok(Ok(done));
        }
        if elapsed() >= timeout {
            if stopped() {
                return Ok(Err(WriteError::Stopped));
            }
            check_focus()?;
            return Ok(Err(WriteError::Unverified(on_timeout())));
        }
        sleep(Duration::from_millis(30));
    }
}

/// Dispatch the outcome of an App Turn-guarded Accessibility write (`AXValue`,
/// `AXFocused`, `AXCancel`) so Takeover aborts return `WriteError::Stopped`,
/// definite refusals (`None` / `Action::NotTaken`) return
/// `WriteError::Refused`, and uncertain errors (`Action::Unsure`, such as
/// timeouts where the write may have run and moved focus) immediately run
/// `check_focus` and return `WriteError::Unverified` (never queuing a replay).
pub(super) fn handle_write_result_with<T, E>(
    result: Option<ax::Action>,
    stopped: &dyn Fn() -> bool,
    mut check_focus: impl FnMut() -> Result<(), E>,
    on_refused: impl FnOnce() -> String,
    on_unsure: impl FnOnce(objc2_application_services::AXError) -> String,
    on_done: impl FnOnce(&mut dyn FnMut() -> Result<(), E>) -> Result<Result<T, WriteError>, E>,
) -> Result<Result<T, WriteError>, E> {
    match result {
        None if stopped() => Ok(Err(WriteError::Stopped)),
        None | Some(ax::Action::NotTaken) => Ok(Err(WriteError::Refused(on_refused()))),
        Some(ax::Action::Unsure(err)) => {
            if stopped() {
                return Ok(Err(WriteError::Stopped));
            }
            check_focus()?;
            Ok(Err(WriteError::Unverified(on_unsure(err))))
        }
        Some(ax::Action::Done) => {
            if stopped() {
                return Ok(Err(WriteError::Stopped));
            }
            on_done(&mut check_focus)
        }
    }
}

/// Put `wanted` in the field and read it back: an app may take the value
/// late, as Chromium does, or change it. `typed` is what must show in it.
/// Calls `check_focus` immediately after `AXValue` accepts or returns an
/// uncertain error (before any 1.5 s readback poll or error return) and again
/// when polling finishes or times out.
fn set_value<E>(
    field: &ax::Element,
    before: &str,
    wanted: &str,
    typed: &str,
    stopped: &dyn Fn() -> bool,
    before_write: impl FnOnce(),
    check_focus: impl FnMut() -> Result<(), E>,
) -> Result<Result<(), WriteError>, E> {
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    let result = ax::set_attribute_result_if(field, "AXValue", &CFString::from_str(wanted), || {
        if stopped() {
            return false;
        }
        before_write();
        !stopped()
    });
    handle_write_result_with(
        result,
        stopped,
        check_focus,
        || "the field refused the new text".into(),
        |err| {
            format!(
                "the field answered AXValue with an error ({err:?}); the text may already have changed"
            )
        },
        |check_focus| {
            let started = Instant::now();
            let shown = std::cell::RefCell::new(Some(before.to_string()));
            poll_after_write_with(
                stopped,
                check_focus,
                || {
                    let Some(now) = ax::string_attribute(field, "AXValue") else {
                        *shown.borrow_mut() = None;
                        return None;
                    };
                    let ok = now == wanted || (now != before && landed(typed, &now));
                    *shown.borrow_mut() = Some(now);
                    ok.then_some(())
                },
                std::thread::sleep,
                || started.elapsed(),
                Duration::from_millis(1500),
                || match shown.borrow().as_deref() {
                    Some(text) => {
                        let clipped: String = text.chars().take(300).collect();
                        format!("the field holds {clipped:?}, not the text with {typed:?} in it")
                    }
                    None => format!(
                        "the field stopped reporting AXValue before {typed:?} could be verified"
                    ),
                },
            )
        },
    )
}

/// Complete `insert` after `AXValue` lands: move the caret, check focus
/// immediately, read back the final `AXValue`, and check focus again so
/// asynchronous focus theft during the final `AXValue` read is always caught.
pub(super) fn finish_insert_with<E>(
    stopped: &dyn Fn() -> bool,
    set_caret: impl FnOnce() -> Option<bool>,
    read_value: impl FnOnce() -> String,
    mut check_focus: impl FnMut() -> Result<(), E>,
    caret: usize,
) -> Result<Result<Selection, WriteError>, E> {
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    if set_caret().is_none() && stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    check_focus()?;
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    let value = read_value();
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    check_focus()?;
    Ok(Ok(Selection {
        value,
        range: (caret, 0),
    }))
}

/// Insert `text` at the agent's selection in `field`, without key events.
/// Calls `before_write` after acquiring the App Turn right before BOTH the
/// `AXValue` write and the trailing `AXSelectedTextRange` caret write.
pub(crate) fn insert<E>(
    field: &ax::Element,
    text: &str,
    last: Option<&Selection>,
    stopped: &dyn Fn() -> bool,
    mut before_write: impl FnMut(),
    mut check_focus: impl FnMut() -> Result<(), E>,
) -> Result<Result<Selection, WriteError>, E> {
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    let now = current(field, last);
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    let (wanted, caret) = rules::insert(&now.value, Some(now.range), text);
    if let Err(err) = set_value(
        field,
        &now.value,
        &wanted,
        text,
        stopped,
        &mut before_write,
        &mut check_focus,
    )? {
        return Ok(Err(err));
    }
    // So the app's own caret follows, where it lets a client move it.
    finish_insert_with(
        stopped,
        || {
            ax::set_selected_range_if(field, (caret, 0), || {
                if stopped() {
                    return false;
                }
                before_write();
                !stopped()
            })
        },
        || ax::string_attribute(field, "AXValue").unwrap_or(wanted),
        check_focus,
        caret,
    )
}

/// Backspace at the agent's selection in `field`. Calls `before_write` after
/// acquiring the App Turn right before BOTH `AXValue` and `AXSelectedTextRange`.
pub(crate) fn delete_backward<E>(
    field: &ax::Element,
    last: Option<&Selection>,
    stopped: &dyn Fn() -> bool,
    mut before_write: impl FnMut(),
    mut check_focus: impl FnMut() -> Result<(), E>,
) -> Result<Result<Selection, WriteError>, E> {
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    let now = current(field, last);
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    let (wanted, caret) = rules::delete_backward(&now.value, Some(now.range));
    if wanted != now.value {
        if let Err(err) = set_value(
            field,
            &now.value,
            &wanted,
            "",
            stopped,
            &mut before_write,
            &mut check_focus,
        )? {
            return Ok(Err(err));
        }
        if stopped() {
            return Ok(Err(WriteError::Stopped));
        }
        let caret_res = ax::set_selected_range_if(field, (caret, 0), || {
            if stopped() {
                return false;
            }
            before_write();
            !stopped()
        });
        if caret_res.is_none() && stopped() {
            return Ok(Err(WriteError::Stopped));
        }
        if stopped() {
            return Ok(Err(WriteError::Stopped));
        }
        check_focus()?;
    }
    Ok(Ok(Selection {
        value: wanted,
        range: (caret, 0),
    }))
}

/// Select all of `field`'s text, for the next text or Backspace to
/// replace. Calls `before_write` after acquiring the App Turn right before
/// writing `AXSelectedTextRange`.
pub(crate) fn select_all(
    field: &ax::Element,
    stopped: &dyn Fn() -> bool,
    before_write: impl FnOnce(),
) -> Result<Selection, WriteError> {
    if stopped() {
        return Err(WriteError::Stopped);
    }
    let value = ax::string_attribute(field, "AXValue").unwrap_or_default();
    if stopped() {
        return Err(WriteError::Stopped);
    }
    let length = value.encode_utf16().count();
    let res = ax::set_selected_range_if(field, (0, length), || {
        if stopped() {
            return false;
        }
        before_write();
        !stopped()
    });
    if res.is_none() && stopped() {
        return Err(WriteError::Stopped);
    }
    Ok(Selection {
        value,
        range: (0, length),
    })
}

/// Return: the element's confirm action, or its press. The action taken,
/// and what the app answered: an error may come back from an action that
/// ran. A control that opens a menu gets neither. Calls `before_write` after
/// acquiring the App Turn right before each mutating AX action.
pub(crate) fn confirm(
    element: &ax::Element,
    stopped: &dyn Fn() -> bool,
    mut before_write: impl FnMut(),
) -> Result<(&'static str, ax::Action), WriteError> {
    if stopped() {
        return Err(WriteError::Stopped);
    }
    let menu = opens_menu(element);
    if menu {
        return Err(WriteError::Refused(menu_refusal(element)));
    }
    let actions = ax::actions(element);
    let field = rules::element_use(&role(element), &actions, menu) == ElementUse::Text;
    for (name, allowed) in [("AXConfirm", true), ("AXPress", !field)] {
        if !allowed || !actions.iter().any(|a| a == name) {
            continue;
        }
        if stopped() {
            return Err(WriteError::Stopped);
        }
        match ax::action_result_if(element, name, || {
            if stopped() {
                return false;
            }
            before_write();
            !stopped()
        }) {
            None if stopped() => return Err(WriteError::Stopped),
            None | Some(ax::Action::NotTaken) => {}
            Some(answer) => return Ok((name, answer)),
        }
    }
    if field {
        return Err(WriteError::Refused(no_submit(element)));
    }
    Err(WriteError::Refused(format!(
        "\"{}\" has no confirm action, so Return can't reach it without a key event",
        label(element)
    )))
}

/// Why Return can't submit a web field's form. Chromium gives a field no
/// confirm action, and nothing it publishes tells the button that
/// submits, which Return's implicit submission clicks, from one that
/// doesn't: both are `AXButton` with the same attributes. So Agent Screen
/// doesn't guess, and names the form's buttons for the agent to click.
fn no_submit(field: &ax::Element) -> String {
    let name = label(field);
    let form = ancestors(field).into_iter().find(|e| {
        rules::is_form(
            &role(e),
            &ax::string_attribute(e, "AXSubrole").unwrap_or_default(),
            &ax::string_attribute(e, "AXRoleDescription").unwrap_or_default(),
        )
    });
    let Some(form) = form else {
        return format!(
            "\"{name}\" has no confirm action and is in no form accessibility shows, so Return can't reach it without a key event. If the page has a button that acts on the field, click it"
        );
    };
    let buttons: Vec<String> = descendants(&form, |e| role(e) == "AXButton")
        .iter()
        .take(8)
        .map(|b| format!("\"{}\"", label(b)))
        .collect();
    if buttons.is_empty() {
        return format!(
            "\"{name}\" is a web text field with no confirm action, in a form without a button, which only a Return key event submits"
        );
    }
    format!(
        "\"{name}\" is a web text field with no confirm action, and accessibility doesn't say which of its form's buttons ({}) submits it, so Return can't submit the form without a key event, and Agent Screen doesn't guess. Click the button that submits it: the click presses it through accessibility, as Return would",
        buttons.join(", ")
    )
}

/// Where Tab moves: the outermost page around `element`, so it goes on
/// past a frame's end.
fn page_of(element: &ax::Element) -> Option<ax::Element> {
    std::iter::once(element.clone())
        .chain(ancestors(element))
        .filter(|e| role(e) == "AXWebArea")
        .last()
}

/// Tab (`forward`) or shift+Tab in `target`'s page: focus the next or
/// previous element that takes focus, from `from`, the element the agent
/// last picked, or else the page's focused element. The element focused,
/// and its label. Calls `before_write` right before writing `AXFocused` (after
/// the AX tree traversal finishes) so the caller captures live focus immediately
/// before mutating.
pub(crate) fn tab<E>(
    target: WindowTarget,
    from: Option<&ax::Element>,
    forward: bool,
    stopped: &dyn Fn() -> bool,
    before_write: impl FnOnce(),
    check_focus: impl FnMut() -> Result<(), E>,
) -> Result<Result<(ax::Element, String), WriteError>, E> {
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    ax::ensure_web_tree(target);
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    let Some(page) = from
        .filter(|e| ax::window_of(e) == Some(target.window_id))
        .and_then(page_of)
        .or_else(|| ax::window_element(target).and_then(|w| ax::web_area(&w)))
    else {
        return Ok(Err(WriteError::Refused(
                "your window shows no web page accessibility can reach, and Tab moves focus only within one".into(),
            )));
    };
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    let stops = descendants(&page, |e| {
        let role = role(e);
        rules::tab_stop(
            &role,
            ax::settable(e, "AXFocused"),
            flag(e, "AXEnabled").unwrap_or(true),
        ) && !(role == "AXMenuItem" && in_menu_control(e))
    });
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    let picked = from.and_then(|f| stops.iter().position(|s| **s == **f));
    let focused = || {
        stops
            .iter()
            .position(|s| flag(s, "AXFocused") == Some(true))
    };
    let at = picked.or_else(focused);
    let Some(next) = rules::next_stop(stops.len(), at, forward) else {
        return Ok(Err(WriteError::Refused(if stops.is_empty() {
            "the page in your window has no element that takes focus".into()
        } else {
            format!(
                "focus is on the page's {} element that takes focus, and past it a browser moves into its own controls, which have no route here",
                if forward { "last" } else { "first" }
            )
        })));
    };
    let element = stops[next].clone();
    let name = label(&element);
    let result = ax::set_attribute_result_if(&element, "AXFocused", CFBoolean::new(true), || {
        if stopped() {
            return false;
        }
        before_write();
        !stopped()
    });
    let verified = handle_write_result_with(
        result,
        stopped,
        check_focus,
        || format!("\"{name}\" refused focus through accessibility"),
        |err| {
            format!("\"{name}\" answered AXFocused with an error ({err:?}); focus may have moved")
        },
        |check_focus| {
            let started = Instant::now();
            poll_after_write_with(
                stopped,
                check_focus,
                || (flag(&element, "AXFocused") == Some(true)).then_some(()),
                std::thread::sleep,
                || started.elapsed(),
                Duration::from_millis(1000),
                || format!("\"{name}\" took no focus through accessibility"),
            )
        },
    )?;
    Ok(verified.map(|()| (element, name)))
}

/// Whether a menu item is an option of a closed control that opens a
/// menu, as a select's, which Chromium lists as focusable but Tab never
/// stops at.
fn in_menu_control(item: &ax::Element) -> bool {
    ancestors(item)
        .iter()
        .take(2)
        .any(|e| rules::may_open_menu(&role(e)))
}

/// Escape: the element's cancel action. Calls `before_write` right before
/// `AXCancel` (after reading `AXActions`), and uses the caller's pre-read
/// `name` so no AX reads run between `AXCancel` and `check_focus`.
pub(crate) fn cancel<E>(
    element: &ax::Element,
    name: &str,
    stopped: &dyn Fn() -> bool,
    before_write: impl FnOnce(),
    check_focus: impl FnMut() -> Result<(), E>,
) -> Result<Result<(), WriteError>, E> {
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    let result = if ax::actions(element).iter().any(|a| a == "AXCancel") {
        ax::action_result_if(element, "AXCancel", || {
            if stopped() {
                return false;
            }
            before_write();
            !stopped()
        })
    } else {
        Some(ax::Action::NotTaken)
    };
    handle_write_result_with(
        result,
        stopped,
        check_focus,
        || format!("\"{name}\" has no cancel action, so Escape can't reach it without a key event"),
        |err| format!("\"{name}\" answered AXCancel with an error ({err:?})"),
        |check_focus| {
            if stopped() {
                return Ok(Err(WriteError::Stopped));
            }
            check_focus()?;
            Ok(Ok(()))
        },
    )
}
