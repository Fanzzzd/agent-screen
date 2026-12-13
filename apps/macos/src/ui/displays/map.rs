//! The Displays Window's map: the user's screens drawn to scale, and the
//! `Fit` that places global rects on it.

use super::Displays;
use super::arrange::{Grab, Grip, STRIP_GRAB};
use super::text::tile_name;
use crate::mac::uc::Snapshot;
use crate::ui::theme::to_f32;
use crate::ui::theme::{self, Theme};
use agent_screen_model::arrangement::Side;
use agent_screen_model::model::{DisplayId, Rect};
use agent_screen_model::uc::Diagnosis;
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, Context, CursorStyle, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Styled, canvas, div, px,
};

pub(super) const CANVAS: (f32, f32) = (592., 236.);
pub(super) const MAP: (f32, f32) = (520., 200.);

impl Displays {
    /// The map of the user's screens. With two or more, each can be
    /// dragged; the main one's menu bar too.
    pub(super) fn map_view(
        &self,
        snapshot: &Snapshot,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let fit = self.fit();
        let tiles = snapshot.inventory.ui_tiles();
        let linked: Vec<(DisplayId, Option<Side>)> = snapshot
            .diagnoses
            .iter()
            .filter_map(|d| match d {
                Diagnosis::OnUser { display, side, .. } => Some((*display, *side)),
                _ => None,
            })
            .collect();
        let arranging = self.arranging();
        let drag = self
            .draft
            .drag()
            .filter(|_| self.grab.is_some_and(|g| g.moved));
        let main = self.draft.main();
        let at = self.canvas_at.clone();
        let mut children: Vec<AnyElement> = Vec::new();
        // Where the dragged screen was when the drag began.
        if let Some(drag) = drag {
            children.push(drag_origin(fit.place(&drag.from), theme));
        }
        // The dragged screen draws last, over the others.
        let mut order: Vec<&agent_screen_model::inventory::Tile> = tiles.iter().collect();
        order.sort_by_key(|t| drag.is_some_and(|d| d.id == t.display.id()));
        for tile in order {
            let id = tile.display.id();
            let rect = self.draft.rect(id).unwrap_or(tile.bounds);
            let edge = linked.iter().find(|(d, _)| *d == id).map(|(_, s)| *s);
            let movable = arranging && tile.active && self.draft.rect(id).is_some();
            let look = TileLook::User {
                linked: edge.is_some(),
                selected: movable && self.selected == Some(id),
                dragging: drag.is_some_and(|d| d.id == id),
            };
            let menu_bar_away = matches!(self.grab.map(|g| g.grip), Some(Grip::MenuBar { .. }))
                && self.grab.is_some_and(|g| g.moved);
            let view = tile_view(
                fit.place(&rect),
                tile_name(&snapshot.inventory, id),
                Some(size_text(&rect)),
                id == main && !menu_bar_away,
                look,
                edge.flatten(),
                theme,
            );
            let view = div()
                .id(gpui::ElementId::Name(format!("displays-tile-{id}").into()))
                .child(view);
            let view = if movable {
                let (_, ty, _, _) = fit.place(&rect);
                view.cursor(CursorStyle::OpenHand).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                        let at = (f32::from(e.position.x), f32::from(e.position.y));
                        let origin = this.canvas_origin();
                        // A press on the main screen's menu bar takes it.
                        let grip = if id == this.draft.main() && at.1 - origin.1 - ty < STRIP_GRAB {
                            Grip::MenuBar {
                                at: (at.0 - origin.0, at.1 - origin.1),
                            }
                        } else {
                            Grip::Tile(id)
                        };
                        this.press(grip, at, cx);
                        cx.stop_propagation();
                    }),
                )
            } else {
                view
            };
            children.push(view.into_any_element());
        }
        // The menu bar on its way to another screen.
        if let Some(Grab {
            grip: Grip::MenuBar { at: (x, y) },
            moved: true,
            ..
        }) = self.grab
        {
            let width = self
                .draft
                .rect(main)
                .map(|r| to_f32(r.width * fit.scale))
                .unwrap_or(80.)
                .clamp(40., 160.);
            children.push(menu_bar_ghost((x, y), width, theme));
        }
        div()
            .id("displays-canvas")
            .relative()
            .flex_none()
            .w(px(CANVAS.0))
            .h(px(CANVAS.1))
            .rounded(px(12.))
            .overflow_hidden()
            .bg(theme.control.opacity(0.5))
            .child(
                canvas(move |bounds, _, _| at.set(Some(bounds)), |_, (), _, _| {})
                    .absolute()
                    .size_full(),
            )
            .children(children)
    }
}

/// The dashed outline where a dragged screen was when the drag began.
fn drag_origin((x, y, w, h): (f32, f32, f32, f32), theme: &Theme) -> AnyElement {
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w))
        .h(px(h))
        .rounded(px(6.))
        .border_1()
        .border_dashed()
        .border_color(theme.secondary.opacity(0.6))
        .into_any_element()
}

/// The menu bar on its way to another screen, centered on the pointer.
fn menu_bar_ghost((x, y): (f32, f32), width: f32, theme: &Theme) -> AnyElement {
    div()
        .absolute()
        .left(px(x - width / 2.))
        .top(px(y - 4.))
        .w(px(width))
        .h(px(8.))
        .rounded(px(3.))
        .bg(theme.secondary.opacity(0.85))
        .shadow(vec![gpui::BoxShadow {
            color: gpui::black().opacity(0.25),
            offset: gpui::point(px(0.), px(2.)),
            blur_radius: px(6.),
            spread_radius: px(0.),
            inset: false,
        }])
        .into_any_element()
}

fn size_text(r: &Rect) -> String {
    format!(
        "{} × {}",
        theme::round_i64(r.width),
        theme::round_i64(r.height)
    )
}

#[derive(Clone, Copy)]
pub(super) enum TileLook {
    User {
        linked: bool,
        selected: bool,
        dragging: bool,
    },
    Hidden,
}

/// One display on the canvas or the map. `edge` marks the side the other
/// Mac meets.
pub(super) fn tile_view(
    at: (f32, f32, f32, f32),
    label: String,
    size: Option<String>,
    main: bool,
    look: TileLook,
    edge: Option<Side>,
    theme: &Theme,
) -> impl IntoElement {
    let (x, y, w, h) = at;
    let (bg, border, width) = match look {
        TileLook::User { dragging: true, .. } => (theme.accent.opacity(0.22), theme.accent, 2.),
        TileLook::User { selected: true, .. } => (theme.accent.opacity(0.1), theme.accent, 2.),
        TileLook::User { linked: true, .. } => (theme.accent.opacity(0.14), theme.accent, 2.),
        TileLook::User { .. } => (theme.card, theme.card_border, 1.),
        TileLook::Hidden => (gpui::transparent_black(), theme.secondary.opacity(0.45), 1.),
    };
    let user = matches!(look, TileLook::User { .. });
    let lifted = matches!(look, TileLook::User { dragging: true, .. });
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w))
        .h(px(h))
        .rounded(px(6.))
        .bg(bg)
        .border(px(width))
        .border_color(border)
        .overflow_hidden()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .when(lifted, |d| {
            d.shadow(vec![gpui::BoxShadow {
                color: gpui::black().opacity(0.22),
                offset: gpui::point(px(0.), px(4.)),
                blur_radius: px(12.),
                spread_radius: px(0.),
                inset: false,
            }])
        })
        .when(main && user, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px((h * 0.06).clamp(3., 8.)))
                    // Seen on a plain tile and on a tinted, selected one.
                    .bg(theme.secondary.opacity(0.55)),
            )
        })
        .when_some(edge, |d, side| {
            let bar = div()
                .absolute()
                .top(px(h * 0.2))
                .h(px(h * 0.6))
                .w(px(4.))
                .rounded_full()
                .bg(theme.accent);
            d.child(match side {
                Side::Left => bar.left(px(2.)),
                Side::Right => bar.right(px(2.)),
            })
        })
        .when(!label.is_empty(), |d| {
            d.child(
                div()
                    .max_w(px((w - 12.).max(0.)))
                    .truncate()
                    .text_size(px(11.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(label),
            )
        })
        .when_some(size, |d, size| {
            d.child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme.secondary)
                    .child(size),
            )
        })
}

/// Global display rects scaled to fit a box, centered, with a margin.
#[derive(Clone, Copy, Debug)]
pub(super) struct Fit {
    origin: (f64, f64),
    pub(super) scale: f64,
    offset: (f64, f64),
}

impl Fit {
    pub(super) fn new(rects: &[Rect], (w, h): (f32, f32)) -> Self {
        let margin = 16.;
        let Some(first) = rects.first() else {
            return Self {
                origin: (0., 0.),
                scale: 1.,
                offset: (0., 0.),
            };
        };
        let all = rects.iter().fold(*first, |a, r| a.union(r));
        let (bw, bh) = (f64::from(w) - margin * 2., f64::from(h) - margin * 2.);
        let scale = (bw / all.width.max(1.)).min(bh / all.height.max(1.));
        Self {
            origin: (all.x, all.y),
            scale,
            offset: (
                margin + (bw - all.width * scale) / 2.,
                margin + (bh - all.height * scale) / 2.,
            ),
        }
    }

    pub(super) fn place(&self, r: &Rect) -> (f32, f32, f32, f32) {
        let gap = 1.5;
        (
            to_f32((r.x - self.origin.0) * self.scale + self.offset.0 + gap),
            to_f32((r.y - self.origin.1) * self.scale + self.offset.1 + gap),
            to_f32((r.width * self.scale - gap * 2.).max(4.)),
            to_f32((r.height * self.scale - gap * 2.).max(4.)),
        )
    }

    /// The global point at canvas point `at`.
    pub(super) fn unplace(&self, (x, y): (f32, f32)) -> (f64, f64) {
        (
            (f64::from(x) - self.offset.0) / self.scale + self.origin.0,
            (f64::from(y) - self.offset.1) / self.scale + self.origin.1,
        )
    }
}
