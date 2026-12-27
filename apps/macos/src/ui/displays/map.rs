//! The Displays Window's map: the user's screens drawn to scale, and the
//! `Fit` that places global rects on it.

use super::Displays;
use super::arrange::{Grab, Grip, STRIP_GRAB};
use super::text::tile_name;
use crate::i18n::t;
use crate::mac::uc::Snapshot;
use crate::num::to_f32;
use crate::ui::kit::{Keyboard, elevation};
use crate::ui::theme::Theme;
use agent_screen_model::arrangement::Side;
use agent_screen_model::model::{DisplayId, Rect};
use agent_screen_model::uc::Diagnosis;
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, Context, CursorStyle, InteractiveElement, IntoElement, MouseButton, ObjectFit,
    ParentElement, Role, StatefulInteractiveElement, Styled, StyledImage, canvas, div, img, px,
    svg,
};

pub(super) const CANVAS: (f32, f32) = (592., 264.);
/// Room around the screens on the map, inside its clipping well: a
/// dragged tile's shadow (`elevation::CARD`) fits in it.
pub(super) const FIT_MARGIN: f64 = 16.;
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
        let at = self.canvas_at.clone();
        let dot = theme.secondary.opacity(0.18);
        let mut children = self.target_views(fit, theme, cx);
        self.draw_tiles(snapshot, fit, theme, cx, &mut children);
        div()
            .id("displays-canvas")
            .relative()
            .flex_none()
            .w(px(CANVAS.0))
            .h(px(CANVAS.1))
            .rounded(px(12.))
            .overflow_hidden()
            .bg(theme.sidebar)
            .shadow(vec![elevation::inset_ring(theme.hairline, 1.)])
            .child(
                canvas(
                    move |bounds, _, _| at.set(Some(bounds)),
                    move |bounds, (), window, _| {
                        for x in (8_u16..592).step_by(16) {
                            for y in (8_u16..264).step_by(16) {
                                let origin =
                                    bounds.origin + gpui::point(px(f32::from(x)), px(f32::from(y)));
                                window.paint_quad(
                                    gpui::fill(
                                        gpui::Bounds::new(origin, gpui::size(px(1.4), px(1.4))),
                                        dot,
                                    )
                                    .corner_radii(px(0.7)),
                                );
                            }
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .children(children)
            .child(self.parking_row(theme, cx))
    }

    fn target_views(&self, fit: Fit, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut children = Vec::new();
        for (index, target) in self.targets().into_iter().enumerate() {
            let (x, y, w, h) = fit.place(&target);
            let entity = cx.entity().downgrade();
            let accent = theme.accent;
            let diameter = w.min(h).clamp(20., 26.);
            children.push(
                div()
                    .id(("displays-place", index))
                    .role(Role::Button)
                    .aria_label(t("Place display here", "将显示器放在这里"))
                    .absolute()
                    .left(px(x + (w - diameter) / 2.))
                    .top(px(y + (h - diameter) / 2.))
                    .size(px(diameter))
                    .rounded_full()
                    .bg(theme.card)
                    .border_1()
                    .border_color(theme.card_border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.secondary)
                    .cursor_pointer()
                    .hover(move |s| {
                        s.bg(accent.opacity(0.12))
                            .text_color(accent)
                            .border_color(accent)
                    })
                    .keyboard(
                        move |cx| {
                            entity.update(cx, |d, cx| d.place(target, cx)).ok();
                        },
                        theme,
                    )
                    .child(
                        svg()
                            .path("icons/plus.svg")
                            .size(px(14.))
                            .text_color(accent),
                    )
                    .into_any_element(),
            );
        }
        children
    }

    fn draw_tiles(
        &self,
        snapshot: &Snapshot,
        fit: Fit,
        theme: &Theme,
        cx: &mut Context<Self>,
        children: &mut Vec<AnyElement>,
    ) {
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
        if let Some(drag) = drag {
            children.push(drag_origin(
                self.motion.projected(fit.place(&drag.from)),
                theme,
            ));
            if let Some(rect) = self.draft.rect(drag.id) {
                let (x, y, w, h) = self.motion.projected(fit.place(&rect));
                children.push(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px(w))
                        .h(px(h))
                        .rounded(px(8.))
                        .border_2()
                        .border_color(theme.accent)
                        .bg(theme.accent.opacity(0.18))
                        .into_any_element(),
                );
            }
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
                picture: self.pictures.get(&id).cloned(),
                linked: edge.is_some(),
                selected: movable && self.selected == Some(id),
                dragging: drag.is_some_and(|d| d.id == id),
            };
            let menu_bar_away = matches!(self.grab.map(|g| g.grip), Some(Grip::MenuBar { .. }))
                && self.grab.is_some_and(|g| g.moved);
            let frame = self.motion.frame(id).unwrap_or_else(|| fit.place(&rect));
            let view = tile_view(
                frame,
                tile_name(&snapshot.inventory, id),
                Some(size_text(&rect)),
                id == main && !menu_bar_away,
                look,
                edge.flatten(),
                theme,
            );
            let view = view.id(gpui::ElementId::Name(format!("displays-tile-{id}").into()));
            let view = if movable {
                let (_, ty, _, _) = frame;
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
    }
}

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

fn menu_bar_ghost((x, y): (f32, f32), width: f32, theme: &Theme) -> AnyElement {
    div()
        .absolute()
        .left(px(x - width / 2.))
        .top(px(y - 4.))
        .w(px(width))
        .h(px(8.))
        .rounded(px(3.))
        .bg(theme.secondary.opacity(0.85))
        .shadow(elevation::card())
        .into_any_element()
}

fn size_text(r: &Rect) -> String {
    format!(
        "{} × {}",
        crate::num::round_i64(r.width),
        crate::num::round_i64(r.height)
    )
}

pub(super) enum TileLook {
    User {
        picture: Option<std::sync::Arc<gpui::Image>>,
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
) -> gpui::Div {
    let (x, y, w, h) = at;
    let frame = div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w))
        .h(px(h))
        .rounded(px(8.))
        .overflow_hidden();
    let TileLook::User {
        picture,
        linked,
        selected,
        dragging,
    } = look
    else {
        return frame.border_1().border_color(theme.secondary.opacity(0.45));
    };
    let mut shadow = if dragging {
        elevation::card()
    } else {
        elevation::raised()
    };
    if selected || dragging {
        shadow.push(elevation::focus_ring(theme.accent));
    }
    let bezel = gpui::black().opacity(0.85);
    let radius = px(6.);
    let has_picture = picture.is_some();
    let panel = div()
        .size_full()
        .relative()
        .rounded(radius)
        .overflow_hidden()
        .bg(theme.menu_strip)
        .when_some(picture, |d, image| {
            d.child(
                img(image)
                    .absolute()
                    .size_full()
                    .rounded(radius)
                    .object_fit(ObjectFit::Fill),
            )
            .child(
                div()
                    .absolute()
                    .size_full()
                    .rounded(radius)
                    .bg(gpui::linear_gradient(
                        180.,
                        gpui::linear_color_stop(gpui::black().opacity(0.), 0.25),
                        gpui::linear_color_stop(gpui::black().opacity(0.75), 1.),
                    )),
            )
        })
        .when(main, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .rounded_t(radius)
                    .h(px((h * 0.06).clamp(4., 8.)))
                    .bg(gpui::white().opacity(0.89)),
            )
        })
        .when_some(edge, |d, side| {
            let bar = div()
                .absolute()
                .top(px(h * 0.32))
                .h(px(h * 0.36))
                .w(px(3.))
                .rounded_full()
                .bg(theme.green);
            d.child(match side {
                Side::Left => bar.left(px(2.)),
                Side::Right => bar.right(px(2.)),
            })
        })
        .child(screen_label(w, h, label, size, has_picture, theme));
    frame
        .p(px(2.))
        .bg(bezel)
        .shadow(shadow)
        .when(linked && edge.is_none(), |d| d.bg(theme.green))
        .child(panel)
}

fn screen_label(
    w: f32,
    h: f32,
    label: String,
    size: Option<String>,
    has_picture: bool,
    theme: &Theme,
) -> gpui::Div {
    div()
        .absolute()
        .bottom(px((h * 0.10).clamp(4., 16.)))
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .text_color(if has_picture {
            gpui::white()
        } else {
            theme.label
        })
        .when(w >= 38. && h >= 22., |d| {
            d.child(
                div()
                    .max_w(px((w - 14.).max(0.)))
                    .truncate()
                    .text_size(px(if w >= 140. { 12.5 } else { 11. }))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(label),
            )
        })
        .when_some(size.filter(|_| w >= 84. && h >= 58.), |d, size| {
            d.child(
                div()
                    .text_size(px(10.5))
                    .text_color(if has_picture {
                        gpui::white().opacity(0.82)
                    } else {
                        theme.secondary
                    })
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
    pub(super) fn for_screens(rects: &[Rect]) -> Self {
        let top = super::parking::HEIGHT;
        let mut fit = Self::new(rects, (CANVAS.0, CANVAS.1 - top));
        fit.offset.1 += f64::from(top);
        fit
    }

    pub(super) fn new(rects: &[Rect], (w, h): (f32, f32)) -> Self {
        let margin = FIT_MARGIN;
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
        let (x, y) = r.mid();
        let width = (r.width * self.scale - 6.).max(4.);
        let height = (r.height * self.scale - 6.).max(4.);
        (
            to_f32((x - self.origin.0) * self.scale + self.offset.0 - width / 2.),
            to_f32((y - self.origin.1) * self.scale + self.offset.1 - height / 2.),
            to_f32(width),
            to_f32(height),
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
