//! App Notes (ADR 0037): every app's note, where it came from, and the
//! buttons that delete one, clear the learned notes or bring back the
//! built-in ones.

use super::widgets::{self, Frame};
use super::{Blocks, Setup, local};
use crate::i18n::t;
use crate::ui::theme::Theme;
use agent_screen_model::app_notes::{AppNote, Source};
use gpui::{AnyElement, FontWeight, IntoElement, ParentElement, Styled, div, px};

impl Setup {
    pub(super) fn app_notes_pane(&self, blocks: &mut Blocks, theme: &Theme) {
        blocks.add(Some(widgets::pane_header(t("App Notes", "应用笔记"), None)));
        blocks.add(Some(widgets::pane_status(
            t(
                "What agents learned about operating each app: controls, shortcuts and workarounds. An agent sees an app's note when it opens the app's window. Notes never hold messages, personal data or passwords.",
                "Agent 记下的各 app 操作方法：控件、快捷键和变通办法。Agent 打开 app 窗口时会看到对应笔记。笔记不保存消息、个人信息或密码。",
            ),
            theme,
        )));
        let notes = self.app_notes.list();
        let rows: Vec<AnyElement> = notes
            .iter()
            .enumerate()
            .map(|(i, note)| self.note_row(i, note, theme))
            .collect();
        match widgets::section(t("Apps", "App"), None, rows, None, Frame::default(), theme) {
            Some(section) => blocks.add(Some(section)),
            None => blocks.add(widgets::section(
                t("Apps", "App"),
                None,
                vec![
                    widgets::row()
                        .title(t("No Notes", "暂无笔记"))
                        .detail(t(
                            "Agents add notes as they learn an app.",
                            "Agent 熟悉一个 app 后会在这里记下笔记。",
                        ))
                        .render(theme, false),
                ],
                None,
                Frame::default(),
                theme,
            )),
        }
        blocks.add(widgets::section(
            t("Manage", "管理"),
            None,
            vec![self.clear_row(theme), self.restore_row(theme)],
            None,
            Frame::default(),
            theme,
        ));
    }

    /// One app: its bundle id, a badge for where the note came from, the
    /// note, and Delete.
    fn note_row(&self, i: usize, note: &AppNote, theme: &Theme) -> AnyElement {
        let (badge, color) = match note.source {
            Source::BuiltIn => (t("Built-in", "内置"), theme.accent),
            Source::Learned => (t("Learned", "已学习"), theme.green),
        };
        let title = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_w_0()
            .child(widgets::title(note.bundle_id.clone()))
            .child(
                div()
                    .flex_none()
                    .px(px(7.))
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .rounded_full()
                    .bg(color.opacity(0.14))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(badge),
            )
            .into_any_element();
        let this = self.this.clone();
        let id = note.bundle_id.clone();
        widgets::row()
            .top()
            .title_el(title)
            .detail(note.text.clone())
            .action(widgets::small_button(
                ("setup-notes-delete", i),
                t("Delete", "删除"),
                None,
                theme,
                move |cx| {
                    let id = id.clone();
                    local(&this, cx, move |setup, cx| {
                        if let Err(error) = crate::app_notes::change(|notes| Ok(notes.delete(&id)))
                        {
                            tracing::warn!("app notes: {error}");
                        }
                        setup.app_notes = crate::app_notes::all();
                        cx.notify();
                    });
                },
            ))
            .render(theme, false)
    }

    fn clear_row(&self, theme: &Theme) -> AnyElement {
        let count = self.app_notes.learned_count();
        let row = widgets::row()
            .title(t("Clear Learned Notes", "清除已学习的笔记"))
            .detail(t(
                "Deletes every note agents or you wrote. Built-in notes stay.",
                "删除 Agent 或你写下的全部笔记，内置笔记保留。",
            ));
        let row = if count == 0 {
            row.action(widgets::state(t("None", "无"), theme.secondary))
        } else {
            let this = self.this.clone();
            row.note(
                tf!(
                    "{count} apps have learned notes.",
                    "{count} 个 app 有已学习的笔记。"
                ),
                theme.secondary,
            )
            .action(widgets::small_button(
                "setup-notes-clear",
                t("Clear", "清除"),
                None,
                theme,
                move |cx| {
                    local(&this, cx, |setup, cx| {
                        if let Err(error) =
                            crate::app_notes::change(|notes| Ok(notes.clear_learned()))
                        {
                            tracing::warn!("app notes: {error}");
                        }
                        setup.app_notes = crate::app_notes::all();
                        cx.notify();
                    });
                },
            ))
        };
        row.render(theme, false)
    }

    fn restore_row(&self, theme: &Theme) -> AnyElement {
        let this = self.this.clone();
        widgets::row()
            .title(t("Restore Built-in Notes", "恢复内置笔记"))
            .detail(t(
                "Brings back the notes Agent Screen ships, replacing learned notes for those apps.",
                "恢复 Agent Screen 自带的笔记，并替换这些 app 已学习的笔记。",
            ))
            .action(widgets::small_button(
                "setup-notes-restore",
                t("Restore", "恢复"),
                None,
                theme,
                move |cx| {
                    local(&this, cx, |setup, cx| {
                        if let Err(error) =
                            crate::app_notes::change(|notes| Ok(notes.restore_built_in()))
                        {
                            tracing::warn!("app notes: {error}");
                        }
                        setup.app_notes = crate::app_notes::all();
                        cx.notify();
                    });
                },
            ))
            .render(theme, false)
    }
}
