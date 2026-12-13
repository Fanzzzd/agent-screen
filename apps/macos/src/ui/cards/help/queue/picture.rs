//! The Input Queue card's pictures: a display's drag paths and click targets, and its list rows.

use super::view::{Item, QueueView, Step};
use crate::core::Core;
use crate::i18n::t;
use crate::model::DisplayId;
use crate::ui::cards::help::picture;
use crate::ui::kit::{Tone, card_button, tabular};
use crate::ui::peek;
use crate::ui::shell::{self, Shell};
use crate::ui::theme::to_f32;
use crate::ui::theme::{self, Theme};
use agent_screen_model::input_queue::Plan;
use core_video::pixel_buffer::CVPixelBuffer;
use gpui::{
    Bounds, InteractiveElement, IntoElement, ObjectFit, ParentElement, PathBuilder, Pixels,
    StatefulInteractiveElement, Styled, WeakEntity, Window, canvas, div, point,
    prelude::FluentBuilder, px, surface,
};

/// One request of several, numbered as its path on the picture is.
pub(super) fn list_row(i: usize, item: &Item, several: bool, zh: bool, theme: &Theme) -> gpui::Div {
    let (number, text) = match item.step {
        _ if item.takeover => (theme.secondary, theme.secondary),
        Step::Done => (theme.secondary, theme.secondary),
        Step::Now => (theme.red, theme.label),
        Step::Pending => (theme.orange, theme.label),
    };
    let leading = if zh { 16. } else { 17. };
    div()
        .flex_none()
        .flex()
        .items_start()
        .gap(px(8.))
        .py(px(if zh { 3. } else { 5. }))
        .when(i > 0, |d| d.border_t_1().border_color(theme.hairline))
        .text_size(px(12.))
        .line_height(px(leading))
        .child(
            div()
                .flex_none()
                .w(px(16.))
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .font_features(tabular())
                .text_color(number)
                .child((i + 1).to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .line_clamp(2)
                        .text_ellipsis()
                        .text_color(text)
                        .child(item.text.clone()),
                )
                .when(item.takeover, |d| {
                    d.child(
                        div()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(theme.secondary)
                            .child(t("You are using this display", "你正在操作此显示器")),
                    )
                }),
        )
        .when(several, |d| {
            d.child(
                div()
                    .flex_none()
                    .max_w(px(96.))
                    .truncate()
                    .text_size(px(11.))
                    .text_color(theme.secondary)
                    .child(item.agent.clone()),
            )
        })
}

/// A drag's path or a click's point on the picture, in the picture's
/// points.
struct Mark {
    from: (f32, f32),
    /// Where a drag ends; a click has none.
    to: Option<(f32, f32)>,
    /// How far above the higher end the arc's control point sits.
    bow: f32,
    /// A click's presses, one ring each.
    presses: u8,
    step: Step,
    /// On a display in Takeover: Allow doesn't cover it.
    held: bool,
    number: Option<usize>,
}

/// The rings around a click's point: the first one's radius, and how far
/// apart they are.
const RING: f32 = 4.5;
const RING_STEP: f32 = 3.;

impl Mark {
    fn to(&self) -> (f32, f32) {
        self.to.unwrap_or(self.from)
    }

    /// The outermost ring's radius, or a drag's end ring's.
    fn reach(&self) -> f32 {
        RING + RING_STEP * f32::from(self.presses.max(1) - 1)
    }

    fn control(&self) -> (f32, f32) {
        let to = self.to();
        (
            f32::midpoint(self.from.0, to.0),
            self.from.1.min(to.1) - self.bow,
        )
    }

    /// The point at `t` along the arc.
    fn at(&self, t: f32) -> (f32, f32) {
        let (c, to) = (self.control(), self.to());
        let u = 1. - t;
        (
            u * u * self.from.0 + 2. * u * t * c.0 + t * t * to.0,
            u * u * self.from.1 + 2. * u * t * c.1 + t * t * to.1,
        )
    }
}

/// How high a path's arc bows, in display points.
const BOW: f32 = 72.;

/// The display's picture with each drag and click of its own drawn on it,
/// a drag as an arc from a dot to a ring and a click as a dot in a ring
/// for each press: done ones grey, a done path dashed, the running one red
/// with the pointer on it, the rest orange, numbered when there are
/// several.
pub(super) fn queue_picture(
    id: DisplayId,
    size: (f64, f64),
    frame: Option<CVPixelBuffer>,
    view: &QueueView,
    theme: &Theme,
) -> gpui::AnyElement {
    let fit = picture(size);
    let numbered = view.items.len() > 1;
    let marks: Vec<Mark> = view
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.display == id)
        .filter_map(|(i, item)| {
            let (area, from, to, presses) = match &item.plan {
                Some(Plan::Drag(drag)) => (drag.area, drag.from, Some(drag.to), 0),
                Some(Plan::Click(click)) => (click.area, click.at, None, click.click.count),
                // A menu item's place on the menu bar is known only once
                // its app's menus show there, when it runs.
                _ => return None,
            };
            if area.width <= 0. || area.height <= 0. {
                return None;
            }
            let sx = fit.0 / to_f32(area.width);
            let sy = fit.1 / to_f32(area.height);
            let at = |p: (f64, f64)| (to_f32(p.0 - area.x) * sx, to_f32(p.1 - area.y) * sy);
            Some(Mark {
                from: at(from),
                to: to.map(at),
                bow: BOW * sy,
                presses,
                step: item.step,
                held: item.takeover,
                number: numbered.then_some(i + 1),
            })
        })
        .collect();
    let color = |m: &Mark| match m.step {
        _ if m.held => theme.secondary.opacity(0.7),
        Step::Done => theme.secondary.opacity(0.7),
        Step::Now => theme.red,
        Step::Pending => theme.orange,
    };
    let badges: Vec<gpui::AnyElement> = marks
        .iter()
        .filter_map(|m| {
            let number = m.number?;
            let r = 6.5;
            // Above a drag's start, or a click's outer ring.
            let lift = if m.to.is_some() {
                12.
            } else {
                m.reach() + 3. + r
            };
            Some(
                div()
                    .absolute()
                    .left(px(m.from.0 - if m.to.is_some() { 1. } else { 0. } - r))
                    .top(px(m.from.1 - lift - r))
                    .size(px(r * 2.))
                    .rounded_full()
                    .bg(color(m))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(9.))
                    .line_height(px(r * 2.))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(gpui::white())
                    .child(number.to_string())
                    .into_any_element(),
            )
        })
        .collect();
    let colors: Vec<_> = marks.iter().map(color).collect();
    let picture = match frame.filter(|_| crate::mac::permissions::last().screen) {
        Some(frame) => surface(frame)
            .object_fit(ObjectFit::Contain)
            .size_full()
            .into_any_element(),
        None => peek::waiting(id, 10.5).into_any_element(),
    };
    div()
        .flex_none()
        .flex()
        .justify_center()
        .child(
            div()
                .relative()
                .w(px(fit.0))
                .h(px(fit.1))
                .rounded(px(9.))
                .overflow_hidden()
                .bg(theme.screen_empty)
                .child(picture)
                .child(theme::round_corners(9., theme.card))
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds: Bounds<Pixels>,
                              (),
                              window: &mut Window,
                              _: &mut gpui::App| {
                            paint_marks(bounds, &marks, &colors, window);
                        },
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                )
                .children(badges),
        )
        .into_any_element()
}

/// Paints each path: done ones first, so the running one lies on top.
fn paint_marks(bounds: Bounds<Pixels>, marks: &[Mark], colors: &[gpui::Hsla], window: &mut Window) {
    let (ox, oy) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
    let p = |(x, y): (f32, f32)| point(px(ox + x), px(oy + y));
    let circle = |c: (f32, f32), r: f32| -> Vec<gpui::Point<Pixels>> {
        (0..32_u8)
            .map(|i| {
                let a = f32::from(i) / 32. * std::f32::consts::TAU;
                p((c.0 + r * a.cos(), c.1 + r * a.sin()))
            })
            .collect()
    };
    let rank = |s: Step| match s {
        Step::Done => 0,
        Step::Pending => 1,
        Step::Now => 2,
    };
    let mut order: Vec<usize> = (0..marks.len()).collect();
    order.sort_by_key(|&i| rank(marks[i].step));
    for i in order {
        let (m, color) = (&marks[i], colors[i]);
        let Some(to) = m.to else {
            // A click: a dot, and a ring for each press.
            let mut dot = PathBuilder::fill();
            dot.add_polygon(&circle(m.from, 2.5), true);
            if let Ok(path) = dot.build() {
                window.paint_path(path, color);
            }
            for press in 0..m.presses.max(1) {
                let mut ring = PathBuilder::stroke(px(if press == 0 { 1.6 } else { 1.2 }));
                ring.add_polygon(&circle(m.from, RING + RING_STEP * f32::from(press)), true);
                if let Ok(path) = ring.build() {
                    window.paint_path(path, color.opacity(1. - 0.25 * f32::from(press)));
                }
            }
            if m.step == Step::Now {
                paint_pointer(m.from, &p, window);
            }
            continue;
        };
        let mut arc = PathBuilder::stroke(px(1.6));
        if m.step == Step::Done {
            arc = arc.dash_array(&[px(2.), px(3.)]);
        }
        arc.move_to(p(m.from));
        arc.curve_to(p(to), p(m.control()));
        if let Ok(path) = arc.build() {
            window.paint_path(path, color);
        }
        let mut dot = PathBuilder::fill();
        dot.add_polygon(&circle(m.from, 3.), true);
        if let Ok(path) = dot.build() {
            window.paint_path(path, color);
        }
        let mut ring = PathBuilder::stroke(px(1.6));
        ring.add_polygon(&circle(to, RING), true);
        if let Ok(path) = ring.build() {
            window.paint_path(path, color);
        }
        if m.step == Step::Now {
            paint_pointer(m.at(0.55), &p, window);
        }
    }
}

/// The arrow of `icons/pointer.svg`, white with a dark outline, its tip
/// near `at`.
fn paint_pointer(
    at: (f32, f32),
    p: &impl Fn((f32, f32)) -> gpui::Point<Pixels>,
    window: &mut Window,
) {
    const ARROW: [(f32, f32); 12] = [
        (5.2, 2.6),
        (6.3, 1.9),
        (19.7, 8.2),
        (19.6, 9.7),
        (14.0, 11.4),
        (18.2, 18.0),
        (17.9, 19.1),
        (15.8, 20.3),
        (14.7, 20.0),
        (10.6, 13.4),
        (6.6, 17.7),
        (5.2, 17.2),
    ];
    let points: Vec<_> = ARROW
        .iter()
        .map(|(x, y)| p((at.0 - 2. + x * 0.62, at.1 - 2. + y * 0.62)))
        .collect();
    let mut fill = PathBuilder::fill();
    fill.add_polygon(&points, true);
    if let Ok(path) = fill.build() {
        window.paint_path(path, gpui::white());
    }
    let mut outline = PathBuilder::stroke(px(0.9));
    outline.add_polygon(&points, true);
    if let Ok(path) = outline.build() {
        window.paint_path(path, gpui::black());
    }
}

/// The actions waiting for the user to leave an app, as the tiles' waiting
/// lines say, while the card shows for something else: a row per display,
/// each with Let the agent continue, whose press runs that display's
/// actions waiting on its app (`control::front_hold`). Empty while none
/// waits.
pub(super) fn waiting_rows(
    core: &Core,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> Vec<gpui::Stateful<gpui::Div>> {
    core.displays
        .list
        .iter()
        .filter(|d| d.is_live() && !d.takeover)
        .filter_map(|d| {
            let app = core.input_queue.waiting_line(d.id)?;
            Some(waiting_row(d.id, d.agent_name(), &app, theme, shell))
        })
        .collect()
}

fn waiting_row(
    display: DisplayId,
    agent: &str,
    app: &str,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> gpui::Stateful<gpui::Div> {
    let text = tf!(
        "{agent} waits for you to leave {app}",
        "{agent} 等你离开 {app}"
    );
    let shell = shell.clone();
    // Its own id, as each display's row has the same button.
    div()
        .id(("waiting-row", display as usize))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(8.))
        .pt(px(6.))
        .border_t_1()
        .border_color(theme.hairline)
        .child(
            div()
                .flex_1()
                .min_w_0()
                // Two lines, so the app's name shows beside the button.
                .line_clamp(2)
                .text_ellipsis()
                .text_size(px(12.))
                .text_color(theme.label)
                .child(text),
        )
        .child(
            card_button(
                "input-let-continue",
                t("Let the agent continue", "让 Agent 继续"),
                Tone::Accent,
                theme,
            )
            .flex_none()
            .h(px(24.))
            .px(px(10.))
            .text_size(px(11.))
            .on_click(move |_, window, cx| {
                shell::let_continue(&shell, display, window, cx);
            }),
        )
}
