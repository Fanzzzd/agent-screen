//! Non-focus-stealing Peek overlay using `zwlr_layer_shell_v1` (`WindowKind::LayerShell`).
//!
//! Configured with `KeyboardInteractivity::None` on `Layer::Top` anchored to the
//! top-right corner so host Wayland compositors (Sway, KDE Plasma, Hyprland, labwc)
//! never move keyboard focus away from the user's active window. On compositors
//! without layer-shell support (such as vanilla GNOME), opening fails cleanly with
//! `LayerShellNotSupportedError` and the coordinator degrades to notifications and tray.

use super::i18n::t;
use crate::core::ui_api::UiDisplaySnapshot;
use agent_screen_model::model::DisplayId;
use agent_screen_ui::{elevation, theme_for_appearance};
use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
use gpui::{
    App, AppContext as _, Context, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement, Render, Styled, Task, Window, WindowBackgroundAppearance, WindowBounds,
    WindowHandle, WindowKind, WindowOptions, div, px, size, svg,
};
use tokio::sync::mpsc::UnboundedSender;

pub(super) const OVERLAY_WIDTH: f32 = 296.0;
pub(super) const OVERLAY_HEIGHT: f32 = 88.0;

/// Compact non-focus-stealing HUD showing live Agent Display status.
pub(super) struct PeekOverlay {
    displays: Vec<UiDisplaySnapshot>,
    on_open_viewer: UnboundedSender<Option<DisplayId>>,
}

impl PeekOverlay {
    pub(super) fn new(
        displays: Vec<UiDisplaySnapshot>,
        on_open_viewer: UnboundedSender<Option<DisplayId>>,
    ) -> Self {
        Self {
            displays,
            on_open_viewer,
        }
    }

    pub(super) fn update_displays(
        &mut self,
        displays: Vec<UiDisplaySnapshot>,
        cx: &mut Context<Self>,
    ) {
        self.displays = displays;
        cx.notify();
    }

    fn primary_display(&self) -> Option<&UiDisplaySnapshot> {
        self.displays
            .iter()
            .find(|d| d.help_reason.is_some())
            .or_else(|| self.displays.iter().find(|d| d.in_takeover))
            .or_else(|| self.displays.first())
    }
}

impl Render for PeekOverlay {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme_for_appearance(window.appearance());
        let Some(primary) = self.primary_display() else {
            return div().size_full();
        };

        let target_id = primary.id;
        let count = self.displays.len();
        let has_help = primary.help_reason.is_some();
        let in_takeover = primary.in_takeover;

        let (bg, border, accent_color, icon_path) = if has_help {
            (
                theme.asking_card,
                theme.asking_border,
                theme.orange,
                Some("icons/alert.svg"),
            )
        } else if in_takeover {
            (
                theme.card,
                theme.accent,
                theme.accent,
                Some("icons/hand.svg"),
            )
        } else {
            (theme.card, theme.card_border, theme.accent, None)
        };

        let heading = if count == 1 {
            primary.label.clone()
        } else {
            format!("{} ({count})", primary.label)
        };
        let subtitle = if let Some(ref reason) = primary.help_reason {
            reason.lines().next().unwrap_or_default().to_owned()
        } else if in_takeover {
            t(
                "You are in control · Click to open",
                "已接管 · 点击打开 Viewer",
            )
            .to_string()
        } else {
            t("Agent working · Open Peek", "Agent 运行中 · 打开 Peek").to_string()
        };

        let tx = self.on_open_viewer.clone();
        let hover_bg = if has_help {
            theme.asking_card
        } else {
            theme.elevated_card()
        };
        div().size_full().p(px(10.0)).child(
            div()
                .size_full()
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(16.0))
                .bg(bg)
                .hover(move |s| s.bg(hover_bg))
                .border_1()
                .border_color(border)
                .shadow(elevation::card())
                .flex()
                .items_center()
                .gap(px(10.0))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, _, _| {
                    tx.send((has_help || in_takeover).then_some(target_id)).ok();
                })
                .child(if let Some(icon_path) = icon_path {
                    div()
                        .flex_none()
                        .size(px(28.0))
                        .rounded(px(8.0))
                        .bg(accent_color.opacity(0.16))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            svg()
                                .path(icon_path)
                                .size(px(15.0))
                                .text_color(accent_color),
                        )
                        .into_any_element()
                } else {
                    gpui::img(agent_screen_ui::app_icon())
                        .size(px(28.0))
                        .flex_none()
                        .into_any_element()
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.label)
                                .truncate()
                                .child(heading),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.secondary)
                                .truncate()
                                .child(subtitle),
                        ),
                ),
        )
    }
}

/// Attempt to open the non-focus-stealing `LayerShell` Peek overlay.
/// Returns `Err` cleanly on GNOME / X11 without opening a focus-stealing toplevel.
pub(super) fn open_layer_shell_overlay(
    displays: Vec<UiDisplaySnapshot>,
    on_open_viewer: UnboundedSender<Option<DisplayId>>,
    cx: &mut App,
) -> Task<anyhow::Result<WindowHandle<PeekOverlay>>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::new(
            gpui::point(px(0.0), px(0.0)),
            size(px(OVERLAY_WIDTH), px(OVERLAY_HEIGHT)),
        ))),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::LayerShell(LayerShellOptions {
            namespace: "agent-screen-peek".into(),
            layer: Layer::Top,
            anchor: Anchor::TOP | Anchor::RIGHT,
            exclusive_zone: None,
            exclusive_edge: None,
            margin: Some((px(12.0), px(12.0), px(0.0), px(0.0))),
            keyboard_interactivity: KeyboardInteractivity::None,
        }),
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some("agent-screen-peek".into()),
        ..Default::default()
    };
    cx.open_window(options, |window, cx| {
        cx.new(|cx| {
            cx.observe_window_appearance(window, |_, _, cx| cx.notify())
                .detach();
            PeekOverlay::new(displays, on_open_viewer)
        })
    })
}
