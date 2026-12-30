//! Where a numbered element is now, for a drag or scroll that starts or ends
//! on it.

use super::super::reply;
use super::super::screenshot::display_scale;
use super::{element_center, unreachable_center};
use crate::control::off;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::{ax, cg};
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::model::Placed;
use agent_screen_model::shared_app::Center;
use gpui::{AsyncApp, Entity};
use serde_json::json;

pub(super) async fn locate(
    core: &Entity<Core>,
    id: DisplayId,
    window: WindowTarget,
    element: &ax::Element,
    cx: &mut AsyncApp,
) -> Reply {
    let e = ax::Sendable(element.clone());
    let area = cg::display_bounds(id);
    let placed = off(cx, move || ax::placed(e.get()))
        .await
        .ok_or_else(|| ControlError::failed(Placed::NOWHERE))?;
    let scale = display_scale(core, id, cx);
    let hidden = || ControlError::failed(Placed::HIDDEN);
    let shot = placed.in_shot(area, scale).ok_or_else(hidden)?;
    let point = placed.inside(area).shown().ok_or_else(hidden)?.mid();
    let (at, _) = element_center(element, window, Some(point), cx).await;
    if !matches!(at, Center::Window) {
        return Err(ControlError::failed(unreachable_center(at)));
    }
    reply(json!(shot))
}
