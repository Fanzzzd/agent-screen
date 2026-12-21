//! GPUI 0.3 Linux Desktop Viewer: live Wayland frame streaming, Viewer Pointer Portal,
//! Takeover / Hand-back controls, Help Request banner, and Takeover-gated clipboard sync.

#[path = "viewer_header.rs"]
mod header;

use super::i18n::t;
use super::portal::{KeyInput, PortalKeyAction, map_point, map_point_clamped, translate_key};
use super::theme::Theme;
use crate::core::Core;
use crate::core::ui_api::UiDisplaySnapshot;
use crate::linux::input::{InputCommand, MouseButton as LinuxMouseButton};
use agent_screen_model::model::DisplayId;
use gpui::{
    AnyElement, Bounds, ClipboardItem, Context, FocusHandle, Focusable, ImageFrame, ImageSource,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ObjectFit, ParentElement, Pixels, Render, RenderImage, ScrollDelta, ScrollEvent,
    Styled, StyledImage as _, Subscription, Task, Window, canvas, div, img,
    prelude::FluentBuilder as _, px,
};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

const FRAME_INTERVAL: Duration = Duration::from_millis(50);
const MOVE_THROTTLE: Duration = Duration::from_millis(16);
const PASSWORD_CHECK_EVERY: u32 = 20;

/// Interactive Desktop Viewer mirroring one Agent Display and forwarding user input.
pub(super) struct Viewer {
    core: Arc<Core>,
    rt: tokio::runtime::Handle,
    displays: Vec<UiDisplaySnapshot>,
    selected_id: Option<DisplayId>,
    frame: Option<Arc<RenderImage>>,
    frame_size: (u32, u32),
    screen_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    focus_handle: FocusHandle,
    last_move: Instant,
    password_focused: bool,
    status_notice: Option<String>,
    pressed_buttons: Vec<(DisplayId, u64, LinuxMouseButton)>,
    last_portal_pos: Option<(DisplayId, f64, f64)>,
    portal_tx: tokio::sync::mpsc::UnboundedSender<(DisplayId, u64, InputCommand)>,
    _focus_sub: Subscription,
    stream_task: Option<Task<()>>,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.release_pressed_buttons();
    }
}

impl Focusable for Viewer {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Viewer {
    pub(super) fn new(
        core: Arc<Core>,
        rt: tokio::runtime::Handle,
        initial_display: Option<DisplayId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let displays = core.ui_snapshots();
        let selected_id = pick_selected(&displays, initial_display);
        let focus_handle = cx.focus_handle();
        let focus_sub = cx.on_focus_out(&focus_handle, window, |this, _ev, _window, _cx| {
            this.release_pressed_buttons();
        });
        let (portal_tx, mut portal_rx) =
            tokio::sync::mpsc::unbounded_channel::<(DisplayId, u64, InputCommand)>();
        let portal_core = core.clone();
        rt.spawn(async move {
            while let Some((id, generation, cmd)) = portal_rx.recv().await {
                if let Err(err) = portal_core.ui_send_portal(id, generation, cmd).await {
                    tracing::debug!("portal input skipped for display {id}: {err}");
                }
            }
        });
        let stream_task = Self::start_stream(core.clone(), rt.clone(), window, cx);
        Self {
            core,
            rt,
            displays,
            selected_id,
            frame: None,
            frame_size: (0, 0),
            screen_bounds: Rc::new(Cell::new(None)),
            focus_handle,
            last_move: Instant::now()
                .checked_sub(MOVE_THROTTLE)
                .unwrap_or_else(Instant::now),
            password_focused: false,
            status_notice: None,
            pressed_buttons: Vec::new(),
            last_portal_pos: None,
            portal_tx,
            _focus_sub: focus_sub,
            stream_task: Some(stream_task),
        }
    }

    pub(super) fn select_display(
        &mut self,
        id: Option<DisplayId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.displays = self.core.ui_snapshots();
        let next = pick_selected(&self.displays, id.or(self.selected_id));
        if next != self.selected_id {
            self.release_pressed_buttons();
            self.clear_frame(window, cx);
            self.selected_id = next;
            self.password_focused = false;
        }
        cx.notify();
    }

    pub(super) fn sync_displays(
        &mut self,
        displays: Vec<UiDisplaySnapshot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.displays = displays;
        let next = pick_selected(&self.displays, self.selected_id);
        if next != self.selected_id {
            self.release_pressed_buttons();
            self.clear_frame(window, cx);
            self.selected_id = next;
            self.password_focused = false;
        } else if self.current_display().is_none_or(|d| !d.in_takeover) {
            self.pressed_buttons.clear();
        }
        cx.notify();
    }

    pub(super) fn prepare_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_pressed_buttons();
        self.stream_task = None;
        self.clear_frame(window, cx);
    }

    fn clear_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prev) = self.frame.take() {
            cx.drop_image(prev, Some(window));
        }
        self.frame_size = (0, 0);
    }

    fn current_display(&self) -> Option<&UiDisplaySnapshot> {
        let id = self.selected_id?;
        self.displays.iter().find(|d| d.id == id)
    }

    fn start_stream(
        core: Arc<Core>,
        rt: tokio::runtime::Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |view, cx| {
            let mut tick: u32 = 0;
            loop {
                let target = view
                    .update(cx, |this, _| {
                        this.current_display().map(|d| (d.id, d.in_takeover))
                    })
                    .ok()
                    .flatten();

                let Some((id, in_takeover)) = target else {
                    cx.background_executor()
                        .timer(Duration::from_millis(200))
                        .await;
                    continue;
                };

                let core_cap = core.clone();
                let frame_res = rt
                    .spawn_blocking(move || {
                        let raw = core_cap.ui_capture_frame(id)?;
                        let bgra = raw.to_bgra();
                        Ok::<_, anyhow::Error>((raw.width, raw.height, bgra))
                    })
                    .await;

                if let Ok(Ok((w, h, bgra))) = frame_res
                    && let Ok(frame) = ImageFrame::from_bgra(w, h, bgra, Duration::ZERO)
                {
                    let render = Arc::new(RenderImage::from_frames([frame]));
                    let alive = view.update_in(cx, |this, window, cx| {
                        if this.selected_id != Some(id) {
                            cx.drop_image(render, Some(window));
                            return;
                        }
                        if let Some(prev) = this.frame.replace(render) {
                            cx.drop_image(prev, Some(window));
                        } else {
                            tracing::info!(
                                display_id = id,
                                width = w,
                                height = h,
                                "Desktop Viewer received live frame"
                            );
                        }
                        this.frame_size = (w, h);
                        cx.notify();
                    });
                    if alive.is_err() {
                        break;
                    }
                }

                tick = tick.wrapping_add(1);
                if in_takeover && tick.is_multiple_of(PASSWORD_CHECK_EVERY) {
                    let core_pw = core.clone();
                    let is_pw = rt
                        .spawn(async move { core_pw.ui_focused_is_password(id).await })
                        .await
                        .unwrap_or(false);
                    view.update(cx, |this, cx| {
                        if this.selected_id == Some(id) && this.password_focused != is_pw {
                            this.password_focused = is_pw;
                            cx.notify();
                        }
                    })
                    .ok();
                }

                cx.background_executor().timer(FRAME_INTERVAL).await;
            }
        })
    }

    fn project_pointer(&self, pos: gpui::Point<Pixels>) -> Option<(DisplayId, bool, f64, f64)> {
        let disp = self.current_display()?;
        let bounds = self.screen_bounds.get()?;
        let container_w = f64::from(f32::from(bounds.size.width));
        let container_h = f64::from(f32::from(bounds.size.height));
        let local_x = f64::from(f32::from(pos.x - bounds.origin.x));
        let local_y = f64::from(f32::from(pos.y - bounds.origin.y));
        let (dx, dy) = map_point(
            container_w,
            container_h,
            local_x,
            local_y,
            disp.width,
            disp.height,
        )?;
        Some((disp.id, disp.in_takeover, dx, dy))
    }

    fn project_pointer_clamped(&self, pos: gpui::Point<Pixels>) -> Option<(DisplayId, f64, f64)> {
        let disp = self.current_display()?;
        let bounds = self.screen_bounds.get()?;
        let container_w = f64::from(f32::from(bounds.size.width));
        let container_h = f64::from(f32::from(bounds.size.height));
        let local_x = f64::from(f32::from(pos.x - bounds.origin.x));
        let local_y = f64::from(f32::from(pos.y - bounds.origin.y));
        let (dx, dy) = map_point_clamped(
            container_w,
            container_h,
            local_x,
            local_y,
            disp.width,
            disp.height,
        )?;
        Some((disp.id, dx, dy))
    }

    fn send_portal(&self, id: DisplayId, generation: u64, cmd: InputCommand) {
        self.portal_tx.send((id, generation, cmd)).ok();
    }

    fn release_pressed_buttons(&mut self) {
        let held = std::mem::take(&mut self.pressed_buttons);
        for (id, generation, button) in held {
            let (x, y) = self
                .last_portal_pos
                .filter(|(pos_id, _, _)| *pos_id == id)
                .map_or((0.0, 0.0), |(_, x, y)| (x, y));
            self.send_portal(
                id,
                generation,
                InputCommand::PortalButton {
                    x,
                    y,
                    button,
                    pressed: false,
                    modifiers: agent_screen_model::keychord::Modifiers::default(),
                },
            );
        }
    }

    fn release_button(
        &mut self,
        button: LinuxMouseButton,
        pos: gpui::Point<Pixels>,
        modifiers: gpui::Modifiers,
    ) {
        let held_entries: Vec<(DisplayId, u64)> = self
            .pressed_buttons
            .iter()
            .filter(|(_, _, b)| *b == button)
            .map(|(id, generation, _)| (*id, *generation))
            .collect();
        if held_entries.is_empty() {
            if let Some((id, _, x, y)) = self.project_pointer(pos)
                && let Some(generation) = self.core.ui_takeover_generation(id)
            {
                self.send_portal(
                    id,
                    generation,
                    InputCommand::PortalButton {
                        x,
                        y,
                        button,
                        pressed: false,
                        modifiers: gpui_mods(modifiers),
                    },
                );
            }
            return;
        }
        self.pressed_buttons.retain(|(_, _, b)| *b != button);
        let clamped = self.project_pointer_clamped(pos);
        for (id, generation) in held_entries {
            let (x, y) = clamped
                .filter(|(cid, _, _)| *cid == id)
                .map(|(_, x, y)| (x, y))
                .or_else(|| {
                    self.last_portal_pos
                        .filter(|(pid, _, _)| *pid == id)
                        .map(|(_, x, y)| (x, y))
                })
                .unwrap_or((0.0, 0.0));
            self.send_portal(
                id,
                generation,
                InputCommand::PortalButton {
                    x,
                    y,
                    button,
                    pressed: false,
                    modifiers: gpui_mods(modifiers),
                },
            );
        }
    }

    fn on_screen_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((id, _in_takeover, x, y)) = self.project_pointer(ev.position) else {
            return;
        };
        let Some(button) = map_mouse_button(ev.button) else {
            return;
        };
        window.focus(&self.focus_handle, cx);
        let generation = if let Some(generation) = self.core.ui_takeover_generation(id) {
            generation
        } else {
            let Ok(generation) = self.core.ui_take_over(id).inspect_err(|err| {
                tracing::warn!("takeover on viewer click failed: {err}");
            }) else {
                return;
            };
            self.displays = self.core.ui_snapshots();
            cx.notify();
            generation
        };
        self.last_portal_pos = Some((id, x, y));
        if !self.pressed_buttons.contains(&(id, generation, button)) {
            self.pressed_buttons.push((id, generation, button));
        }
        let modifiers = gpui_mods(ev.modifiers);
        self.send_portal(
            id,
            generation,
            InputCommand::PortalButton {
                x,
                y,
                button,
                pressed: true,
                modifiers,
            },
        );
    }

    fn on_screen_mouse_up(
        &mut self,
        ev: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let Some(button) = map_mouse_button(ev.button) else {
            return;
        };
        self.release_button(button, ev.position, ev.modifiers);
    }

    fn on_screen_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if self.last_move.elapsed() < MOVE_THROTTLE {
            return;
        }
        let Some((id, _, x, y)) = self.project_pointer(ev.position) else {
            return;
        };
        let Some(generation) = self.core.ui_takeover_generation(id) else {
            return;
        };
        self.last_move = Instant::now();
        self.last_portal_pos = Some((id, x, y));
        self.send_portal(
            id,
            generation,
            InputCommand::Move {
                x,
                y,
                modifiers: gpui_mods(ev.modifiers),
            },
        );
    }

    fn on_screen_scroll(
        &mut self,
        ev: &ScrollEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let Some((id, _, x, y)) = self.project_pointer(ev.position) else {
            return;
        };
        let Some(generation) = self.core.ui_takeover_generation(id) else {
            return;
        };
        let (dx, dy) = match ev.delta {
            ScrollDelta::Lines(p) => (f64::from(p.x), f64::from(p.y)),
            ScrollDelta::Pixels(p) => (
                f64::from(f32::from(p.x)) / 20.0,
                f64::from(f32::from(p.y)) / 20.0,
            ),
        };
        self.send_portal(
            id,
            generation,
            InputCommand::Scroll {
                x,
                y,
                delta_x: dx,
                delta_y: dy,
                modifiers: gpui_mods(ev.modifiers),
            },
        );
    }

    fn on_screen_key_down(
        &mut self,
        ev: &KeyDownEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let Some(disp) = self.current_display() else {
            return;
        };
        let id = disp.id;
        let Some(generation) = self.core.ui_takeover_generation(id) else {
            return;
        };
        let ks = &ev.keystroke;
        let action = translate_key(KeyInput {
            key: &ks.key,
            key_char: ks.key_char.as_deref(),
            modifiers: gpui_mods(ks.modifiers),
        });
        match action {
            Some(PortalKeyAction::Chord(chord)) => {
                self.send_portal(
                    id,
                    generation,
                    InputCommand::Key {
                        chords: vec![chord],
                    },
                );
            }
            Some(PortalKeyAction::Text(text)) => {
                self.send_portal(id, generation, InputCommand::TypeText { text });
            }
            None => {}
        }
    }

    fn paste_host_clipboard(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        let Some(generation) = self.core.ui_takeover_generation(id) else {
            return;
        };
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            self.status_notice = Some(t("Host clipboard is empty", "本机剪贴板为空").into());
            cx.notify();
            return;
        };
        let core = self.core.clone();
        self.rt.spawn(async move {
            if let Err(err) = core.ui_paste_to_display(id, generation, &text).await {
                tracing::warn!("paste host clipboard to display {id} failed: {err}");
            }
        });
        self.status_notice = Some(
            t(
                "Synced host clipboard to display",
                "已将本机剪贴板同步到隔离屏幕",
            )
            .into(),
        );
        cx.notify();
    }

    fn copy_display_clipboard(
        &mut self,
        id: DisplayId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(generation) = self.core.ui_takeover_generation(id) else {
            return;
        };
        let core = self.core.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |view, cx| {
            let result = rt
                .spawn(async move { core.ui_copy_from_display(id, generation).await })
                .await;
            view.update(cx, |this, cx| match result {
                Ok(Ok(Some(text))) => {
                    if !this.core.ui_is_same_takeover(id, generation) {
                        this.status_notice = Some(
                            t(
                                "Takeover ended before clipboard copy completed",
                                "接管已结束，已取消剪贴板复制",
                            )
                            .into(),
                        );
                        cx.notify();
                        return;
                    }
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    this.status_notice = Some(
                        t(
                            "Copied display clipboard to host",
                            "已将隔离屏幕剪贴板复制到本机",
                        )
                        .into(),
                    );
                    cx.notify();
                }
                Ok(Ok(None)) => {
                    this.status_notice =
                        Some(t("Display clipboard is empty", "隔离屏幕剪贴板为空").into());
                    cx.notify();
                }
                _ => {
                    this.status_notice = Some(
                        t("Could not read display clipboard", "读取隔离屏幕剪贴板失败").into(),
                    );
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn render_screen(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(disp) = self.current_display() else {
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(15.0))
                        .text_color(theme.label)
                        .child(t("No active Agent Displays", "当前没有运行中的 Agent 屏幕")),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.secondary)
                        .child(t(
                            "Agent Screen daemon is ready for MCP clients.",
                            "Agent Screen 守护进程已就绪，等待 MCP 客户端连接。",
                        )),
                )
                .into_any_element();
        };

        let bounds_cell = self.screen_bounds.clone();
        let tracker = canvas(
            move |bounds, _, _| {
                bounds_cell.set(Some(bounds));
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full();

        let frame_el: AnyElement = if let Some(ref frame) = self.frame {
            img(ImageSource::Render(frame.clone()))
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.0))
                .text_color(theme.secondary)
                .child(t("Waiting for first frame...", "正在等待首帧画面..."))
                .into_any_element()
        };

        let hint = if disp.in_takeover {
            t(
                "Viewer Pointer Portal active - mouse and keyboard forward to this display",
                "指针传送已启用，键鼠输入将直接发送到该隔离屏幕",
            )
        } else {
            t(
                "Click inside the screen to take over and interact directly",
                "点击画面任意位置即可立即接管并操作",
            )
        };

        div()
            .flex_1()
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .id("viewer-screen")
                    .track_focus(&self.focus_handle)
                    .relative()
                    .flex_1()
                    .rounded(px(12.0))
                    .overflow_hidden()
                    .bg(theme.screen_empty)
                    .border_1()
                    .border_color(if disp.in_takeover {
                        theme.green
                    } else {
                        theme.card_border
                    })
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
                    .child(frame_el),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(4.0))
                    .text_size(px(11.0))
                    .text_color(theme.secondary)
                    .child(hint)
                    .when(self.password_focused, |d| {
                        d.child(div().text_color(theme.orange).child(t(
                            "Password field focused (keystrokes private)",
                            "密码输入框已聚焦（按键严格保密）",
                        )))
                    })
                    .when_some(self.status_notice.as_ref(), |d, notice| {
                        d.child(div().text_color(theme.accent).child(notice.clone()))
                    }),
            )
            .into_any_element()
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::for_appearance(window.appearance());
        let help_banner = self
            .current_display()
            .and_then(|d| d.help_reason.clone())
            .map(|reason| {
                div()
                    .flex_none()
                    .px(px(14.0))
                    .py(px(8.0))
                    .bg(theme.asking_card)
                    .border_b_1()
                    .border_color(theme.asking_border)
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme.orange)
                            .child(t("Help Request:", "协助请求：")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.0))
                            .text_color(theme.label)
                            .truncate()
                            .child(reason),
                    )
            });

        div()
            .id("linux-viewer-root")
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.card)
            .text_color(theme.label)
            .child(self.render_header(&theme, cx))
            .children(help_banner)
            .child(self.render_screen(&theme, cx))
    }
}

fn pick_selected(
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

const fn map_mouse_button(button: MouseButton) -> Option<LinuxMouseButton> {
    match button {
        MouseButton::Left => Some(LinuxMouseButton::Left),
        MouseButton::Right => Some(LinuxMouseButton::Right),
        MouseButton::Middle => Some(LinuxMouseButton::Middle),
        MouseButton::Navigate(_) => None,
    }
}

const fn gpui_mods(m: gpui::Modifiers) -> agent_screen_model::keychord::Modifiers {
    agent_screen_model::keychord::Modifiers {
        control: m.control,
        alt: m.alt,
        shift: m.shift,
        command: m.platform,
        function: false,
    }
}
