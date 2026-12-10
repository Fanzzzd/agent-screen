//! Permissions: Screen Recording and Accessibility, which Agent Screen
//! needs, Notifications, which it doesn't, and Reset Permissions. macOS
//! owns them, so a row shows a check or a button, never a switch.

use super::widgets::{self, Frame};
use super::{Blocks, ResetStep, Setup};
use crate::i18n::t;
use crate::mac::notify;
use crate::mac::permissions::Permission;
use crate::ui::shell::tell;
use crate::ui::theme::Theme;
use gpui::{AnyElement, IntoElement, ParentElement, Styled, div, px};

pub(super) const PERM_NOTE: &str = "Used only on this Mac. Turn off anytime in System Settings.";

pub(super) fn perm_note() -> &'static str {
    t(PERM_NOTE, "权限仅在本机使用，可随时在系统设置中关闭。")
}

impl Setup {
    pub(super) fn permissions(&self, blocks: &mut Blocks, theme: &Theme) {
        blocks.add(Some(widgets::pane_header(
            t("Permissions", "权限"),
            Some(self.reset_link(theme)),
        )));
        blocks.add(widgets::section(
            t("Required", "必需"),
            None,
            self.required_rows(true, theme),
            Some(perm_note()),
            Frame::default(),
            theme,
        ));
        blocks.add_with(
            widgets::section(
                t("Optional", "可选"),
                None,
                vec![self.notifications_row(theme)],
                None,
                Frame::default(),
                theme,
            ),
            ["notifications".to_string()],
        );
    }

    pub(super) fn reset_link(&self, theme: &Theme) -> AnyElement {
        let shell = self.shell.clone();
        widgets::link(
            "setup-reset",
            t("Reset Permissions…", "重置权限…"),
            theme,
            move |cx| tell(&shell, cx, |shell, cx| shell.ask_reset(cx)),
        )
    }

    /// Reset's question while it asks, then the two permissions. `accent`
    /// lets the next permission's button be blue.
    pub(super) fn required_rows(&self, accent: bool, theme: &Theme) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        if self.reset != ResetStep::Idle {
            rows.push(self.reset_row(theme));
        }
        rows.extend(Permission::ALL.map(|p| self.permission_row(p, accent, theme)));
        rows
    }

    fn permission_row(&self, p: Permission, accent: bool, theme: &Theme) -> AnyElement {
        let granted = self.status.has(p);
        let detail = match p {
            Permission::ScreenRecording => t(
                "Show agent displays and take screenshots",
                "显示 Agent 显示器的画面并截图",
            ),
            Permission::Accessibility => t(
                "Click, type and place windows for agents",
                "代 agent 点击、输入和摆放窗口",
            ),
        };
        let grant_id = match p {
            Permission::ScreenRecording => "setup-grant-screen",
            Permission::Accessibility => "setup-grant-ax",
        };
        let shell = self.shell.clone();
        let restart_here = p == Permission::ScreenRecording && granted && self.restart;
        let waiting = self.waiting == Some(p) && !granted;
        let stuck_reason = waiting.then_some(self.stuck_reason).flatten();
        let stuck = stuck_reason.is_some();
        let blue = accent.then_some(theme.accent);
        let action = if stuck {
            let reset = shell.clone();
            widgets::key_button(
                "setup-reset-still-off",
                t("Reset & Reopen…", "重置并重启…"),
                blue,
                theme,
                move |cx| tell(&reset, cx, |shell, cx| shell.ask_reset(cx)),
            )
            .into_any_element()
        } else if restart_here {
            widgets::key_button(
                "setup-restart",
                t("Reopen Agent Screen", "重新打开 Agent Screen"),
                blue,
                theme,
                move |cx| tell(&shell, cx, |shell, cx| shell.relaunch(cx)),
            )
            .into_any_element()
        } else if granted {
            widgets::done(t("On", "已开启"), theme)
        } else {
            let next = self.next() == Some(p);
            widgets::key_button(
                grant_id,
                if waiting {
                    t("Open Settings Again…", "重新打开设置…")
                } else {
                    t("Turn On…", "开启…")
                },
                (accent && next && !waiting).then_some(theme.accent),
                theme,
                move |cx| tell(&shell, cx, move |shell, cx| shell.grant(p, cx)),
            )
            .into_any_element()
        };
        let note = if restart_here {
            Some((
                t(
                    "Takes effect once Agent Screen reopens",
                    "重新打开 Agent Screen 后生效",
                ),
                theme.orange,
            ))
        } else if let Some(reason) = stuck_reason {
            let text = match reason {
                agent_screen_model::assist::StuckReason::Duplicate => t(
                    "Multiple Agent Screen entries in System Settings. Reset clears old entries",
                    "系统设置中存在重名条目，重置可清除旧条目",
                ),
                agent_screen_model::assist::StuckReason::StillOff => t(
                    "Already on? Reset clears the old entry",
                    "已开启仍无效？重置可清除旧条目",
                ),
            };
            Some((text, theme.orange))
        } else if waiting {
            Some((
                t(
                    "Drag or turn on Agent Screen in System Settings. This row updates by itself.",
                    "在系统设置中拖入或开启 Agent Screen，此处会自动更新",
                ),
                theme.secondary,
            ))
        } else {
            None
        };
        let mut row = widgets::row().title(p.name()).detail(detail).action(action);
        if let Some((text, color)) = note {
            row = row.note(text, color);
        }
        if stuck {
            let shell = self.shell.clone();
            row = row.extra(div().flex().child(widgets::link(
                grant_id,
                t("Open Settings Again…", "重新打开设置…"),
                theme,
                move |cx| tell(&shell, cx, move |shell, cx| shell.grant(p, cx)),
            )));
        }
        row.render(theme, false)
    }

    /// Notifications: optional, so setup is complete without them.
    pub(super) fn notifications_row(&self, theme: &Theme) -> AnyElement {
        let shell = self.shell.clone();
        let action = match self.notifications {
            notify::Auth::Allowed => widgets::done(t("On", "已开启"), theme),
            notify::Auth::Unknown => div().into_any_element(),
            auth => widgets::key_button(
                "setup-notifications",
                if auth == notify::Auth::Denied {
                    t("Open Settings…", "打开设置…")
                } else {
                    t("Allow…", "允许…")
                },
                (auth == notify::Auth::Denied).then_some(theme.orange),
                theme,
                move |cx| tell(&shell, cx, |shell, _| shell.allow_notifications()),
            )
            .into_any_element(),
        };
        widgets::row()
            .title(t("Notifications", "通知"))
            .detail(notifications_detail(self.notifications))
            .action(action)
            .flash(self.flashing("notifications"))
            .render(theme, false)
    }

    /// Reset Permissions, asked before it runs: what it clears, that it
    /// ends open Agent Displays, and that Settings opens again.
    fn reset_row(&self, theme: &Theme) -> AnyElement {
        let cancel = self.shell.clone();
        let go = self.shell.clone();
        let actions = div()
            .mt(px(6.))
            .flex()
            .justify_end()
            .gap(px(8.))
            .child(widgets::key_button(
                "setup-reset-cancel",
                t("Cancel", "取消"),
                None,
                theme,
                move |cx| tell(&cancel, cx, |shell, cx| shell.cancel_reset(cx)),
            ))
            .child(widgets::key_button(
                "setup-reset-go",
                t("Reset & Reopen", "重置并重启"),
                Some(theme.orange),
                theme,
                move |cx| tell(&go, cx, |shell, cx| shell.reset_permissions(cx)),
            ));
        let mut row = widgets::row()
            .top()
            .title(t(
                "Reset Agent Screen's Permissions?",
                "重置 Agent Screen 的权限？",
            ))
            .detail(t(
                "Clears only its Screen Recording, Accessibility and Input Monitoring entries, ends open Agent Displays, then reopens Settings",
                "仅清除它的录屏、辅助功能和输入监控条目，结束已打开的 Agent 显示器，然后重新打开设置",
            ));
        if let ResetStep::Failed(error) = &self.reset {
            row = row.note(tf!("Didn't work: {error}", "未成功：{error}"), theme.orange);
        }
        div()
            .bg(theme.orange.opacity(0.08))
            .rounded_t(px(12.))
            .child(row.extra(actions).render(theme, false))
            .into_any_element()
    }
}

pub(super) fn notifications_detail(auth: notify::Auth) -> &'static str {
    if auth == notify::Auth::Denied {
        t(
            "Off in System Settings. Turn on Allow Notifications for Agent Screen.",
            "已在系统设置中关闭。请开启 Agent Screen 的“允许通知”。",
        )
    } else {
        t(
            "When an agent needs your help or is done",
            "Agent 需要协助或结束使用显示器时提醒你",
        )
    }
}
