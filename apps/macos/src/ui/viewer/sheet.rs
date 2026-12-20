//! The Dismissal sheet laid over a display's picture.

use super::{INSET, SCREEN_RADIUS, Sheet, Viewer};
use crate::dismissal::Item;
use crate::i18n::t;
use crate::model::Fate;
use crate::ui::kit::control_radius;
use crate::ui::shell::tell;
use crate::ui::theme::Theme;
use gpui::{
    App, Context, Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement,
    Role, SharedString, StatefulInteractiveElement, Styled, Window, div, point,
    prelude::FluentBuilder, px,
};

impl Viewer {
    pub(super) fn sheet_view(
        &self,
        sheet: &Sheet,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let closes_window = sheet.items.iter().any(|i| i.fate == Fate::Close);
        let confirm_color = if closes_window || sheet.live {
            theme.red
        } else {
            theme.accent
        };
        let lines = sheet_lines(sheet, theme);
        let rows: Vec<_> = sheet
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| sheet_row(index, item, theme, cx))
            .collect();

        let cancel_shell = self.shell.clone();
        let confirm = cx.listener(|viewer: &mut Self, _, _, cx| viewer.answer(true, cx));
        let cancel = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            tell(&cancel_shell, cx, |shell, cx| {
                shell.answer_dismiss(None, cx);
            });
        };
        div()
            .id("sheet")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|viewer: &mut Self, e: &KeyDownEvent, _, cx| {
                // Return alone could close windows by accident; ⌘Return confirms.
                match e.keystroke.key.as_str() {
                    "escape" => viewer.answer(false, cx),
                    "enter" if e.keystroke.modifiers.platform => viewer.answer(true, cx),
                    _ => {}
                }
            }))
            .absolute()
            .top_0()
            .bottom(px(INSET))
            .left(px(INSET))
            .right(px(INSET))
            .rounded(px(SCREEN_RADIUS))
            .bg(theme.scrim)
            .flex()
            .items_center()
            .justify_center()
            // Clicks and scrolls stay here instead of reaching the display.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(px(420.))
                    .max_h_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .px(px(20.))
                    .pt(px(18.))
                    .pb(px(16.))
                    .rounded(px(16.))
                    .bg(theme.sheet)
                    .border_1()
                    .border_color(theme.card_border)
                    .children(lines)
                    .when(!rows.is_empty(), |d| {
                        d.child(
                            div()
                                .id("rows")
                                .mt(px(8.))
                                .max_h(px(300.))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap(px(10.))
                                .children(rows),
                        )
                    })
                    .child(
                        div()
                            .mt(px(12.))
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                sheet_button("cancel", t("Cancel", "取消"), "esc", None, theme)
                                    .on_click(cancel),
                            )
                            .child(
                                sheet_button(
                                    "confirm",
                                    t("Close Display", "关闭显示器"),
                                    "⌘↩",
                                    Some(confirm_color),
                                    theme,
                                )
                                .on_click(confirm),
                            ),
                    ),
            )
    }

    /// Answer the open sheet: the adjusted plan, or a cancel.
    pub(crate) fn answer(&mut self, confirmed: bool, cx: &mut Context<Self>) {
        let Some(sheet) = self.sheet.as_ref() else {
            return;
        };
        let items = confirmed.then(|| sheet.items.clone());
        tell(&self.shell, cx, move |shell, cx| {
            shell.answer_dismiss(items, cx);
        });
    }
}

/// The sheet's title and the notes under it.
fn sheet_lines(sheet: &Sheet, theme: &Theme) -> Vec<gpui::AnyElement> {
    let mut lines = vec![
        div()
            .text_size(px(15.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(theme.label)
            .child(tf!("Close “{}”?", "关闭“{}”？", sheet.label))
            .into_any_element(),
    ];
    if sheet.live {
        lines.push(note(
            tf!(
                "{} is still using this display and can’t go on once it closes.",
                "{} 仍在使用这块显示器，关闭后它将无法继续操作。",
                sheet.agent
            ),
            theme.orange,
        ));
    }
    let explain = if sheet.items.is_empty() {
        t(
            "There are no windows on this display.",
            "此显示器上没有窗口。",
        )
    } else {
        t("Choose where these windows go.", "选择这些窗口的去向。")
    };
    lines.push(note(explain.into(), theme.secondary));
    lines
}

/// One window on the closing display and where it goes.
fn sheet_row(index: usize, item: &Item, theme: &Theme, cx: &mut Context<Viewer>) -> gpui::Div {
    let fate = if item.locked {
        // The user's own window always comes back.
        div()
            .text_size(px(12.))
            .text_color(theme.secondary)
            .child(t("Goes back where it was", "放回原位置"))
            .into_any_element()
    } else {
        segmented(index, item.fate, item.name(), theme, cx).into_any_element()
    };
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.label)
                        .truncate()
                        .child(item.name()),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme.secondary)
                        .child(item.reason.clone()),
                ),
        )
        .child(div().flex_none().child(fate))
}

pub(super) fn note(text: String, color: Hsla) -> gpui::AnyElement {
    div()
        .text_size(px(12.))
        .text_color(color)
        .child(text)
        .into_any_element()
}

pub(super) fn sheet_button(
    id: &'static str,
    title: &'static str,
    shortcut: &'static str,
    color: Option<Hsla>,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let (bg, hover, fg) = match color {
        Some(c) => (c.opacity(0.88), c, gpui::white()),
        None => (theme.control, theme.control_hover, theme.label),
    };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(title)
        .h(px(28.))
        .px(px(14.))
        .flex()
        .items_center()
        .rounded(control_radius(28.))
        .bg(bg)
        .hover(move |s| s.bg(hover))
        .active(|s| s.opacity(0.7))
        .text_size(px(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(fg)
        .gap(px(6.))
        .child(title)
        .child(div().text_size(px(10.5)).opacity(0.6).child(shortcut))
}

/// 取回 | 关闭窗口 for one window.
/// A radio group for `VoiceOver`, named for its window, so each choice
/// reads as "“Report.pdf”: Take Back" and says whether it is set.
pub(super) fn segmented(
    index: usize,
    fate: Fate,
    window: String,
    theme: &Theme,
    cx: &mut Context<Viewer>,
) -> impl IntoElement {
    let name = window.clone();
    let segment = move |label: &'static str, value: Fate, cx: &mut Context<Viewer>| {
        let selected = fate == value;
        div()
            .id(gpui::ElementId::Name(
                format!("fate-{index}-{label}").into(),
            ))
            .role(Role::RadioButton)
            .aria_label(tf!("“{name}”: {label}", "“{name}”：{label}"))
            .aria_toggled(if selected {
                gpui::Toggled::True
            } else {
                gpui::Toggled::False
            })
            .px(px(9.))
            .h(px(22.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .text_size(px(11.5))
            .text_color(if selected {
                theme.label
            } else {
                theme.secondary
            })
            .when(selected, |d| {
                d.bg(theme.segment)
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .shadow(vec![gpui::BoxShadow {
                        color: gpui::black().opacity(0.12),
                        offset: point(px(0.), px(1.)),
                        blur_radius: px(2.),
                        spread_radius: px(0.),
                        inset: false,
                    }])
            })
            .when(!selected, |d| d.hover(|s| s.bg(theme.control_hover)))
            .on_click(cx.listener(move |viewer: &mut Viewer, _, _, cx| {
                if let Some(item) = viewer.sheet.as_mut().and_then(|s| s.items.get_mut(index)) {
                    item.fate = value;
                    cx.notify();
                }
            }))
            .child(label)
    };
    div()
        .id(gpui::ElementId::Name(format!("fate-{index}").into()))
        .role(Role::RadioGroup)
        .aria_label(SharedString::from(window))
        .flex()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(8.))
        .bg(theme.control)
        .child(segment(t("Take Back", "取回"), Fate::GiveBack, cx))
        .child(segment(t("Close Window", "关闭窗口"), Fate::Close, cx))
}
