//! Pill buttons: the card family's, and Settings' keyboard-reachable ones.

use super::{BUTTONS, Tone};
use crate::ui::theme::Theme;
use gpui::{
    AnyElement, App, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, Role, SharedString, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder, px, svg,
};
use std::rc::Rc;

/// A button the keyboard reaches: Tab stops on it, Return or Space
/// presses it, and a ring shows it has the keyboard.
pub(crate) trait Keyboard: StatefulInteractiveElement + Styled + Sized {
    fn keyboard(self, action: impl Fn(&mut App) + 'static, theme: &Theme) -> Self {
        let action = Rc::new(action);
        let press = action.clone();
        let ring = theme.accent;
        self.tab_index(0)
            // A ring outside the control, so the layout doesn't move.
            .focus_visible(move |s| s.shadow(vec![super::elevation::focus_ring(ring)]))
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

/// A pill's resting color, its hover and its text.
#[derive(Clone, Copy)]
struct Fill {
    bg: Hsla,
    hover: Hsla,
    fg: Hsla,
}

impl Fill {
    fn plain(theme: &Theme) -> Self {
        Self {
            bg: theme.control,
            hover: theme.control_hover,
            fg: theme.label,
        }
    }

    /// White on `color`.
    fn solid(color: Hsla) -> Self {
        Self {
            bg: color.opacity(0.9),
            hover: color,
            fg: gpui::white(),
        }
    }

    fn prominent(prominent: Option<Hsla>, theme: &Theme) -> Self {
        prominent.map_or_else(|| Self::plain(theme), Self::solid)
    }

    fn of(tone: Tone, theme: &Theme) -> Self {
        match tone {
            Tone::Orange => Self::solid(theme.orange),
            Tone::Plain => Self::plain(theme),
            Tone::Stop => Self {
                bg: theme.red.opacity(0.12),
                hover: theme.red.opacity(0.2),
                fg: theme.red,
            },
            Tone::Accent => Self::solid(theme.accent),
        }
    }
}

/// The three sizes of pill.
#[derive(Clone, Copy)]
enum Size {
    /// A card's: 30 pt, with an optional mark (path, size) before the title.
    Card(Option<(&'static str, f32)>),
    /// A Settings button's: 28 pt.
    Compact,
    /// A list row's button: 24 pt.
    Small,
}

fn pill(
    id: impl Into<ElementId>,
    title: SharedString,
    size: Size,
    fill: Fill,
) -> gpui::Stateful<gpui::Div> {
    let height = match size {
        Size::Card(_) => BUTTONS,
        Size::Compact => 28.,
        Size::Small => 24.,
    };
    let text = match size {
        Size::Card(_) => 13.,
        Size::Compact => 12.,
        Size::Small => 11.5,
    };
    let pill = div()
        .id(id)
        .role(Role::Button)
        .aria_label(title.clone())
        .h(px(height))
        .flex()
        .items_center()
        .rounded(super::control_radius(height))
        .bg(fill.bg)
        .hover(move |s| s.bg(fill.hover))
        .active(|s| s.opacity(0.7))
        .text_size(px(text))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fill.fg)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    match size {
        Size::Card(mark) => pill
            .relative()
            .justify_center()
            .gap(px(5.))
            .when_some(mark, |d, (path, size)| {
                d.child(
                    svg()
                        .path(path)
                        .flex_none()
                        .size(px(size))
                        .text_color(fill.fg),
                )
            })
            .child(div().whitespace_nowrap().child(title)),
        Size::Compact => pill
            .flex_none()
            .px(px(14.))
            .whitespace_nowrap()
            .child(title),
        Size::Small => pill
            .flex_none()
            .px(px(11.))
            .whitespace_nowrap()
            .child(title),
    }
}

/// A card's pill button, with the mark its tone carries.
pub(crate) fn button(
    id: &'static str,
    title: impl Into<SharedString>,
    tone: Tone,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let mark = match tone {
        Tone::Orange => Some(("icons/hand.svg", 13.)),
        Tone::Stop => Some(("icons/stop.svg", 10.)),
        Tone::Plain | Tone::Accent => None,
    };
    pill(id, title.into(), Size::Card(mark), Fill::of(tone, theme))
}

/// A Settings pill button for the mouse: plain, or filled with `prominent`.
pub(crate) fn click_button(
    id: &'static str,
    title: SharedString,
    prominent: Option<Hsla>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    pill(id, title, Size::Compact, Fill::prominent(prominent, theme))
        .on_click(move |_, _, cx| action(cx))
}

/// A Settings button: 28 pt, filled with `prominent` (blue for the next
/// step, orange for a fix, red for a dangerous confirmation), and the
/// keyboard reaches it.
pub(crate) fn key_button(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    prominent: Option<Hsla>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    pill(
        id,
        title.into(),
        Size::Compact,
        Fill::prominent(prominent, theme),
    )
    .keyboard(action, theme)
}

/// A compact list-row button: 24 pt, keyboard-reachable.
pub(crate) fn small_key_button(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    prominent: Option<Hsla>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    pill(
        id,
        title.into(),
        Size::Small,
        Fill::prominent(prominent, theme),
    )
    .keyboard(action, theme)
}

/// As `key_button`, greyed out and inert while `enabled` is false.
pub(crate) fn key_button_if(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    prominent: Option<Hsla>,
    enabled: bool,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> AnyElement {
    if enabled {
        key_button(id, title, prominent, theme, action).into_any_element()
    } else {
        pill(id, title.into(), Size::Compact, Fill::plain(theme))
            .opacity(0.4)
            .into_any_element()
    }
}
