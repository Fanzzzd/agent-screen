//! GPUI 0.3 Linux Desktop Viewer: live Wayland frame streaming, Viewer Pointer Portal,
//! Takeover / Hand-back controls, Help Request banner, and Takeover-gated clipboard sync.

#[path = "viewer_header.rs"]
mod header;
#[path = "resize.rs"]
mod resize;

use self::header::{gpui_mods, map_mouse_button, pick_selected};

use super::i18n::t;
use super::portal::{KeyInput, PortalKeyAction, map_point, map_point_clamped, translate_key};
use crate::core::Core;
use crate::core::ui_api::UiDisplaySnapshot;
use crate::linux::input::{InputCommand, MouseButton as LinuxMouseButton};
use agent_screen_model::model::DisplayId;
use agent_screen_ui::{desktop, theme_for_appearance};
use gpui::{
    Bounds, ClipboardItem, Context, FocusHandle, Focusable, ImageFrame, IntoElement, KeyDownEvent,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Render, RenderImage,
    ScrollDelta, ScrollEvent, Styled, Subscription, Task, Window, div,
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
    peeking: bool,
    restore_size: Option<gpui::Size<Pixels>>,
    closing: bool,
    thumbs: std::collections::HashMap<DisplayId, Arc<RenderImage>>,
    frame: Option<Arc<RenderImage>>,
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
        cx.observe_window_appearance(window, |_, _, cx| cx.notify())
            .detach();
        cx.observe_window_activation(window, |view: &mut Self, window, _| {
            if !window.is_window_active() {
                view.release_pressed_buttons();
            }
            view.core.notify_ui();
        })
        .detach();
        cx.on_release(|view: &mut Self, _| view.core.notify_ui())
            .detach();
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
            peeking: false,
            restore_size: None,
            closing: false,
            thumbs: std::collections::HashMap::new(),
            frame: None,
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
        self.peeking = false;
        if let Some(size) = self.restore_size.take()
            && resize::floating(window)
        {
            resize::restore(window, size);
        }
        for (_, thumb) in self.thumbs.drain() {
            cx.drop_image(thumb, Some(window));
        }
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
        self.thumbs.retain(|id, image| {
            if displays.iter().any(|d| d.id == *id) {
                true
            } else {
                cx.drop_image(image.clone(), Some(window));
                false
            }
        });
        self.displays = displays;
        if self.displays.is_empty()
            && let Some(size) = self.restore_size.take()
            && resize::floating(window)
        {
            resize::restore(window, size);
        }
        let next = pick_selected(&self.displays, self.selected_id);
        if next != self.selected_id {
            self.release_pressed_buttons();
            self.clear_frame(window, cx);
            self.selected_id = next;
            self.password_focused = false;
        } else if self.current_display().is_none_or(|d| !d.user_takeover) {
            self.pressed_buttons.clear();
            self.status_notice = None;
            self.password_focused = false;
        }
        cx.notify();
    }

    pub(super) fn prepare_close(&mut self) {
        self.release_pressed_buttons();
        self.stream_task = None;
        self.frame = None;
    }

    pub(super) fn show_peek(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_pressed_buttons();
        self.clear_frame(window, cx);
        if !self.peeking && !self.displays.is_empty() && resize::floating(window) {
            let size = window.viewport_size();
            let (width, height) = desktop::peek_size(self.displays.len(), size.width.into());
            self.restore_size = Some(size);
            window.resize(gpui::size(gpui::px(width), gpui::px(height)));
        }
        self.peeking = true;
        self.password_focused = false;
        cx.notify();
    }

    fn clear_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prev) = self.frame.take() {
            cx.drop_image(prev, Some(window));
        }
        self.status_notice = None;
        self.closing = false;
        self.screen_bounds.set(None);
    }

    fn current_display(&self) -> Option<&UiDisplaySnapshot> {
        let id = self.selected_id?;
        self.displays.iter().find(|d| d.id == id)
    }

    fn thumbnail(source: &Core, id: DisplayId) -> Option<ImageFrame> {
        let frame = source.ui_capture_frame(id).ok()?;
        let pixels = image::ImageBuffer::<image::Rgb<u8>, _>::from_raw(
            frame.width,
            frame.height,
            frame.rgb.as_slice(),
        )?;
        let (w, h) = if frame.width * 260 > frame.height * 416 {
            (416, (frame.height * 416 / frame.width).max(1))
        } else {
            ((frame.width * 260 / frame.height).max(1), 260)
        };
        let mut bgra = image::DynamicImage::ImageRgb8(image::imageops::thumbnail(&pixels, w, h))
            .into_rgba8()
            .into_raw();
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        ImageFrame::from_bgra(w, h, bgra, Duration::ZERO).ok()
    }

    fn store_thumbnail(
        &mut self,
        id: DisplayId,
        frame: ImageFrame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.peeking {
            return false;
        }
        if self.displays.iter().any(|d| d.id == id) {
            if let Some(old) = self
                .thumbs
                .insert(id, Arc::new(RenderImage::from_frames([frame])))
            {
                cx.drop_image(old, Some(window));
            }
            cx.notify();
        }
        true
    }

    fn start_stream(
        core: Arc<Core>,
        rt: tokio::runtime::Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |view, cx| {
            let mut tick: u32 = 0;
            let mut last_raw: Option<(DisplayId, Arc<crate::linux::RawFrame>)> = None;
            loop {
                let Ok(peek) = view.update(cx, |this, _| {
                    this.peeking
                        .then(|| this.displays.iter().map(|d| d.id).collect::<Vec<_>>())
                }) else {
                    break;
                };
                if let Some(ids) = peek {
                    last_raw = None;
                    for id in ids {
                        let source = core.clone();
                        if let Ok(Some(frame)) = rt
                            .spawn_blocking(move || Self::thumbnail(&source, id))
                            .await
                            && !view
                                .update_in(cx, |this, window, cx| {
                                    this.store_thumbnail(id, frame, window, cx)
                                })
                                .unwrap_or(false)
                        {
                            break;
                        }
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(400))
                        .await;
                    continue;
                }
                let target = view
                    .update(cx, |this, _| {
                        this.current_display()
                            .map(|d| (d.id, d.user_takeover, this.frame.is_some()))
                    })
                    .ok()
                    .flatten();

                let Some((id, in_takeover, has_frame)) = target else {
                    last_raw = None;
                    cx.background_executor()
                        .timer(Duration::from_millis(200))
                        .await;
                    continue;
                };

                let core_cap = core.clone();
                let prev = has_frame
                    .then(|| {
                        last_raw
                            .as_ref()
                            .filter(|(pid, _)| *pid == id)
                            .map(|(_, f)| f.clone())
                    })
                    .flatten();
                let frame_res = rt
                    .spawn_blocking(move || {
                        let raw = core_cap.ui_capture_frame(id)?;
                        if prev.as_deref().is_some_and(|p| p.same_pixels(&raw)) {
                            return Ok::<_, anyhow::Error>(None);
                        }
                        let bgra = raw.to_bgra();
                        Ok(Some((raw, bgra)))
                    })
                    .await;

                if let Ok(Ok(Some((raw, bgra)))) = frame_res
                    && let Ok(frame) =
                        ImageFrame::from_bgra(raw.width, raw.height, bgra, Duration::ZERO)
                {
                    let (w, h) = (raw.width, raw.height);
                    last_raw = Some((id, raw));
                    let render = Arc::new(RenderImage::from_frames([frame]));
                    let alive = view.update_in(cx, |this, window, cx| {
                        if this.peeking || this.selected_id != Some(id) {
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
                        if !this.peeking
                            && this
                                .current_display()
                                .is_some_and(|d| d.id == id && d.user_takeover)
                            && this.password_focused != is_pw
                        {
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
        self.frame.as_ref()?;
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

    /// The user's Takeover of `id`, started now if the agent has control or waits for
    /// Help: the first click or scroll takes over.
    fn user_takeover(&mut self, id: DisplayId, cx: &mut Context<Self>) -> Option<u64> {
        if let Some(generation) = self.core.ui_takeover_generation(id) {
            return Some(generation);
        }
        let generation = self
            .core
            .ui_take_over(id)
            .inspect_err(|err| tracing::warn!("takeover on viewer input failed: {err}"))
            .ok()?;
        self.displays = self.core.ui_snapshots();
        cx.notify();
        Some(generation)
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
        let Some(generation) = self.user_takeover(id, cx) else {
            return;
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

    fn on_screen_scroll(&mut self, ev: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, _, x, y)) = self.project_pointer(ev.position) else {
            return;
        };
        let Some(generation) = self.user_takeover(id, cx) else {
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
        if self.frame.is_none() || self.peeking {
            return;
        }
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

    fn paste_host_clipboard(&mut self, id: DisplayId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(generation) = self.core.ui_takeover_generation(id) else {
            return;
        };
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            self.status_notice = Some(t("Host clipboard is empty", "本机剪贴板为空").into());
            cx.notify();
            return;
        };
        let core = self.core.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |view, cx| {
            let result = rt
                .spawn(async move { core.ui_paste_to_display(id, generation, &text).await })
                .await;
            view.update(cx, |this, cx| {
                if this.peeking
                    || this.selected_id != Some(id)
                    || !this.core.ui_is_same_takeover(id, generation)
                {
                    return;
                }
                this.status_notice = Some(
                    if matches!(result, Ok(Ok(()))) {
                        t("Copied to display clipboard", "已复制到显示器剪贴板")
                    } else {
                        t("Could not write display clipboard", "写入显示器剪贴板失败")
                    }
                    .into(),
                );
                cx.notify();
            })
            .ok();
        })
        .detach();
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
            view.update(cx, |this, cx| {
                if this.peeking
                    || this.selected_id != Some(id)
                    || !this.core.ui_is_same_takeover(id, generation)
                {
                    return;
                }
                match result {
                    Ok(Ok(Some(text))) => {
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
                }
            })
            .ok();
        })
        .detach();
    }
}
impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme_for_appearance(window.appearance());
        let body = match self.current_display() {
            None => desktop::empty(
                &theme,
                t,
                "agent-screen-linux mcp",
                desktop::peek_tools(&theme, t("Hide Viewer", "隐藏 Viewer")),
            )
            .into_any_element(),
            Some(_) if self.peeking => self.peek(&theme, cx).into_any_element(),
            Some(d) => self.viewer(d, &theme, cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.window_bg())
            .text_color(theme.label)
            .child(body)
            .children(resize::floating(window).then(|| {
                div()
                    .absolute()
                    .inset_0()
                    .border_1()
                    .border_color(theme.card_border)
            }))
            .children(resize::handles(window))
    }
}
