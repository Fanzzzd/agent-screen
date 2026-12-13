//! First launch: three steps in place of the sidebar, Turn On Permissions,
//! Connect an Agent, Try It, each locked until it may start. A user who
//! set Agent Screen up before is done after the permissions.

use super::permissions::perm_note;
use super::widgets::{self, Frame};
use super::{Blocks, Prompt, Setup, local};
use crate::i18n::t;
use crate::ui::kit::{key_button, key_button_if};
use crate::ui::shell::tell;
use crate::ui::theme::Theme;
use agent_screen_model::settings::{Primary, Wizard};
use gpui::{
    AnyElement, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Role,
    StatefulInteractiveElement, Styled, div, img, prelude::FluentBuilder, px, svg,
};

/// A step's footer: its note and the secondary button beside Continue.
type StepFooter = (Option<&'static str>, Option<AnyElement>);

/// A step's badge in the rail: its number, or a check once finished.
fn step_number(n: u8, on: bool, fin: bool, theme: &Theme) -> Div {
    div()
        .flex_none()
        .size(px(20.))
        .mt(px(1.))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .when(fin, |d| {
            d.bg(theme.green.opacity(0.18)).child(
                svg()
                    .path("icons/check.svg")
                    .size(px(12.))
                    .text_color(theme.green),
            )
        })
        .when(!fin, |d| {
            d.border(px(1.5))
                .border_color(if on { theme.accent } else { theme.card_border })
                .text_color(if on { theme.accent } else { theme.secondary })
                .child(n.to_string())
        })
}

impl Setup {
    fn wizard_state(&self) -> (Wizard, bool, usize, bool) {
        let wizard = self.wizard.unwrap_or_else(|| Wizard::open(false));
        let prompt_done = matches!(self.agents.prompt, Prompt::Done(_));
        (wizard, self.ready(), self.connected(), prompt_done)
    }

    /// Each step's number, title and one-line state for the rail.
    fn step_labels(
        &self,
        wizard: Wizard,
        ready: bool,
        connected: usize,
        prompt_done: bool,
    ) -> [(u8, &'static str, String); 3] {
        let current = wizard.current(ready);
        [
            (
                1u8,
                t("Turn On Permissions", "开启权限"),
                if ready {
                    t("Done", "已完成").to_string()
                } else {
                    match self.status.missing().len() {
                        0 => t("Reopen needed", "需重新打开").to_string(),
                        1 => t("1 required", "1 项必需").to_string(),
                        _ => t("2 required", "2 项必需").to_string(),
                    }
                },
            ),
            (
                2,
                t("Connect an Agent", "接入 agent"),
                if connected > 0 {
                    tf!("{connected} connected", "已接入 {connected} 个")
                } else {
                    t("Pick a client", "选择客户端").to_string()
                },
            ),
            (
                3,
                t("Try It", "试一试"),
                if wizard.returning && current == 1 {
                    t("Optional", "可跳过").to_string()
                } else if prompt_done {
                    t("Done", "已完成").to_string()
                } else {
                    t("One test prompt", "一条测试指令").to_string()
                },
            ),
        ]
    }

    /// The steps, in the sidebar's place.
    pub(super) fn wizard_rail(&self, theme: &Theme) -> AnyElement {
        let (wizard, ready, connected, prompt_done) = self.wizard_state();
        let current = wizard.current(ready);
        let steps = self.step_labels(wizard, ready, connected, prompt_done);
        let items = steps.map(|(n, title, sub)| {
            let on = current == n;
            let fin = wizard.finished(n, ready, connected, prompt_done);
            let locked = wizard.locked(n, ready, connected);
            let can_go = wizard.can_go(n, ready, connected) && !on;
            let this = self.this.clone();
            let number = step_number(n, on, fin, theme);
            div()
                .id(gpui::ElementId::Name(format!("setup-step-{n}").into()))
                .role(Role::Button)
                .aria_label(title)
                .py(px(7.))
                .px(px(8.))
                .rounded(px(8.))
                .flex()
                .items_start()
                .gap(px(10.))
                .when(on, |d| d.bg(theme.sidebar_selected))
                .when(locked, |d| d.opacity(0.45))
                .when(can_go, |d| {
                    d.hover(|s| s.bg(theme.control)).on_click(move |_, _, cx| {
                        local(&this, cx, move |setup, cx| setup.wizard_go(n, cx));
                    })
                })
                .child(number)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .line_height(px(21.))
                                .whitespace_nowrap()
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .line_height(px(18.))
                                .text_color(theme.secondary)
                                .whitespace_nowrap()
                                .child(sub),
                        ),
                )
        });
        div()
            .w(px(super::SIDEBAR))
            .flex_none()
            .h_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.card_border)
            .flex()
            .flex_col()
            .pt(px(48.))
            .px(px(10.))
            .pb(px(14.))
            .text_color(theme.label)
            .child(div().flex().flex_col().gap(px(4.)).children(items))
            .child(
                div()
                    .mt_auto()
                    .px(px(8.))
                    .text_size(px(11.))
                    .text_color(theme.secondary)
                    .child(t(
                        "All settings appear after setup.",
                        "完成后显示全部设置。",
                    )),
            )
            .into_any_element()
    }

    /// The step's content into `blocks`, and its footer.
    pub(super) fn wizard_pane(&self, blocks: &mut Blocks, theme: &Theme) -> AnyElement {
        let (wizard, ready, connected, prompt_done) = self.wizard_state();
        let step = wizard.current(ready);
        let this = self.this.clone();
        let finish = move |cx: &mut gpui::App| {
            local(&this, cx, Self::finish_wizard);
        };
        let this = self.this.clone();
        let to = move |n: u8| {
            let this = this.clone();
            move |cx: &mut gpui::App| local(&this, cx, move |setup, cx| setup.wizard_go(n, cx))
        };
        let primary = match wizard.primary(ready, connected, prompt_done) {
            Primary::Continue { enabled } => key_button_if(
                "setup-wizard-continue",
                t("Continue", "继续"),
                enabled.then_some(theme.accent),
                enabled,
                theme,
                to(step + 1),
            ),
            Primary::Done { enabled } => key_button_if(
                "setup-wizard-done",
                t("Done", "完成"),
                enabled.then_some(theme.accent),
                enabled,
                theme,
                finish.clone(),
            ),
            Primary::OpenSettings => key_button(
                "setup-wizard-done",
                t("Open Settings", "进入设置"),
                None,
                theme,
                finish.clone(),
            )
            .into_any_element(),
        };
        let (note, secondary) = match step {
            1 => self.permissions_step(blocks, wizard.returning, ready, theme),
            2 => self.connect_step(blocks, theme, finish),
            _ => self.try_step(blocks, theme),
        };
        div()
            .flex_none()
            .pt(px(12.))
            .px(px(28.))
            .pb(px(18.))
            .flex()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(11.))
                    .text_color(theme.secondary)
                    .children(note),
            )
            .children(secondary)
            .child(primary)
            .into_any_element()
    }

    /// Step 1: the required and optional permissions.
    fn permissions_step(
        &self,
        blocks: &mut Blocks,
        returning: bool,
        ready: bool,
        theme: &Theme,
    ) -> StepFooter {
        let shell = self.shell.clone();
        blocks.add(Some(self.wizard_header(theme)));
        let show_reset = agent_screen_model::settings::show_wizard_reset(
            returning,
            self.had_missing_before,
            self.stuck_reason.is_some(),
            self.reset != super::ResetStep::Idle,
        );
        blocks.add(widgets::section(
            t("Required", "必需"),
            show_reset.then(|| self.reset_link(theme)),
            self.required_rows(!ready, theme),
            None,
            Frame::default(),
            theme,
        ));
        blocks.add(widgets::section(
            t("Optional", "可选"),
            None,
            vec![self.notifications_row(theme)],
            None,
            Frame::default(),
            theme,
        ));
        (
            Some(perm_note()),
            Some(
                key_button("setup-close", t("Later", "稍后"), None, theme, {
                    move |cx| tell(&shell, cx, super::super::shell::Shell::close_setup)
                })
                .into_any_element(),
            ),
        )
    }

    /// Step 2: the agent clients, with Skip in the footer.
    fn connect_step(
        &self,
        blocks: &mut Blocks,
        theme: &Theme,
        skip: impl Fn(&mut gpui::App) + 'static,
    ) -> StepFooter {
        blocks.add(Some(
            div()
                .mt(px(4.))
                .child(widgets::pane_header(
                    t("Connect an Agent", "接入 agent"),
                    self.connect_all(theme),
                ))
                .into_any_element(),
        ));
        blocks.add(Some(widgets::pane_status(self.clients_detail(), theme)));
        self.client_groups(blocks, theme);
        blocks.add(widgets::section(
            t("Other MCP Clients", "其他客户端"),
            None,
            vec![self.other_clients_row(theme)],
            None,
            Frame::default(),
            theme,
        ));
        (
            None,
            Some(
                key_button("setup-wizard-skip", t("Skip", "跳过"), None, theme, skip)
                    .into_any_element(),
            ),
        )
    }

    /// Step 3: the test prompt.
    fn try_step(&self, blocks: &mut Blocks, theme: &Theme) -> StepFooter {
        blocks.add(Some(
            div()
                .mt(px(4.))
                .child(widgets::pane_header(t("Try It", "试一试"), None))
                .into_any_element(),
        ));
        blocks.add(Some(widgets::pane_status(
            t(
                "Start a new agent session and ask it to create a display. Its apps run there, off your screen.",
                "新建一个 agent 会话，让它创建显示器。它的 app 将在其中运行，不占用你的屏幕。",
            ),
            theme,
        )));
        blocks.add(widgets::section(
            t("Test Prompt", "测试指令"),
            None,
            self.prompt_row(true, theme).into_iter().collect(),
            None,
            Frame::default(),
            theme,
        ));
        (None, None)
    }

    fn wizard_header(&self, theme: &Theme) -> AnyElement {
        div()
            .pt(px(22.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.))
            .child(img(self.icon.clone()).size(px(64.)).mb(px(6.)))
            .child(
                div()
                    .text_size(px(19.))
                    .font_weight(FontWeight::BOLD)
                    .text_center()
                    .child(t("Get Agent Screen working", "让 Agent Screen 开始工作")),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(20.))
                    .text_color(theme.secondary)
                    .text_center()
                    .max_w(px(400.))
                    .child(t(
                        "Agents use apps on a display beside yours. Agent Screen needs to see that display and to click and type for the agent.",
                        "Agent 在独立的显示器上操作 app。Agent Screen 需要读取该显示器的画面，并代 agent 点击和输入。",
                    )),
            )
            .into_any_element()
    }
}
