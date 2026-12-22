//! Resolves the number an agent uses to the element it saw under it.

use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::ax;
use crate::model::{DisplayId, WindowId, WindowTarget};
use crate::numbers::{Live, Numbers, Stale};
use agent_screen_model::direct_input::element_operation_token;
use agent_screen_model::real_click;
use gpui::{AsyncApp, Entity};

/// An element the agent named, with how it looked when the call began.
pub(in crate::control::agent) struct Numbered {
    pub(in crate::control::agent) number: usize,
    pub(in crate::control::agent) element: ax::Element,
    pub(in crate::control::agent) live: Live,
}

const UNANSWERED: &str = "the app didn't answer accessibility in time; it may be busy. Nothing was done; try again shortly";

/// Look up a numbered element without clamping negative indices onto element `0`.
pub(in crate::control::agent) fn lookup_numbered<T: Clone + Eq + std::hash::Hash>(
    numbers: &Numbers<T>,
    index: i64,
) -> (Option<(usize, T)>, bool) {
    usize::try_from(index).ok().map_or((None, false), |n| {
        (numbers.get(n).map(|e| (n, e.clone())), numbers.issued(n))
    })
}

/// Whether the same call already waits in the Input Queue, or ran from it
/// and nobody read how it ended. The call then answers for that request
/// rather than act again, so what its own input changed doesn't refuse it.
pub(super) fn asked_before(
    core: &Core,
    connection: u64,
    id: DisplayId,
    window: WindowId,
    index: i64,
    action: &str,
    value: Option<&str>,
) -> bool {
    let Ok(owner) = core.input_queue.owner(id, connection) else {
        return false;
    };
    let Ok(number) = usize::try_from(index) else {
        return false;
    };
    let direct = element_operation_token(id, window, action, number as u64, value);
    let right_click = (action == "right_click")
        .then(|| core.elements.get(&(id, window))?.frame(number))
        .flatten()
        .map(|frame| real_click::operation(window, frame.mid(), RIGHT_CLICK, 0));
    [Some(direct), right_click].into_iter().flatten().any(|op| {
        core.input_queue
            .queue
            .retry_of(&owner, &op, false)
            .is_some()
    })
}

const RIGHT_CLICK: real_click::Click = real_click::Click {
    button: real_click::Button::Right,
    count: 1,
};

/// The element under a number, if it still is what the agent saw there.
/// A call that `joins` its own earlier request takes the element as it is.
pub(super) async fn numbered_element(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    index: i64,
    joins: bool,
    cx: &mut AsyncApp,
) -> Result<Numbered, ControlError> {
    let found = core.read_with(cx, |c, _| {
        c.elements
            .get(&(id, target.window_id))
            .filter(|n| n.issued(0))
            .map(|n| lookup_numbered(n, index))
    });
    let (number, element) = match found {
        None => {
            return Err(ControlError::invalid(
                "call get_window_state for this window first",
            ));
        }
        Some((None, true)) => return Err(gone(index)),
        Some((None, false)) => {
            return Err(ControlError::not_found(format!(
                "no element {index}; call get_window_state again"
            )));
        }
        Some((Some(found), _)) => found,
    };
    let live = live_element(core, id, target, number, &element, joins, cx).await?;
    Ok(Numbered {
        number,
        element,
        live,
    })
}

/// How a numbered element looks now, if it still is what the agent saw or
/// the call `joins` its own earlier request.
pub(super) async fn live_element(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    number: usize,
    element: &ax::Element,
    joins: bool,
    cx: &mut AsyncApp,
) -> Result<Live, ControlError> {
    let item = ax::Sendable(element.clone());
    let live = match off(cx, move || ax::belongs(item.get(), target, true)).await {
        ax::Belongs::Here(live) => live,
        ax::Belongs::Gone => return Err(gone(number)),
        ax::Belongs::Unanswered => return Err(ControlError::failed(UNANSWERED)),
    };
    if joins {
        return Ok(live);
    }
    core.update(cx, |c, _| {
        c.numbers(id, target.window_id)
            .check(number, &live.face, live.title.as_deref())
    })
    .map_err(|why| stale(number, why))?;
    Ok(live)
}

fn gone(number: impl std::fmt::Display) -> ControlError {
    ControlError::not_found(format!(
        "element {number} is no longer in this window; call get_window_state again"
    ))
}

fn stale(number: usize, why: Stale) -> ControlError {
    ControlError::with_code(
        "stale_element",
        format!(
            "element {number} may belong to another view: {}. Nothing was done. Call get_window_state again and use the numbers it gives.",
            why.reason()
        ),
    )
    .with_sent(false)
}

/// A number retained from this window, checked against its live AX parent
/// chain. Failure is an invalid root, never a claim that the window closed.
/// Reading below another view's element does no harm, so its view is not
/// checked.
pub(super) async fn read_root(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    root: Option<usize>,
    cx: &mut AsyncApp,
) -> Result<Option<ax::Sendable>, ControlError> {
    let Some(number) = root else { return Ok(None) };
    let element = core.read_with(cx, |c, _| {
        c.elements.get(&(id, target.window_id)).and_then(|numbers| numbers.get(number)).cloned()
    }).ok_or_else(|| ControlError::invalid(format!(
        "root element {number} is unavailable in this window; call get_window_state without root and with a small max_depth to find it"
    )))?;
    let retained = ax::Sendable(element.clone());
    match off(cx, move || ax::belongs(retained.get(), target, false)).await {
        ax::Belongs::Here(_) => Ok(Some(ax::Sendable(element))),
        ax::Belongs::Gone => Err(ControlError::invalid(format!(
            "root element {number} no longer belongs to this window; call get_window_state without root to find it again"
        ))),
        ax::Belongs::Unanswered => Err(ControlError::failed(UNANSWERED)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stale_element_says_nothing_was_sent() {
        for why in [Stale::Face, Stale::View, Stale::Input, Stale::Unseen] {
            let error = stale(4, why);
            assert_eq!(error.code, "stale_element");
            assert_eq!(error.sent, Some(false));
            assert!(error.message.starts_with("element 4 may belong"));
            assert!(error.message.contains(why.reason()));
            assert!(error.message.contains("get_window_state"));
        }
    }
}
