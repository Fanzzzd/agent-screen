//! Routes explicit Viewer window selections to the Windows host.
use super::views::WindowsShellView;
use crate::core::handover::Transfer;
use crate::i18n::t;
use crate::tf;
use crate::win::windows::WindowInfo;
use agent_screen_ui::{
    Keyboard, Theme,
    transfer::{self, Direction},
    viewer::{self, Frame, Mode},
};
use gpui::{
    AnyElement, Context, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Role,
    StatefulInteractiveElement, Styled, div, px,
};

pub(super) struct Picker {
    pub(super) id: u64,
    direction: Transfer,
    windows: Vec<Choice>,
}

/// A window and what tells it apart from the others.
pub(super) struct Choice {
    window: WindowInfo,
    pub(super) title: String,
    pub(super) detail: String,
}

/// `windows` come front to back, each with the name of its app.
pub(super) fn choices(windows: Vec<(WindowInfo, String)>) -> Vec<Choice> {
    let alike = |i: usize, same_place: bool| {
        let (w, app) = &windows[i];
        let same = move |(other, other_app): &&(WindowInfo, String)| {
            other.title == w.title && other_app == app && (!same_place || other.bounds == w.bounds)
        };
        let before = windows[..i].iter().filter(same).count();
        (before, windows.iter().filter(same).count())
    };
    let details: Vec<String> = (0..windows.len())
        .map(|i| {
            let (w, app) = &windows[i];
            let mut detail = app.clone();
            if alike(i, false).1 > 1 {
                let b = w.bounds;
                let place = format!("{} × {} · {}, {}", b.width, b.height, b.x, b.y);
                detail = format!("{detail} · {place}");
            }
            if let (before, 2..) = alike(i, true) {
                let nth = before + 1;
                let depth = tf!("{nth} from the front", "从前往后第 {nth} 个");
                detail = format!("{detail} · {depth}");
            }
            detail
        })
        .collect();
    windows
        .into_iter()
        .zip(details)
        .map(|((window, _), detail)| Choice {
            title: if window.title.trim().is_empty() {
                t("Untitled window", "无标题窗口").into()
            } else {
                window.title.clone()
            },
            window,
            detail,
        })
        .collect()
}

impl WindowsShellView {
    pub(super) fn window_controls(id: u64, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let view = cx.weak_entity();
        transfer::controls(
            theme,
            t,
            Frame::Window,
            Mode::ReadOnly,
            move |dir, cx| {
                let direction = match dir {
                    Direction::Give => Transfer::Give,
                    Direction::TakeBack => Transfer::TakeBack,
                };
                view.update(cx, |this, cx| {
                    if this.state.selected_display != Some(id) {
                        return;
                    }
                    this.closing = None;
                    this.state.last_error = None;
                    if !this
                        .picker
                        .take()
                        .is_some_and(|p| p.direction == direction && p.id == id)
                    {
                        match this.core.transfer_candidates(id, direction) {
                            Ok(windows) => {
                                this.picker = Some(Picker {
                                    id,
                                    direction,
                                    windows: choices(this.core.with_app_names(windows)),
                                });
                            }
                            Err(_) => {
                                this.state.last_error = Some(
                                    t(
                                        "Could not list windows. Check the display connection.",
                                        "无法列出窗口，请检查显示器连接。",
                                    )
                                    .into(),
                                );
                            }
                        }
                    }
                    cx.notify();
                })
                .ok();
            },
            |_, _| {},
        )
    }

    pub(super) fn picker_view(
        &self,
        id: u64,
        theme: &Theme,
        cx: &mut Context<Self>,
        viewport: gpui::Size<gpui::Pixels>,
    ) -> Option<AnyElement> {
        let picker = self.picker.as_ref().filter(|p| p.id == id)?;
        let direction = picker.direction;
        let (title, _) = picker_labels(direction);
        let list = Self::window_choices(picker, theme, cx);
        let cancel = cx.weak_entity();
        let margin = px(viewer::INSET);
        let menu = div()
            .max_h(viewport.height - margin * 2.)
            .flex()
            .flex_col()
            .w((viewport.width - margin * 2.).min(px(340.)))
            .occlude()
            .shadow(agent_screen_ui::elevation::raised())
            .rounded(px(12.))
            .bg(theme.card)
            .border_1()
            .border_color(theme.card_border)
            .p(px(6.))
            .text_color(theme.label)
            .text_size(px(12.5))
            .child(
                div()
                    .pl(px(8.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(viewer::icon_button(
                        "cancel-transfer",
                        "icons/close.svg",
                        t("Cancel", "取消"),
                        theme,
                        move |cx| {
                            cancel
                                .update(cx, |this, cx| {
                                    this.picker = None;
                                    cx.notify();
                                })
                                .ok();
                        },
                    )),
            )
            .child(list);
        Some(
            div()
                .absolute()
                .top_0()
                .right_0()
                .child(
                    gpui::anchored()
                        .anchor(gpui::Anchor::TopRight)
                        .snap_to_window_with_margin(margin)
                        .child(menu),
                )
                .into_any_element(),
        )
    }
    fn window_choices(
        picker: &Picker,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let id = picker.id;
        let direction = picker.direction;
        let (_, empty) = picker_labels(direction);
        let mut list = div()
            .id("transfer-list")
            .min_h_0()
            .max_h(px(176.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.));
        if picker.windows.is_empty() {
            list = list.child(
                div()
                    .px(px(8.))
                    .py(px(6.))
                    .text_color(theme.secondary)
                    .child(empty),
            );
        }
        for w in &picker.windows {
            let (title, detail) = (w.title.clone(), w.detail.clone());
            let choice = w.window.clone();
            let view = cx.weak_entity();
            let select = move |cx: &mut gpui::App| {
                view.update(cx, |this, cx| {
                    if this.state.selected_display != Some(id)
                        || !this
                            .picker
                            .as_ref()
                            .is_some_and(|p| p.id == id && p.direction == direction)
                    {
                        return;
                    }
                    this.picker = None;
                    let choice = choice.clone();
                    this.run_host(
                        cx,
                        move |core| core.transfer_window(id, direction, &choice),
                        t(
                            "Could not move the window. Select it again or restore it first.",
                            "无法移动窗口。请重新选择，或先还原窗口。",
                        ),
                    );
                })
                .ok();
            };
            list = list.child(
                div()
                    .id(("transfer-window", w.window.hwnd))
                    .role(Role::Button)
                    .aria_label(format!("{title}, {detail}"))
                    .flex_none()
                    .px(px(8.))
                    .h(px(42.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .hover(|d| d.bg(theme.control_hover))
                    .active(|d| d.opacity(0.7))
                    .child(super::kit::icon("icons/display.svg", 14., theme.secondary))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(div().truncate().child(title))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(theme.secondary)
                                    .child(detail),
                            ),
                    )
                    .child(super::kit::icon(
                        "icons/chevron-right.svg",
                        12.,
                        theme.secondary,
                    ))
                    .keyboard(select, theme),
            );
        }
        list
    }
}

fn picker_labels(direction: Transfer) -> (&'static str, &'static str) {
    match direction {
        Transfer::Give => (
            t(
                "Choose a window to give the agent",
                "选择要交给 Agent 的窗口",
            ),
            t(
                "No available windows on your desktop.",
                "桌面上没有可交给 Agent 的窗口。",
            ),
        ),
        Transfer::TakeBack => (
            t("Choose a window to take back", "选择要取回的窗口"),
            t(
                "No windows on this display.",
                "此显示器上没有可取回的窗口。",
            ),
        ),
    }
}
