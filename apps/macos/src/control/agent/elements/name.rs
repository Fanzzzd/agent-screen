//! Finds the element a step names, in the window as it is now. The agent
//! gets its number and none of the tree, so no other element counts as seen.

use super::super::wire::FindParams;
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::ax;
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::tree::name::{Miss, find, row_of};
use gpui::{AsyncApp, Entity};

pub(super) async fn number(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    FindParams { name, row }: FindParams,
    cx: &mut AsyncApp,
) -> Result<usize, ControlError> {
    let epoch = core.update(cx, |c, _| c.numbers(id, target.window_id).epoch());
    let snapshot = off(cx, move || {
        ax::snapshot(target, (0.0, 0.0), 1.0, None, None)
    })
    .await?;
    // Before any refusal: a title that changes back still showed another view.
    core.update(cx, |c, _| {
        c.numbers(id, target.window_id)
            .retitle(snapshot.title.as_deref());
    });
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
    // The words of a text and what a row holds change under the same face.
    let held = place == found && face.0.label.is_some() && face.0.role != "AXStaticText";
    let said = (!held).then_some(name);
    Ok(core.update(cx, |c, _| {
        c.numbers(id, target.window_id)
            .found(element, face, said, snapshot.title.as_deref(), epoch)
    }))
}
