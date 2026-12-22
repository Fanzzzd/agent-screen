//! Linux display adapter and clipboard controls for the shared desktop pages.
use super::{DisplayId, LinuxMouseButton, UiDisplaySnapshot, Viewer, t};
use agent_screen_ui::{
    Theme, desktop,
    viewer::{self, Action, Mode},
};
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, Window, canvas, div, px,
};

impl Viewer {
    fn display<'a>(&'a self, d: &'a UiDisplaySnapshot) -> desktop::Display<'a> {
        let mode = if d.user_takeover {
            Mode::Takeover
        } else if d.help_reason.is_some() {
            Mode::Help
        } else {
            Mode::Agent
        };
        desktop::Display {
            id: u64::from(d.id),
            label: &d.label,
            agent: &d.client,
            mode,
            frame: if self.peeking {
                self.thumbs.get(&d.id)
            } else {
                self.frame.as_ref()
            },
            t,
        }
    }

    pub(super) fn peek(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let tiles = self.displays.iter().map(|d| {
            let id = d.id;
            let view = cx.weak_entity();
            self.display(d).tile(theme, move |window, cx| {
                view.update(cx, |this, cx| {
                    if this.displays.iter().any(|d| d.id == id) {
                        this.select_display(Some(id), window, cx);
                    }
                })
                .ok();
            })
        });
        desktop::peek_page(
            theme,
            tiles,
            desktop::peek_tools(theme, t("Hide Viewer", "隐藏 Viewer")),
        )
    }

    pub(super) fn viewer(
        &self,
        disp: &UiDisplaySnapshot,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = disp.id;
        let mut details = Vec::new();
        if self.closing {
            let view = cx.weak_entity();
            details.push(desktop::confirmation(theme, t, move |yes, cx| {
                view.update(cx, |this, cx| {
                    this.closing = false;
                    if yes && this.selected_id == Some(id) {
                        this.core.ui_end_display(id).ok();
                    }
                    cx.notify();
                })
                .ok();
            }));
        }
        if let Some(reason) = &disp.help_reason {
            details.push(
                div()
                    .id(("help-details", u64::from(id)))
                    .flex_none()
                    .max_h(px(92.))
                    .overflow_y_scroll()
                    .px(px(16.))
                    .pb(px(8.))
                    .text_size(px(12.))
                    .text_color(theme.label)
                    .child(reason.clone())
                    .into_any_element(),
            );
        }
        if let Some(note) = &self.status_notice {
            details.push(
                div()
                    .px(px(16.))
                    .pb(px(6.))
                    .text_size(px(12.))
                    .text_color(theme.accent)
                    .child(note.clone())
                    .into_any_element(),
            );
        }
        if self.password_focused {
            details.push(
                div()
                    .px(px(16.))
                    .pb(px(6.))
                    .text_size(px(12.))
                    .text_color(theme.orange)
                    .child(t(
                        "Password field focused (keystrokes private)",
                        "密码输入框已聚焦（按键保密）",
                    ))
                    .into_any_element(),
            );
        }
        let bounds_cell = self.screen_bounds.clone();
        let tracker = canvas(
            move |bounds, _, _| bounds_cell.set(Some(bounds)),
            |_, (), _, _| {},
        )
        .absolute()
        .size_full();
        let view = cx.weak_entity();
        let extra = (disp.user_takeover && self.frame.is_some())
            .then(|| Self::clipboard_actions(id, theme, cx).into_any_element());
        self.display(disp)
            .viewer(
                theme,
                extra,
                details,
                |screen| {
                    if self.frame.is_none() {
                        return screen;
                    }
                    screen
                        .track_focus(&self.focus_handle)
                        .on_mouse_down(MouseButton::Left, cx.listener(Self::on_screen_mouse_down))
                        .on_mouse_down(MouseButton::Right, cx.listener(Self::on_screen_mouse_down))
                        .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_screen_mouse_down))
                        .on_mouse_up(MouseButton::Left, cx.listener(Self::on_screen_mouse_up))
                        .on_mouse_up(MouseButton::Right, cx.listener(Self::on_screen_mouse_up))
                        .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_screen_mouse_up))
                        .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_screen_mouse_up))
                        .on_mouse_up_out(MouseButton::Right, cx.listener(Self::on_screen_mouse_up))
                        .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::on_screen_mouse_up))
                        .on_mouse_move(cx.listener(Self::on_screen_mouse_move))
                        .on_scroll(cx.listener(Self::on_screen_scroll))
                        .on_key_down(cx.listener(Self::on_screen_key_down))
                        .child(tracker)
                },
                move |action, window, cx| {
                    view.update(cx, |this, cx| {
                        if this.selected_id != Some(id) || this.peeking {
                            return;
                        }
                        this.handle_action(id, action, window, cx);
                    })
                    .ok();
                },
            )
            .into_any_element()
    }
    fn handle_action(
        &mut self,
        id: DisplayId,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.closing = action == Action::Close;
        match action {
            Action::TakeOver => {
                if self.core.ui_take_over(id).is_ok() {
                    window.focus(&self.focus_handle, cx);
                }
            }
            Action::Resume => {
                self.release_pressed_buttons();
                self.core.ui_hand_back(id).ok();
            }
            Action::Collapse => self.show_peek(window, cx),
            Action::Close | Action::Pause | Action::Review => {}
        }
        self.sync_displays(self.core.ui_snapshots(), window, cx);
    }

    fn clipboard_actions(id: DisplayId, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(
                viewer::circle(
                    "paste-clip",
                    "icons/clipboard-in.svg",
                    t("Copy to Display Clipboard", "复制到显示器剪贴板"),
                    theme,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.paste_host_clipboard(id, window, cx);
                })),
            )
            .child(
                viewer::circle(
                    "copy-clip",
                    "icons/clipboard-out.svg",
                    t("Copy to Computer Clipboard", "复制到本机剪贴板"),
                    theme,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.copy_display_clipboard(id, window, cx);
                })),
            )
    }
}
pub(super) fn pick_selected(
    displays: &[UiDisplaySnapshot],
    preferred: Option<DisplayId>,
) -> Option<DisplayId> {
    if let Some(id) = preferred
        && displays.iter().any(|d| d.id == id)
    {
        return Some(id);
    }
    displays
        .iter()
        .find(|d| d.help_reason.is_some())
        .or_else(|| displays.first())
        .map(|d| d.id)
}

pub(super) const fn map_mouse_button(button: MouseButton) -> Option<LinuxMouseButton> {
    match button {
        MouseButton::Left => Some(LinuxMouseButton::Left),
        MouseButton::Right => Some(LinuxMouseButton::Right),
        MouseButton::Middle => Some(LinuxMouseButton::Middle),
        MouseButton::Navigate(_) => None,
    }
}

pub(super) const fn gpui_mods(m: gpui::Modifiers) -> agent_screen_model::keychord::Modifiers {
    agent_screen_model::keychord::Modifiers {
        control: m.control,
        alt: m.alt,
        shift: m.shift,
        command: m.platform,
        function: false,
    }
}
