//! Settings' controls: rows and sections, buttons, the Toggle, segments,
//! inline confirmations and the small marks. Every one the keyboard can
//! reach shows the same focus ring.

use crate::i18n::t;
use crate::ui::theme::Theme;
use gpui::{
    AnyElement, App, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, Role, SharedString, StatefulInteractiveElement, Styled, Toggled,
    div, prelude::FluentBuilder, px, svg,
};
use std::rc::Rc;

/// A button the keyboard reaches: Tab stops on it, Return or Space
/// presses it, and a ring shows it has the keyboard.
pub trait Keyboard: StatefulInteractiveElement + Styled + Sized {
    fn keyboard(self, action: impl Fn(&mut App) + 'static, theme: &Theme) -> Self {
        let action = Rc::new(action);
        let press = action.clone();
        let ring = theme.accent;
        self.tab_index(0)
            // A ring outside the control, so the layout doesn't move.
            .focus_visible(move |s| s.shadow(vec![ring_shadow(ring)]))
            .on_click(move |_, _, cx| action(cx))
            .on_key_down(move |e: &KeyDownEvent, _, cx| {
                if matches!(e.keystroke.key.as_str(), "enter" | "space")
                    && !e.keystroke.modifiers.modified()
                {
                    press(cx);
                    cx.stop_propagation();
                }
            })
    }
}

impl Keyboard for gpui::Stateful<gpui::Div> {}

pub fn ring_shadow(color: Hsla) -> gpui::BoxShadow {
    gpui::BoxShadow {
        color,
        offset: gpui::point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(2.),
        inset: false,
    }
}

fn inset_shadow(color: Hsla, width: f32) -> gpui::BoxShadow {
    gpui::BoxShadow {
        color,
        offset: gpui::point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(width),
        inset: true,
    }
}

/// A pill button, as in the other windows: plain, or filled with
/// `prominent`.
pub(crate) fn button(
    id: &'static str,
    title: SharedString,
    prominent: Option<Hsla>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    button_base(id, title.clone(), prominent, theme)
        .on_click(move |_, _, cx| action(cx))
        .child(title)
}

/// A Settings button: 28 pt, filled with `prominent` (blue for the next
/// step, orange for a fix, red for a dangerous confirmation), and the
/// keyboard reaches it.
pub fn key_button(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    prominent: Option<Hsla>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let title = title.into();
    button_base(id, title.clone(), prominent, theme)
        .keyboard(action, theme)
        .child(title)
}

/// As `key_button`, greyed out and inert while `enabled` is false.
pub fn key_button_if(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    prominent: Option<Hsla>,
    enabled: bool,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> AnyElement {
    let title = title.into();
    if enabled {
        key_button(id, title, prominent, theme, action).into_any_element()
    } else {
        button_base(id, title.clone(), None, theme)
            .opacity(0.4)
            .child(title)
            .into_any_element()
    }
}

fn button_base(
    id: impl Into<ElementId>,
    title: SharedString,
    prominent: Option<Hsla>,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let (bg, hover, fg) = match prominent {
        Some(color) => (color.opacity(0.9), color, gpui::white()),
        None => (theme.control, theme.control_hover, theme.label),
    };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(title)
        .flex_none()
        .h(px(28.))
        .px(px(14.))
        .flex()
        .items_center()
        .rounded_full()
        .bg(bg)
        .hover(move |s| s.bg(hover))
        .active(|s| s.opacity(0.7))
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .whitespace_nowrap()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// A list row's button: 24 pt.
pub fn small_button(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    prominent: Option<Hsla>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> AnyElement {
    let title = title.into();
    let (bg, hover, fg) = match prominent {
        Some(color) => (color.opacity(0.9), color, gpui::white()),
        None => (theme.control, theme.control_hover, theme.label),
    };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(title.clone())
        .flex_none()
        .h(px(24.))
        .px(px(11.))
        .flex()
        .items_center()
        .rounded_full()
        .bg(bg)
        .hover(move |s| s.bg(hover))
        .active(|s| s.opacity(0.7))
        .text_size(px(11.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .whitespace_nowrap()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .keyboard(action, theme)
        .child(title)
        .into_any_element()
}

/// A text button.
pub fn link(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> AnyElement {
    let label = label.into();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .flex_none()
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.accent)
        .whitespace_nowrap()
        .hover(|s| s.opacity(0.75))
        .active(|s| s.opacity(0.6))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .keyboard(action, theme)
        .child(label)
        .into_any_element()
}

/// A two-state setting the app owns: a 38 × 22 pt track with an 18 pt
/// knob, `color` while on. Space or Return flips it as a click does.
pub fn toggle(
    id: impl Into<ElementId>,
    label: &'static str,
    on: bool,
    color: Hsla,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .role(Role::Switch)
        .aria_label(label)
        .aria_toggled(if on { Toggled::True } else { Toggled::False })
        .flex_none()
        .w(px(38.))
        .h(px(22.))
        .p(px(2.))
        .rounded_full()
        .bg(if on { color } else { theme.control_hover })
        .active(|s| s.opacity(0.7))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .keyboard(action, theme)
        .child(
            div()
                .size(px(18.))
                .rounded_full()
                .bg(gpui::white())
                .shadow(vec![gpui::BoxShadow {
                    color: gpui::black().opacity(0.3),
                    offset: gpui::point(px(0.), px(1.)),
                    blur_radius: px(2.),
                    spread_radius: px(0.),
                    inset: false,
                }])
                .when(on, |d| d.ml(px(16.))),
        )
        .into_any_element()
}

/// Two or three choices in a pill, the chosen one filled: `id-<name>` for
/// each segment's element id. `red` names the choice filled red.
pub fn segmented<T: Copy + PartialEq + 'static, const N: usize>(
    id: &str,
    options: [(T, &str, &'static str); N],
    chosen: T,
    red: Option<T>,
    padding: f32,
    theme: &Theme,
    pick: impl Fn(T, &mut App) + Clone + 'static,
) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .p(px(2.))
        .gap(px(2.))
        .rounded_full()
        .bg(theme.card)
        .children(options.map(|(value, name, label)| {
            let pick = pick.clone();
            let chosen = chosen == value;
            let color = if red == Some(value) {
                theme.red
            } else {
                theme.accent
            };
            div()
                .id(ElementId::Name(format!("{id}-{name}").into()))
                .role(Role::Button)
                .aria_label(label)
                .h(px(24.))
                .px(px(padding))
                .flex()
                .items_center()
                .rounded_full()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .whitespace_nowrap()
                .when(chosen, |d| {
                    d.bg(color.opacity(0.9)).text_color(gpui::white())
                })
                .when(!chosen, |d| {
                    d.text_color(theme.label)
                        .hover(|s| s.bg(theme.control_hover))
                })
                .active(|s| s.opacity(0.7))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .keyboard(move |cx| pick(value, cx), theme)
                .child(label)
        }))
}

/// A green check and `label`: on, and nothing to do.
pub fn done(label: &'static str, theme: &Theme) -> AnyElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.green)
        .whitespace_nowrap()
        .child(
            svg()
                .path("icons/check.svg")
                .size(px(14.))
                .text_color(theme.green),
        )
        .child(label)
        .into_any_element()
}

/// What a row says while something runs, or a quiet count.
pub fn busy(label: impl Into<SharedString>, theme: &Theme) -> AnyElement {
    div()
        .flex_none()
        .text_size(px(12.))
        .text_color(theme.secondary)
        .whitespace_nowrap()
        .child(label.into())
        .into_any_element()
}

/// A state in words, in its color.
pub fn state(label: impl Into<SharedString>, color: Hsla) -> AnyElement {
    div()
        .flex_none()
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .whitespace_nowrap()
        .child(label.into())
        .into_any_element()
}

pub fn dot(size: f32, color: Hsla) -> gpui::Div {
    div().flex_none().size(px(size)).rounded_full().bg(color)
}

/// A row's title, for rows whose title is more than words.
pub fn title(text: impl Into<SharedString>) -> AnyElement {
    div()
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .line_height(px(21.))
        .child(text.into())
        .into_any_element()
}

/// One row of a section: a title, what it does, notes under it in their
/// colors, more under those, and its control on the right. A row with a
/// `nav` action is clicked whole and ends in an arrow.
pub struct Row {
    id: Option<ElementId>,
    lead: Option<AnyElement>,
    title: Option<AnyElement>,
    detail: Option<SharedString>,
    notes: Vec<(SharedString, Hsla)>,
    extra: Vec<AnyElement>,
    action: Option<AnyElement>,
    top: bool,
    nav: Option<Action>,
    flash: bool,
}

type Action = Rc<dyn Fn(&mut App)>;

pub fn row() -> Row {
    Row {
        id: None,
        lead: None,
        title: None,
        detail: None,
        notes: Vec::new(),
        extra: Vec::new(),
        action: None,
        top: false,
        nav: None,
        flash: false,
    }
}

impl Row {
    pub fn title(mut self, text: impl Into<SharedString>) -> Self {
        self.title = Some(title(text));
        self
    }
    pub fn title_el(mut self, el: AnyElement) -> Self {
        self.title = Some(el);
        self
    }
    pub fn detail(mut self, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        if !text.is_empty() {
            self.detail = Some(text);
        }
        self
    }
    pub fn note(mut self, text: impl Into<SharedString>, color: Hsla) -> Self {
        self.notes.push((text.into(), color));
        self
    }
    pub fn note_opt(self, note: Option<(String, Hsla)>) -> Self {
        match note {
            Some((text, color)) => self.note(text, color),
            None => self,
        }
    }
    pub fn extra(mut self, el: impl IntoElement) -> Self {
        self.extra.push(el.into_any_element());
        self
    }
    pub fn action(mut self, el: AnyElement) -> Self {
        self.action = Some(el);
        self
    }
    pub fn lead(mut self, el: impl IntoElement) -> Self {
        self.lead = Some(el.into_any_element());
        self
    }
    pub fn top(mut self) -> Self {
        self.top = true;
        self
    }
    /// The whole row clicks: to a pane, or to the row a fault belongs to.
    pub fn nav(mut self, id: impl Into<ElementId>, action: impl Fn(&mut App) + 'static) -> Self {
        self.id = Some(id.into());
        self.nav = Some(Rc::new(action));
        self
    }
    /// Highlighted: a click in Needs You brought the user here.
    pub fn flash(mut self, on: bool) -> Self {
        self.flash = on;
        self
    }

    pub fn render(self, theme: &Theme, chevron: bool) -> AnyElement {
        let col = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .children(self.title)
            .when_some(self.detail, |d, text| {
                d.child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(18.5))
                        .text_color(theme.secondary)
                        .child(text),
                )
            })
            .children(self.notes.into_iter().map(|(text, color)| {
                div()
                    .text_size(px(11.))
                    .line_height(px(18.))
                    .text_color(color)
                    .child(text)
            }))
            .children(self.extra);
        let body = div()
            .flex()
            .gap(px(12.))
            .px(px(14.))
            .py(px(10.))
            .rounded(px(12.))
            .when(self.top, |d| d.items_start())
            .when(!self.top, |d| d.items_center())
            .when(self.flash, |d| {
                d.bg(theme.accent.opacity(0.15))
                    .shadow(vec![inset_shadow(theme.accent, 1.5)])
            })
            .children(self.lead)
            .child(col)
            .children(self.action)
            .when(chevron && self.nav.is_some(), |d| {
                d.child(chevron_icon(theme))
            });
        match (self.id, self.nav) {
            (Some(id), Some(nav)) => {
                let hover = theme.label.opacity(0.035);
                body.id(id)
                    .role(Role::Button)
                    .hover(move |s| s.bg(hover))
                    .keyboard(move |cx| nav(cx), theme)
                    .into_any_element()
            }
            _ => body.into_any_element(),
        }
    }
}

pub fn chevron_icon(theme: &Theme) -> AnyElement {
    svg()
        .path("icons/chevron-right.svg")
        .flex_none()
        .size(px(12.))
        .text_color(theme.secondary)
        .into_any_element()
}

/// A section's style: its title's color and its card's tint and outline.
#[derive(Default)]
pub struct Frame {
    pub title_color: Option<Hsla>,
    pub tint: Option<(Hsla, f32, f32)>,
}

/// A titled group of rows, with an action at the title's right and a
/// line under it. An empty group draws nothing.
pub fn section(
    name: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    rows: Vec<AnyElement>,
    foot: Option<&'static str>,
    frame: Frame,
    theme: &Theme,
) -> Option<AnyElement> {
    if rows.is_empty() {
        return None;
    }
    let card = div()
        .rounded(px(12.))
        .bg(theme.control)
        .flex()
        .flex_col()
        .when_some(frame.tint, |d, (color, bg, border)| {
            d.bg(color.opacity(bg))
                .shadow(vec![inset_shadow(color.opacity(border), 1.)])
        })
        .children(rows.into_iter().enumerate().map(|(i, row)| {
            div()
                .when(i > 0, |d| d.border_t_1().border_color(theme.hairline))
                .child(row)
        }));
    Some(
        div()
            .mt(px(18.))
            .flex()
            .flex_col()
            .child(
                div()
                    .px(px(4.))
                    .pb(px(5.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(frame.title_color.unwrap_or(theme.secondary))
                            .child(name.into()),
                    )
                    .children(trailing),
            )
            .child(card)
            .when_some(foot, |d, foot| {
                d.child(
                    div()
                        .px(px(4.))
                        .pt(px(6.))
                        .text_size(px(11.))
                        .text_color(theme.secondary)
                        .child(foot),
                )
            })
            .into_any_element(),
    )
}

/// A pane's title, with an action at its right.
pub fn pane_header(name: impl Into<SharedString>, trailing: Option<AnyElement>) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .min_h(px(28.))
        .child(
            div()
                .flex_1()
                .text_size(px(17.))
                .font_weight(FontWeight::BOLD)
                .child(name.into()),
        )
        .children(trailing)
        .into_any_element()
}

/// The line under a pane's title.
pub fn pane_status(text: impl Into<SharedString>, theme: &Theme) -> AnyElement {
    div()
        .mt(px(2.))
        .text_size(px(12.))
        .line_height(px(19.5))
        .text_color(theme.secondary)
        .child(text.into())
        .into_any_element()
}

/// An inline confirmation under the row that asked: what turning it on
/// allows and how it ends, Cancel, and the verb in `color`.
#[allow(clippy::too_many_arguments)]
pub fn confirm_box(
    id: &'static str,
    color: Hsla,
    question: &'static str,
    body: impl Into<SharedString>,
    verb: &'static str,
    inset: bool,
    theme: &Theme,
    cancel: impl Fn(&mut App) + 'static,
    go: impl Fn(&mut App) + 'static,
) -> AnyElement {
    div()
        .when(inset, |d| d.mx(px(14.)).mb(px(12.)))
        .when(!inset, |d| d.mt(px(4.)))
        .p(px(12.))
        .rounded(px(10.))
        .bg(color.opacity(0.08))
        .shadow(vec![inset_shadow(color.opacity(0.25), 1.)])
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(title(question))
        .child(
            div()
                .text_size(px(11.5))
                .line_height(px(18.5))
                .text_color(theme.secondary)
                .child(body.into()),
        )
        .child(
            div()
                .mt(px(6.))
                .flex()
                .justify_end()
                .gap(px(8.))
                .child(key_button(
                    SharedString::from(format!("{id}-cancel")),
                    t("Cancel", "取消"),
                    None,
                    theme,
                    cancel,
                ))
                .child(key_button(
                    SharedString::from(format!("{id}-confirm")),
                    verb,
                    Some(color),
                    theme,
                    go,
                )),
        )
        .into_any_element()
}
