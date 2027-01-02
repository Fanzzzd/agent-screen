//! Shared Agent Display Viewer. Platforms supply the frame, extra controls and native actions.
use crate::{ButtonSize, Fill, Keyboard as _, Theme};
use gpui::{
    AnyElement, App, Div, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement, Role,
    SharedString, Stateful, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
    svg,
};

pub const HEADER: f32 = 52.;
pub const INSET: f32 = 8.;
pub const RADIUS: f32 = 22.;
pub const SCREEN_RADIUS: f32 = RADIUS - INSET - 1.;
pub type Translate = fn(&'static str, &'static str) -> &'static str;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Manual,
    Agent,
    Help,
    Takeover,
    Review,
    ReadOnly,
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    TakeOver,
    Pause,
    Resume,
    Review,
    Close,
    Collapse,
}

impl Mode {
    #[must_use]
    pub const fn primary(self) -> Option<Action> {
        match self {
            Self::Manual => None,
            Self::Agent | Self::Help => Some(Action::TakeOver),
            Self::Takeover | Self::Paused => Some(Action::Resume),
            Self::ReadOnly => Some(Action::Pause),
            Self::Review => Some(Action::Review),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    Floating,
    Window,
}

pub struct Header<'a> {
    pub frame: Frame,
    pub label: &'a str,
    pub agent: &'a str,
    pub mode: Mode,
    pub status: AnyElement,
    pub badge: Option<AnyElement>,
    pub t: Translate,
}

pub fn draggable(area: Div) -> Div {
    area.window_control_area(gpui::WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, |event, window, _| {
            if matches!(
                window.window_decorations(),
                gpui::Decorations::Client { .. }
            ) {
                if event.click_count == 2 {
                    window.zoom_window();
                } else {
                    window.start_window_move();
                }
            }
        })
}

/// Native controls (e.g. window handover) occupy the slot after the primary action. A `Floating`
/// header has no Close of its own: its host puts one there while no tile offers it.
pub fn header(
    parts: Header<'_>,
    theme: &Theme,
    before: impl FnOnce(Stateful<Div>) -> Stateful<Div>,
    extra: Option<AnyElement>,
    dispatch: impl Fn(Action, &mut gpui::Window, &mut App) + 'static,
) -> Stateful<Div> {
    let Header {
        frame,
        label,
        agent,
        mode,
        status,
        badge,
        t,
    } = parts;
    let header = div()
        .id("header")
        .h(px(HEADER))
        .flex_none()
        .flex()
        .items_center()
        .pl(px(16.))
        .pr(px(12.))
        .gap(px(8.))
        .child(
            div()
                .flex_1()
                .min_w(px(120.))
                .when(frame == Frame::Window, |d| {
                    draggable(d.h(px(HEADER - 8.)).justify_center())
                })
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(13.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.label)
                                .truncate()
                                .child(label.to_string()),
                        )
                        .children(badge),
                )
                .child(status),
        );
    let mut header = before(header);
    let dispatch = std::rc::Rc::new(dispatch);
    if let Some(action) = mode.primary() {
        let (title, icon, color) = match mode {
            Mode::Help => (
                t("Take Over", "接手操作").to_owned(),
                Some("icons/hand.svg"),
                Some(theme.orange),
            ),
            Mode::Takeover | Mode::Paused => (
                t("Let {} Continue", "让 {} 继续").replace("{}", agent),
                Some("icons/play.svg"),
                Some(theme.accent),
            ),
            Mode::Review => (
                t("Review Windows…", "查看窗口…").to_owned(),
                None,
                Some(theme.accent),
            ),
            Mode::ReadOnly => (t("Pause Input", "暂停输入").to_owned(), None, None),
            Mode::Agent | Mode::Manual => (t("Take Over", "接手操作").to_owned(), None, None),
        };
        let primary = dispatch.clone();
        header = header.child(
            capsule("primary", title, icon, color, theme)
                .when(frame == Frame::Window, |b| b.focusable_button(theme))
                .on_click(move |_, window, cx| primary(action, window, cx)),
        );
    }
    let close = dispatch.clone();
    header
        .children(extra)
        .when(frame == Frame::Window, |header| {
            header.child(
                circle(
                    "close-display",
                    "icons/close.svg",
                    t("Close Display…", "关闭显示器…"),
                    theme,
                )
                .focusable_button(theme)
                .on_click(move |_, window, cx| close(Action::Close, window, cx)),
            )
        })
        .child(
            circle(
                "collapse",
                "icons/chevron-up.svg",
                t("Collapse Viewer", "收起 Viewer"),
                theme,
            )
            .when(frame == Frame::Window, |b| b.focusable_button(theme))
            .on_click(move |_, window, cx| dispatch(Action::Collapse, window, cx)),
        )
}

pub fn page(
    frame: Frame,
    label: String,
    theme: &Theme,
    header: impl IntoElement,
    details: impl IntoIterator<Item = AnyElement>,
    screen: impl IntoElement,
) -> Stateful<Div> {
    div()
        .id("viewer")
        .role(Role::Group)
        .aria_label(SharedString::from(label))
        .size_full()
        .flex()
        .flex_col()
        .bg(theme.card)
        .when(frame == Frame::Floating, |d| {
            d.border_1()
                .border_color(theme.card_border)
                .rounded(px(RADIUS))
        })
        .child(header)
        .children(details)
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .px(px(INSET))
                .pb(px(INSET))
                .child(screen),
        )
}

pub fn screen(theme: &Theme, t: Translate) -> Stateful<Div> {
    div()
        .id("screen")
        .role(Role::Image)
        .aria_label(t("Display picture", "显示器画面"))
        .relative()
        .size_full()
        .rounded(px(SCREEN_RADIUS))
        .overflow_hidden()
        .bg(theme.screen_empty)
}

/// A capsule button. `prominent` fills it with that color.
pub fn button(
    id: &'static str,
    title: String,
    icon: Option<&'static str>,
    prominent: Option<Hsla>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    capsule(id, title, icon, prominent, theme).on_click(move |_, _, cx| action(cx))
}

fn capsule(
    id: &'static str,
    title: String,
    icon: Option<&'static str>,
    prominent: Option<Hsla>,
    theme: &Theme,
) -> Stateful<Div> {
    let Fill { bg, hover, fg } = Fill::prominent(prominent, theme);
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(SharedString::from(title.clone()))
        .flex_none()
        // A long agent name truncates instead of squeezing the title.
        .max_w(px(220.))
        .map(|d| ButtonSize::Large.style(d))
        .flex()
        .items_center()
        .gap(px(5.))
        .bg(bg)
        .hover(move |s| s.bg(hover))
        .active(|s| s.opacity(0.7))
        .when(icon.is_some(), |d| d.font_weight(gpui::FontWeight::MEDIUM))
        .text_color(fg)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when_some(icon, |d, path| {
            d.child(svg().path(path).flex_none().size(px(13.)).text_color(fg))
        })
        .child(div().min_w_0().truncate().child(title))
}

pub fn icon_button(
    id: &'static str,
    icon: &'static str,
    hint: &'static str,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    circle(id, icon, hint, theme)
        .focusable_button(theme)
        .on_click(move |_, _, cx| action(cx))
}

pub fn circle(
    id: &'static str,
    icon: &'static str,
    hint: &'static str,
    theme: &Theme,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(hint)
        .tooltip(move |_, cx| crate::hint(hint, cx))
        .tooltip_show_delay(crate::HINT_DELAY)
        .flex_none()
        .size(px(ButtonSize::Large.height()))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme.control)
        .hover(|s| s.bg(theme.control_hover))
        .active(|s| s.opacity(0.7))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(svg().path(icon).size(px(14.)).text_color(theme.label))
}

#[cfg(test)]
mod tests {
    use super::{Action, Mode};
    #[test]
    fn primary_matches_input_capability() {
        assert_eq!(Mode::ReadOnly.primary(), Some(Action::Pause));
        assert_eq!(Mode::Agent.primary(), Some(Action::TakeOver));
        assert_eq!(Mode::Help.primary(), Some(Action::TakeOver));
        for mode in [Mode::Paused, Mode::Takeover] {
            assert_eq!(mode.primary(), Some(Action::Resume));
        }
        assert_eq!(Mode::Manual.primary(), None);
        assert_eq!(Mode::Review.primary(), Some(Action::Review));
    }
}
