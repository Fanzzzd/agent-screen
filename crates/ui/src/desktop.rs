//! Desktop display sessions backed by CPU frames and a native host window.
use crate::{
    Keyboard as _, Theme, corner_mask, peek,
    viewer::{self, Action, Mode, Translate},
};
use gpui::{
    AnyElement, App, Div, ImageSource, IntoElement, ObjectFit, ParentElement, RenderImage,
    Stateful, StatefulInteractiveElement, Styled, StyledImage as _, Window, div, img, px,
};
use std::sync::Arc;

pub struct Display<'a> {
    pub id: u64,
    pub label: &'a str,
    pub agent: &'a str,
    pub mode: Mode,
    pub frame: Option<&'a Arc<RenderImage>>,
    pub t: Translate,
}

impl Display<'_> {
    fn status(&self, theme: &Theme, size: f32) -> AnyElement {
        let t = self.t;
        let (line, color) = match self.mode {
            Mode::Paused => (
                t("Input paused · Read only", "已暂停输入 · 只读"),
                theme.accent,
            ),
            Mode::ReadOnly => (
                t("Read only · Controlled by {}", "只读 · 由 {} 控制"),
                theme.secondary,
            ),
            Mode::Takeover => (t("You’re in control", "你在操作"), theme.accent),
            Mode::Help => (t("Needs your help", "需要你帮助"), theme.orange),
            Mode::Agent => (t("Controlled by {}", "由 {} 控制"), theme.secondary),
            Mode::Manual => (t("Created by you", "你新建的"), theme.secondary),
            Mode::Review => (t("Needs Review", "待查看"), theme.secondary),
        };
        div()
            .min_w_0()
            .truncate()
            .text_size(px(size))
            .text_color(color)
            .child(line.replace("{}", self.agent))
            .into_any_element()
    }

    fn picture(&self) -> AnyElement {
        if let Some(frame) = self.frame {
            img(ImageSource::Render(frame.clone()))
                .absolute()
                .inset_0()
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(Theme::on_solid().opacity(0.85))
                .text_size(px(12.))
                .child((self.t)("Waiting for a live picture…", "正在等待画面…"))
                .into_any_element()
        }
    }

    pub fn tile(
        &self,
        theme: &Theme,
        open: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        let picture = div()
            .relative()
            .size_full()
            .rounded(px(peek::TILE_RADIUS))
            .overflow_hidden()
            .bg(theme.screen_empty)
            .child(self.picture())
            .child(corner_mask(peek::TILE_RADIUS, theme.card));
        peek::tile(
            peek::Tile {
                id: self.id,
                label: self.label.to_owned(),
                status: self.status(theme, 10.5),
                badge: None,
                active: false,
                focused: false,
                width: peek::TILE_WIDTH,
            },
            theme,
            picture,
            None,
            open,
        )
        .focusable_button(theme)
    }

    pub fn viewer<S: IntoElement>(
        &self,
        theme: &Theme,
        extra: Option<AnyElement>,
        details: Vec<AnyElement>,
        portal: impl FnOnce(Stateful<Div>) -> S,
        dispatch: impl Fn(Action, &mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        let header = viewer::header(
            viewer::Header {
                frame: viewer::Frame::Window,
                label: self.label,
                agent: self.agent,
                mode: self.mode,
                status: self.status(theme, 12.),
                badge: None,
                t: self.t,
            },
            theme,
            |bar| {
                bar.h_auto()
                    .py(px(4.))
                    .gap_x(px(6.))
                    .gap_y(px(4.))
                    .flex_wrap()
            },
            extra,
            dispatch,
        );
        let screen = portal(
            viewer::screen(theme, self.t)
                .rounded(px(6.))
                .bg(gpui::rgb(0x0016_171b))
                .child(self.picture())
                .child(corner_mask(6., theme.card)),
        );
        viewer::page(
            viewer::Frame::Window,
            self.label.to_owned(),
            theme,
            header,
            details,
            screen,
        )
    }
}

pub fn confirmation(
    theme: &Theme,
    t: Translate,
    answer: impl Fn(bool, &mut App) + 'static,
) -> AnyElement {
    let answer = std::rc::Rc::new(answer);
    let cancel = answer.clone();
    div()
        .flex_none()
        .px(px(16.))
        .pb(px(8.))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .flex_1()
                .text_size(px(12.))
                .text_color(theme.label)
                .child(t("End this display?", "结束此显示器？")),
        )
        .child(
            viewer::button(
                "cancel",
                t("Cancel", "取消").into(),
                None,
                None,
                theme,
                move |cx| cancel(false, cx),
            )
            .focusable_button(theme),
        )
        .child(
            viewer::button(
                "end",
                t("End Display", "结束显示器").into(),
                None,
                Some(theme.red),
                theme,
                move |cx| answer(true, cx),
            )
            .focusable_button(theme),
        )
        .into_any_element()
}
#[must_use]
pub fn peek_size(count: usize, available: f32) -> (f32, f32) {
    let cell = peek::TILE_WIDTH + peek::SPACING;
    let tools = 64.;
    let capacity = crate::ceil_count(((available - tools) / cell).floor()).max(1);
    let columns = count.clamp(1, capacity);
    let rows = count.div_ceil(columns).clamp(1, 3);
    let height = peek::THUMB_HEIGHT + peek::LABEL_HEIGHT + peek::SPACING;
    (
        crate::count_f32(columns) * cell + tools,
        crate::count_f32(rows) * height + 14.,
    )
}

pub fn peek_tools(theme: &Theme, hide: &'static str) -> Div {
    div()
        .flex_none()
        .w(px(42.))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(8.))
        .child(
            viewer::circle("hide-panel", "icons/close.svg", hide, theme)
                .focusable_button(theme)
                .on_click(|_, window, _| window.remove_window()),
        )
        .child(viewer::draggable(div().w_full().h(px(38.))))
}

pub fn empty(theme: &Theme, t: Translate, command: &'static str, tools: Div) -> Div {
    div()
        .size_full()
        .flex()
        .items_center()
        .pr(px(8.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(empty_message(theme, t, command)),
        )
        .child(tools)
}

fn empty_message(theme: &Theme, t: Translate, command: &'static str) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .p(px(24.))
        .gap(px(12.))
        .child(crate::empty_state(
            "icons/display.svg",
            t("No active Agent Displays", "当前没有运行中的 Agent 显示器"),
            t(
                "Connect an MCP client and call create_display to start.",
                "连接 MCP 客户端并调用 create_display 即可开始。",
            ),
            Some(command.into()),
            theme,
        ))
}

pub fn peek_page(theme: &Theme, tiles: impl IntoIterator<Item = Stateful<Div>>, tools: Div) -> Div {
    div()
        .bg(theme.card)
        .flex_1()
        .min_h_0()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(4.))
        .p(px(6.))
        .child(
            peek::strip(theme)
                .flex_1()
                .min_w_0()
                .max_h_full()
                .border_0()
                .p(px(4.))
                .justify_center()
                .max_w_full()
                .min_h_0()
                .flex_wrap()
                .overflow_y_scroll()
                .children(tiles),
        )
        .child(tools)
}
