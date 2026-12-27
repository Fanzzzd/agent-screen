//! The Help Card's answer rows: Reply, Give a Window and Later, and the reply field.

use super::HelpCard;
use super::body::buttons;
use crate::i18n::t;
use crate::model::DisplayId;
use crate::ui::kit::{BUTTONS, ButtonSize, Tone, card_button, painted, painted_button};
use crate::ui::reply_field::ReplyField;
use crate::ui::shell::{Shell, tell};
use crate::ui::theme::Theme;
use agent_screen_model::request::REPLY_CHARS;
use gpui::{
    Entity, IntoElement, ParentElement, StatefulInteractiveElement, Styled, WeakEntity, div,
    prelude::FluentBuilder, px,
};

/// The second row of a Help Request's answers: Reply, optional Give a Window,
/// Later.
pub(super) fn answer_row(
    card: WeakEntity<HelpCard>,
    give: WeakEntity<Shell>,
    later: WeakEntity<Shell>,
    id: DisplayId,
    give_window: bool,
    theme: &Theme,
) -> gpui::AnyElement {
    buttons()
        .child(
            card_button("help-reply", t("Reply", "回复"), Tone::Plain, theme)
                .flex_1()
                .on_click(move |_, window, cx| {
                    card.update(cx, |card, cx| card.open_reply(id, None, true, window, cx))
                        .ok();
                }),
        )
        .when(give_window, |row| {
            row.child(
                card_button(
                    "help-give",
                    t("Give a Window", "交给它一个窗口"),
                    Tone::Plain,
                    theme,
                )
                .flex_1()
                .on_click(move |_, _, cx| {
                    let button = painted_button("help-give");
                    tell(&give, cx, move |shell, cx| shell.card_give(id, button, cx));
                }),
            )
        })
        .child(
            card_button("help-later", t("Later", "稍后"), Tone::Plain, theme)
                .px(px(16.))
                .on_click(move |_, _, cx| {
                    tell(&later, cx, move |shell, cx| shell.card_later(id, cx));
                }),
        )
        .into_any_element()
}

/// Reply's row: the field, Send and Cancel. Return sends, Escape cancels.
/// `over`: the reply's length, once it passes the limit.
pub(super) fn reply_row(
    field: Entity<ReplyField>,
    card: WeakEntity<HelpCard>,
    over: Option<usize>,
    theme: &Theme,
) -> gpui::AnyElement {
    let (send, cancel) = (card.clone(), card);
    let typed = field.clone();
    buttons()
        .child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .h(px(BUTTONS))
                .flex()
                .items_center()
                .px(px(12.))
                .rounded(px(ButtonSize::Regular.radius()))
                .bg(theme.control)
                .border_1()
                .border_color(theme.accent.opacity(0.6))
                .text_size(px(13.))
                .text_color(theme.label)
                .child(field)
                .when_some(over, |d, n| {
                    d.child(
                        div()
                            .flex_none()
                            .pl(px(6.))
                            .text_size(px(11.))
                            .text_color(theme.orange)
                            .child(format!("{n}/{REPLY_CHARS}")),
                    )
                })
                .child(painted("reply-field")),
        )
        .child(
            card_button("reply-send", t("Send", "发送"), Tone::Plain, theme)
                .px(px(14.))
                .on_click(move |_, window, cx| {
                    let text = typed.read(cx).content.clone();
                    send.update(cx, |card, cx| card.send(text, window, cx)).ok();
                }),
        )
        .child(
            card_button("reply-cancel", t("Cancel", "取消"), Tone::Plain, theme)
                .px(px(14.))
                .on_click(move |_, window, cx| {
                    cancel
                        .update(cx, |card, cx| card.close_reply(window, cx))
                        .ok();
                }),
        )
        .into_any_element()
}
