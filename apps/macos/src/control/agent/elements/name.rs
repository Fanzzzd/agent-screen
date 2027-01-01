//! Finds the element a step names, in the window as it is now. The agent
//! gets its number and none of the tree, so no other element counts as seen.

use super::super::displays::lifetime::ended_during_lifetime_in;
use super::super::user_display::DisplayBinding;
use super::super::wire::FindParams;
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::ax;
use crate::model::WindowTarget;
use crate::numbers::Numbers;
use agent_screen_model::tree::name::{Miss, find, row_of};
use gpui::{AsyncApp, Entity};

pub(super) async fn number(
    core: &Entity<Core>,
    binding: &DisplayBinding,
    target: WindowTarget,
    FindParams { name, row }: FindParams,
    cx: &mut AsyncApp,
) -> Result<usize, ControlError> {
    let epoch = core.update(cx, |c, _| numbers(c, binding, target).map(|n| n.epoch()))?;
    let snapshot = off(cx, move || {
        ax::snapshot(target, (0.0, 0.0), 1.0, None, None)
    })
    .await?;
    // Before any refusal: a title that changes back still showed another view.
    core.update(cx, |c, _| {
        numbers(c, binding, target).map(|n| n.retitle(snapshot.title.as_deref()))
    })?;
    let entries = snapshot
        .entries()
        .filter(|_| snapshot.completeness.is_complete())
        .ok_or_else(|| {
            ControlError::failed(
                "the window's elements could not all be read, so the name may not be the only one. Use element",
            )
        })?;
    let found = find(&entries, &name).map_err(|miss| match miss {
        Miss::Nothing => {
            ControlError::not_found(format!("nothing in the window is named {name:?} now"))
        }
        Miss::Several(n) => {
            ControlError::invalid(format!("{n} elements are named {name:?}. Use element"))
        }
    })?;
    let place = row
        .then(|| row_of(&entries, found))
        .flatten()
        .unwrap_or(found);
    let element = snapshot.elements[place].clone();
    let face = snapshot.faces[place].clone();
    core.update(cx, |c, _| {
        numbers(c, binding, target)
            .map(|n| n.found(element, face, name, snapshot.title.as_deref(), epoch))
    })
}

/// The window's numbers while its display is still the one the call began on.
/// An ended display has none, and asking for them would bring them back.
fn numbers<'c>(
    c: &'c mut Core,
    binding: &DisplayBinding,
    target: WindowTarget,
) -> Result<&'c mut Numbers<ax::Element>, ControlError> {
    let id = binding.id;
    let now = c.displays.get(id).map(|d| DisplayBinding::capture(id, d));
    if now.as_ref() != Some(binding) {
        let began = Some((binding.kind, binding.lifetime));
        return Err(ended_during_lifetime_in(c, id, began));
    }
    Ok(c.numbers(id, target.window_id))
}
