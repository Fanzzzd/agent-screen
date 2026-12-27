//! Shared accessible buttons, keyboard focus rings, and semantic fills.

use crate::elevation;
use crate::metrics::ButtonSize;
use crate::theme::Theme;
use gpui::{
    AnyElement, App, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, Role, SharedString, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder, px, svg,
};
use std::rc::Rc;

/// How a button stands out across cards, Viewer toolbars, and Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Amber fill with dark ink: step-in or review actions.
    Orange,
    /// Neutral resting surface matching the surrounding card.
    Plain,
    /// Restrained red tint with red text and stop mark: ending a display or grant.
    Stop,
    /// Accent fill with white text: primary action.
    Accent,
    /// Green fill with white text: affirmative approval / allow action.
    Green,
    /// Solid red fill with white text: destructive confirmation (e.g. YOLO).
    Danger,
}

/// A button the keyboard reaches: Tab stops on it, Return or Space
/// presses it, and an outside ring shows it has keyboard focus.
pub trait Keyboard: StatefulInteractiveElement + Styled + Sized {
    /// Add the Tab stop and a focus ring inside the edge, which stays a ring under a
    /// see-through fill. `on_click` handles Return and Space.
    #[must_use]
    fn focusable_button(self, theme: &Theme) -> Self {
        let ring = theme.accent;
        self.tab_index(0).focus_visible(move |s| {
            s.shadow(vec![elevation::inset_ring(ring, elevation::FOCUS_RING)])
        })
    }

    #[must_use]
    fn keyboard(self, action: impl Fn(&mut App) + 'static, theme: &Theme) -> Self {
        let action = Rc::new(action);
        let press = action.clone();
        let ring = theme.accent;
        self.tab_index(0)
            .focus_visible(move |s| s.shadow(vec![elevation::focus_ring(ring)]))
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

/// A button's resting fill, hover fill, and high-contrast foreground color.
#[derive(Clone, Copy, Debug)]
pub struct Fill {
    pub bg: Hsla,
    pub hover: Hsla,
    pub fg: Hsla,
}

impl Fill {
    #[must_use]
    pub fn plain(theme: &Theme) -> Self {
        Self {
            bg: theme.control,
            hover: theme.control_hover,
            fg: theme.label,
        }
    }

    #[must_use]
    pub fn solid(color: Hsla, theme: &Theme) -> Self {
        Self {
            bg: color.opacity(0.9),
            hover: color,
            fg: if color == theme.orange {
                Theme::on_orange()
            } else {
                Theme::on_solid()
            },
        }
    }

    #[must_use]
    pub fn prominent(prominent: Option<Hsla>, theme: &Theme) -> Self {
        prominent.map_or_else(|| Self::plain(theme), |color| Self::solid(color, theme))
    }

    #[must_use]
    pub fn of(tone: Tone, theme: &Theme) -> Self {
        match tone {
            Tone::Orange => Self::solid(theme.orange, theme),
            Tone::Plain => Self::plain(theme),
            Tone::Stop => Self {
                bg: theme.red.opacity(0.12),
                hover: theme.red.opacity(0.2),
                fg: theme.red,
            },
            Tone::Accent => Self::solid(theme.accent, theme),
            Tone::Green => Self::solid(theme.green, theme),
            Tone::Danger => Self::solid(theme.red, theme),
        }
    }
}

fn action_button(
    id: impl Into<ElementId>,
    title: SharedString,
    size: ButtonSize,
    mark: Option<(&'static str, f32)>,
    fill: Fill,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(title.clone())
        .map(|d| size.style(d))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(5.))
        .bg(fill.bg)
        .hover(move |s| s.bg(fill.hover))
        .active(|s| s.opacity(0.7))
        .when(mark.is_some(), |d| d.font_weight(FontWeight::MEDIUM))
        .text_color(fill.fg)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when_some(mark, |d, (path, icon_size)| {
            d.child(
                svg()
                    .path(path)
                    .flex_none()
                    .size(px(icon_size))
                    .text_color(fill.fg),
            )
        })
        .child(div().whitespace_nowrap().child(title))
}

/// A card's button, with the mark its tone carries.
#[must_use]
pub fn button(
    id: &'static str,
    title: impl Into<SharedString>,
    tone: Tone,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let mark = match tone {
        Tone::Orange => Some(("icons/hand.svg", 13.)),
        Tone::Stop => Some(("icons/stop.svg", 10.)),
        Tone::Plain | Tone::Accent | Tone::Green | Tone::Danger => None,
    };
    action_button(
        id,
        title.into(),
        ButtonSize::Large,
        mark,
        Fill::of(tone, theme),
    )
    .relative()
    .px(px(0.))
}

/// A toolbar or shell button with explicit size, optional SVG icon, and semantic tone.
#[must_use]
pub fn icon_button(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    icon: Option<&'static str>,
    tone: Tone,
    size: ButtonSize,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let icon_size = match size {
        ButtonSize::Small => 11.,
        ButtonSize::Regular => 12.,
        ButtonSize::Large => 13.,
    };
    action_button(
        id,
        title.into(),
        size,
        icon.map(|path| (path, icon_size)),
        Fill::of(tone, theme),
    )
    .flex_none()
}

/// A Settings button for the mouse: plain, or filled with `prominent`.
pub fn click_button(
    id: &'static str,
    title: SharedString,
    prominent: Option<Hsla>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    action_button(
        id,
        title,
        ButtonSize::Large,
        None,
        Fill::prominent(prominent, theme),
    )
    .flex_none()
    .on_click(move |_, _, cx| action(cx))
}

/// A Settings button: 28 pt, filled with `prominent`, keyboard-reachable.
#[must_use]
pub fn key_button(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    prominent: Option<Hsla>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    action_button(
        id,
        title.into(),
        ButtonSize::Large,
        None,
        Fill::prominent(prominent, theme),
    )
    .flex_none()
    .keyboard(action, theme)
}

/// A compact list-row button: 24 pt, keyboard-reachable.
#[must_use]
pub fn small_key_button(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    prominent: Option<Hsla>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    action_button(
        id,
        title.into(),
        ButtonSize::Regular,
        None,
        Fill::prominent(prominent, theme),
    )
    .flex_none()
    .keyboard(action, theme)
}

/// As [`key_button`], greyed out and inert while `enabled` is false.
#[must_use]
pub fn key_button_if(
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
        action_button(
            id,
            title.into(),
            ButtonSize::Large,
            None,
            Fill::plain(theme),
        )
        .flex_none()
        .opacity(0.4)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::palette;

    #[test]
    fn solid_orange_uses_dark_ink_and_accent_uses_white() {
        for dark in [false, true] {
            let t = palette(dark);
            assert_eq!(Fill::of(Tone::Orange, &t).fg, Theme::on_orange());
            assert_eq!(Fill::of(Tone::Accent, &t).fg, Theme::on_solid());
            assert_eq!(Fill::of(Tone::Green, &t).fg, Theme::on_solid());
            assert_eq!(Fill::of(Tone::Danger, &t).fg, Theme::on_solid());
            assert_eq!(Fill::of(Tone::Plain, &t).fg, t.label);
            assert_eq!(Fill::of(Tone::Stop, &t).fg, t.red);
        }
    }
}
