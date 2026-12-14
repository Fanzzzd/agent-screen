//! The Update card: drops from the menu bar icon, in the Help Card's
//! family, once per version when an update is downloaded (ADR 0012). It
//! names the version, with Restart to Update and Later. Restart to Update
//! installs at once, or, while agents use displays, says in one line what
//! restarting ends and asks again. It waits while the Help Card, the
//! Resumed card, the Bug Report Card or Peek shows.

use crate::i18n::t;
use crate::ui::kit::{
    self, BUTTONS, GAP, PADDING, RADIUS, REASON, TITLE, Tone, card_button, reason_text, title_row,
};
use crate::ui::shell::{Shell, tell};
use crate::ui::theme;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Render, Role, SharedString,
    StatefulInteractiveElement, Styled, WeakEntity, Window, div, px,
};

/// The card's height: fixed, so the panel can be placed before it paints.
pub(crate) fn height() -> f32 {
    PADDING * 2. + TITLE + REASON + BUTTONS + GAP * 2.
}

/// What the card shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shown {
    pub version: String,
    /// Restart to Update was pressed while agents use this many displays.
    pub warn: Option<usize>,
}

pub(crate) struct UpdateCard {
    shell: WeakEntity<Shell>,
    pub shown: Option<Shown>,
}

impl UpdateCard {
    pub(crate) fn new(shell: WeakEntity<Shell>) -> Self {
        Self { shell, shown: None }
    }
}

/// The one line Restart to Update shows while agents use `n` displays.
pub(crate) fn warning(n: usize) -> String {
    if n == 1 {
        t(
            "Restarting ends the display an agent is using.",
            "重启会结束 agent 正在使用的显示器。",
        )
        .to_string()
    } else {
        tf!(
            "Restarting ends {n} displays agents are using.",
            "重启会结束 agent 正在使用的 {n} 块显示器。"
        )
    }
}

impl Render for UpdateCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // One outline, the card's border, and one shadow, the card's own
        // (`native::own_shadow`).
        theme::shadowed(kit::Panel::Floating, RADIUS, self.card(window, cx))
    }
}

impl UpdateCard {
    fn card(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::theme(window);
        let zh = kit::zh();
        let Some(shown) = self.shown.clone() else {
            return div().id("update-card");
        };
        let (restart, later) = (self.shell.clone(), self.shell.clone());
        let version = shown.version.clone();
        let title = tf!(
            "Agent Screen {version} is ready.",
            "Agent Screen {version} 已就绪。"
        );
        let line = match shown.warn {
            Some(n) => div()
                .h(px(REASON))
                .flex_none()
                .text_size(px(12.5))
                .line_height(px(18.))
                .line_clamp(1)
                .text_ellipsis()
                .text_color(theme.orange)
                .child(warning(n)),
            None => div().child(
                reason_text(
                    t(
                        "Restart now, or it installs by itself once no display is in use or waiting for review.",
                        "现在重启即可更新。否则会在没有显示器使用中或待查看时自动安装。",
                    )
                    .into(),
                    zh,
                )
                .h(px(REASON))
                .text_color(theme.secondary),
            ),
        };
        div()
            .id("update-card")
            .role(Role::Dialog)
            .aria_label(SharedString::from(title.clone()))
            .size_full()
            .flex()
            .flex_col()
            .gap(px(GAP))
            .p(px(PADDING - 1.))
            .bg(theme.card)
            .border_2()
            .border_color(theme.card_border)
            .rounded(px(RADIUS))
            .text_color(theme.label)
            .child(title_row("icons/check.svg", theme.accent, title, None))
            .child(line)
            .child(
                div()
                    .h(px(BUTTONS))
                    .flex_none()
                    .flex()
                    .gap(px(8.))
                    .child(
                        card_button(
                            "update-restart",
                            if shown.warn.is_some() {
                                t("Restart Anyway", "仍然重启")
                            } else {
                                t("Restart to Update", "重启以更新")
                            },
                            Tone::Accent,
                            &theme,
                        )
                        .flex_1()
                        .on_click(move |_, _, cx| {
                            tell(&restart, cx, Shell::update_restart);
                        }),
                    )
                    .child(
                        card_button("update-later", t("Later", "稍后"), Tone::Plain, &theme)
                            .px(px(14.))
                            .on_click(move |_, _, cx| {
                                tell(&later, cx, Shell::update_later);
                            }),
                    ),
            )
    }
}
