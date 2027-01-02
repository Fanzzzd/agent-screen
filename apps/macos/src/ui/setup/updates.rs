//! Updates: the running version with Check for Updates… or Restart to
//! Update…, and the channel (ADR 0012).

use super::widgets::{self, Frame};
use super::{Blocks, Setup, running_version};
use crate::i18n::t;
use crate::ui::cards::update;
use crate::ui::kit::key_button;
use crate::ui::shell::tell;
use crate::ui::theme::Theme;
use agent_screen_model::settings::Confirm;
use agent_screen_model::update::Channel;
use gpui::{AnyElement, IntoElement, ParentElement, Styled, div, img, px};

impl Setup {
    pub(super) fn updates(&self, blocks: &mut Blocks, theme: &Theme) {
        blocks.add(Some(widgets::pane_header(t("Updates", "更新"), None)));
        blocks.add(widgets::section(
            t("Current Version", "当前版本"),
            None,
            vec![self.version_row(theme)],
            None,
            Frame::default(),
            theme,
        ));
        blocks.add(widgets::section(
            t("Channel", "渠道"),
            None,
            vec![self.channel_row(theme)],
            None,
            Frame::default(),
            theme,
        ));
    }

    /// The app, its version, and what Sparkle can do now: restart into the
    /// update it downloaded, asking first while agents use displays, check
    /// for one, or show the one the user follows on the Update card.
    fn version_row(&self, theme: &Theme) -> AnyElement {
        let version = running_version();
        let mut row = widgets::row()
            .lead(img(self.icon.clone()).flex_none().size(px(36.)))
            .title("Agent Screen")
            .detail(tf!("Version {version}", "版本 {version}"));
        if let Some(next) = &self.update.pending {
            let shell = self.shell.clone();
            row = row
                .note(
                    tf!(
                        "Agent Screen {next} is ready.",
                        "Agent Screen {next} 已就绪。"
                    ),
                    theme.label,
                )
                .action(
                    key_button(
                        "setup-update-restart",
                        t("Restart to Update…", "重启以更新…"),
                        Some(theme.accent),
                        theme,
                        move |cx| tell(&shell, cx, |shell, cx| shell.settings_restart(false, cx)),
                    )
                    .into_any_element(),
                );
        } else if self.update.available {
            let shell = self.shell.clone();
            let stage = self.update.stage.as_ref();
            let status = stage.map(update::status);
            let shows = stage.is_some_and(|stage| !stage.is_outcome());
            row = row
                .note_opt(status.map(|status| (status, theme.label)))
                .action(
                    key_button(
                        "setup-update-check",
                        if shows {
                            t("Show Update…", "显示更新…")
                        } else {
                            t("Check for Updates…", "检查更新…")
                        },
                        None,
                        theme,
                        move |cx| {
                            tell(&shell, cx, crate::ui::shell::Shell::check_for_updates);
                        },
                    )
                    .into_any_element(),
                );
        } else {
            row = row.note(
                t("This build doesn't update itself.", "此构建不会自动更新。"),
                theme.secondary,
            );
        }
        let asking = self.confirm == Some(Confirm::Restart) && self.update.pending.is_some();
        let confirm = asking.then(|| {
            let (go, cancel) = (self.shell.clone(), self.shell.clone());
            widgets::confirm_box(
                "setup-update-restart",
                theme.orange,
                t("Restart to Update?", "重启以更新？"),
                update::warning(self.update.agents_lose.max(1)),
                t("Cancel", "取消"),
                t("Restart Anyway", "仍然重启"),
                true,
                theme,
                move |cx| tell(&cancel, cx, super::super::shell::Shell::close_confirm),
                move |cx| tell(&go, cx, |shell, cx| shell.settings_restart(true, cx)),
            )
        });
        div()
            .flex()
            .flex_col()
            .child(row.render(theme, false))
            .children(confirm)
            .into_any_element()
    }

    /// Stable takes releases, Nightly the builds of main that releases
    /// are promoted from (ADR 0012).
    fn channel_row(&self, theme: &Theme) -> AnyElement {
        let shell = self.shell.clone();
        let control = widgets::segmented(
            "setup-update",
            [
                (
                    Channel::Stable,
                    Channel::Stable.as_str(),
                    t("Stable", "稳定版"),
                ),
                (
                    Channel::Nightly,
                    Channel::Nightly.as_str(),
                    t("Nightly", "每日构建"),
                ),
            ],
            self.update_channel,
            None,
            14.,
            theme,
            move |channel, cx| {
                tell(&shell, cx, move |shell, cx| {
                    shell.choose_update_channel(channel, cx);
                });
            },
        );
        widgets::row()
            .title(t("Update Channel", "更新渠道"))
            .detail(match self.update_channel {
                Channel::Stable => t("Releases only.", "仅正式发布的版本。"),
                Channel::Nightly => t(
                    "Builds of main a few hours after each change. Releases come from these.",
                    "main 每次改动后几小时内的构建，正式版从中晋级。",
                ),
            })
            .action(control.into_any_element())
            .render(theme, false)
    }
}
