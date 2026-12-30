//! Where a numbered element is now, for a drag or scroll that starts or ends
//! on it.

use super::super::reply;
use super::super::screenshot::display_scale;
use super::{element_center, unreachable_center};
use crate::control::off;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::{ax, cg};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::shared_app::Center;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};

/// The element's frame, and the part of it that its scroll areas and the
/// display show, each as a center and size in screenshot pixels.
pub(super) async fn locate(
    core: &Entity<Core>,
    id: DisplayId,
    window: WindowTarget,
    element: &ax::Element,
    cx: &mut AsyncApp,
) -> Reply {
    let e = ax::Sendable(element.clone());
    let area = cg::display_bounds(id);
    let (whole, shown) = off(cx, move || ax::shown_frame(e.get(), area))
        .await
        .ok_or_else(|| ControlError::failed("the app gives the element no place; use at"))?;
    let shown = shown.ok_or_else(|| {
        ControlError::failed(
            "the element is scrolled out of view. Scroll to it first, then use its number again",
        )
    })?;
    let point = shown.mid();
    let (at, _) = element_center(element, window, Some(point), cx).await;
    if !matches!(at, Center::Window) {
        return Err(ControlError::failed(unreachable_center(at)));
    }
    let scale = display_scale(core, id, cx);
    let pixels = |f: Rect| -> Value {
        let (x, y) = f.mid();
        json!([
            (x - area.x) * scale,
            (y - area.y) * scale,
            f.width * scale,
            f.height * scale
        ])
    };
    reply(json!({ "at": pixels(whole), "shown": pixels(shown) }))
}
