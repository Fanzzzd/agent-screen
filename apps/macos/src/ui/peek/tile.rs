//! Peek tiles: an Agent Display or Review Display as a live thumbnail with its status, and the shapes that grow it in and out.

use super::add::reminder;
use super::pills::{access_pill, wait_pills};
use super::{LABEL_HEIGHT, RESIZE, Remind, SPACING, THUMB_HEIGHT, TILE_WIDTH};
use crate::i18n::t;
use crate::model::DisplayId;
use crate::ui::kit;
use crate::ui::pointer;
use crate::ui::shell::{Shell, tell};
use crate::ui::status::{AccessLine, Status, Wait};
use crate::ui::theme::to_f32;
use crate::ui::theme::{self, Theme};
use gpui::{
    AnimationExt, InteractiveElement, IntoElement, MouseButton, ObjectFit, ParentElement, Role,
    StatefulInteractiveElement, Styled, WeakEntity, div, prelude::FluentBuilder, px, surface, svg,
};

/// Thumbnail height for a tile width, at the 208×130 proportions.
pub(crate) fn thumb_height(tile: f32) -> f32 {
    tile * THUMB_HEIGHT / TILE_WIDTH
}

/// The card sliding to a new width inside Peek's window, which spans both
/// the card's old and new frames meanwhile: resizing the window itself
/// every frame costs WindowServer a new backing store each time, about
/// 40 ms a step, where GPUI redraws at the display's rate. Peek draws the
/// card's shadow itself, so it moves with the card in the same frame. Left
/// edge and width, in the window less its margin. Peek times it itself: a `with_animation` around
/// the card would put its id in every tile's element path, so the tiles'
/// own grow and shrink would start over when the slide ends.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Slide {
    pub from: (f32, f32),
    pub to: (f32, f32),
    pub started: std::time::Instant,
}

/// A tile's picture and words, kept for its shrinking out.
#[derive(Clone)]
pub(super) struct Look {
    pub(super) label: String,
    pub(super) status: Status,
    pub(super) frame: Option<core_video::pixel_buffer::CVPixelBuffer>,
    pub(super) size: (f64, f64),
}

/// For peekanim, in test builds: how far a tile has grown in, 0 to 1.
fn log_tile((kind, id): (&'static str, DisplayId), shown: f32) {
    if cfg!(debug_assertions) {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        log::debug!("peek {kind} {id} {shown} at {ms}");
    }
}

/// `content`, `width` wide, growing in from nothing, or shrinking out to
/// nothing, over `RESIZE`, as Peek's frame follows.
pub(super) fn grow(
    key: (&'static str, DisplayId),
    width: f32,
    entering: bool,
    content: impl IntoElement,
) -> impl IntoElement {
    div()
        .flex_none()
        .overflow_hidden()
        .child(content)
        .with_animation(
            gpui::ElementId::NamedInteger(key.0.into(), u64::from(key.1)),
            gpui::Animation::new(RESIZE).with_easing(gpui::ease_out_quint()),
            move |d, t| {
                let t = if entering { t } else { 1. - t };
                log_tile(key, t);
                // The gap beside it closes with it.
                d.w(px(width * t)).mr(px((t - 1.) * SPACING)).opacity(t)
            },
        )
}

#[expect(
    clippy::too_many_arguments,
    reason = "GPUI display tile builder takes display state, preview frame, geometry, and handlers"
)]
pub(super) fn tile(
    id: DisplayId,
    label: String,
    recording: bool,
    access: Option<AccessLine>,
    status: &Status,
    wait: Wait,
    frame: Option<core_video::pixel_buffer::CVPixelBuffer>,
    pointer: Option<crate::model::AgentPointer>,
    size: (f64, f64),
    active: bool,
    focused: bool,
    remind: Option<&Remind>,
    width: f32,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement {
    let group = format!("tile-{id}");
    let status_line = match remind {
        Some(remind) => div()
            .text_size(px(10.5))
            .text_color(theme.orange)
            .font_weight(gpui::FontWeight::MEDIUM)
            .truncate()
            .child(tf!("{} is here", "{}在这里", remind.app))
            .into_any_element(),
        None => status.line(&status.short, 10.5).into_any_element(),
    };
    let picture = match frame.filter(|_| crate::mac::permissions::last().screen) {
        Some(frame) => surface(frame)
            .object_fit(ObjectFit::Contain)
            .size_full()
            .into_any_element(),
        None => waiting(id, 10.5).into_any_element(),
    };
    // The thumbnail takes the display's shape inside the tile's box, so a
    // portrait display gets round corners and a ring of its own size.
    let thumb = thumb_height(width);
    let fit = (width / to_f32(size.0)).min(thumb / to_f32(size.1));
    let fit = (to_f32(size.0) * fit, to_f32(size.1) * fit);
    let select = shell.clone();
    let menu_shell = shell.clone();
    let dismiss = shell.clone();
    let revoke = shell.clone();
    // Open in the Viewer: a full ring. Reached with the arrow keys: a
    // fainter one.
    let ring = if active {
        theme.accent
    } else if focused {
        theme.accent.opacity(0.6)
    } else {
        gpui::transparent_black()
    };
    let ringed = active || focused;
    div()
        .id(gpui::ElementId::Integer(u64::from(id)))
        .group(group.clone())
        .role(Role::Button)
        .aria_label(if recording {
            tf!("{label}, Recording, {}", "{label}，录制中，{}", status.long)
        } else {
            tf!("{label}, {}", "{label}，{}", status.long)
        })
        .tooltip({
            let text = format!("{label}\n{}", status.long);
            move |_, cx| kit::hint(text.clone(), cx)
        })
        .tooltip_show_delay(crate::ui::shell::TILE_HINT_DELAY)
        .w(px(width))
        .flex()
        .flex_col()
        .active(|s| s.opacity(0.7))
        .on_mouse_down(MouseButton::Right, move |_, _, cx| {
            cx.stop_propagation();
            tell(&menu_shell, cx, move |shell, cx| {
                shell.display_menu(id, None, cx);
            });
        })
        .on_click(move |_, _, cx| tell(&select, cx, move |shell, cx| shell.select(id, cx)))
        .child(
            div()
                .w_full()
                .h(px(thumb))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .relative()
                        .w(px(fit.0))
                        .h(px(fit.1))
                        .rounded(px(9.))
                        .overflow_hidden()
                        .bg(theme.screen_empty)
                        .child(picture)
                        .child(theme::round_corners(9., theme.card))
                        .child(pointer::layer(id, pointer, size, theme.accent))
                        .when_some(remind, |d, remind| {
                            d.child(reminder(remind, size, fit, theme, shell))
                        })
                        .when(wait != Wait::None && remind.is_none(), |d| {
                            d.child(wait_pills(id, &wait, theme, shell))
                        })
                        // Keep the reminder's Take Back button, and the one
                        // that lets the agent continue, visible.
                        .when_some(
                            access.filter(|_| remind.is_none() && wait == Wait::None),
                            |d, access| d.child(access_pill(id, access, theme, revoke)),
                        )
                        // Hover and "currently open" both show as a ring.
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(px(9.))
                                .border(px(if ringed { 2. } else { 0. }))
                                .border_color(ring)
                                .when(!ringed, |ring| {
                                    ring.group_hover(group.clone(), |s| {
                                        s.border(px(1.5)).border_color(theme.label.opacity(0.55))
                                    })
                                }),
                        )
                        .child(close_button(id, &group, dismiss)),
                ),
        )
        .child(label_row(recording, label, group, status_line, theme))
}

/// The close button in a tile's corner, shown on hover.
fn close_button(
    id: DisplayId,
    group: &str,
    dismiss: WeakEntity<Shell>,
) -> gpui::Stateful<gpui::Div> {
    div()
                                .id(gpui::ElementId::Name(format!("close-{id}").into()))
                                .role(Role::Button)
                                .aria_label(t("Close Display", "关闭显示器"))
                                .tooltip(|_, cx| kit::hint(t("Close Display", "关闭显示器"), cx))
                                .tooltip_show_delay(kit::HINT_DELAY)
                                // A 17 pt disc in a 22 pt hit area.
                                .absolute()
                                .top(px(4.))
                                .right(px(4.))
                                .size(px(22.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .opacity(0.)
                                .group_hover(group.to_owned(), |s| s.opacity(1.))
                                .group(format!("close-{id}"))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    tell(&dismiss, cx, move |shell, cx| shell.dismiss(id, cx));
                                })
                                .child(
                                    div()
                                        .size(px(17.))
                                        .rounded_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .bg(gpui::black().opacity(0.55))
                                        .group_hover(format!("close-{id}"), |s| {
                                            s.bg(gpui::black().opacity(0.75))
                                        })
                                        .child(
                                            svg()
                                                .path("icons/close.svg")
                                                .size(px(9.))
                                                .text_color(gpui::white()),
                                        ),
                                )
}

/// Under a tile's picture: its name, a red dot while it is recorded, and
/// its status line.
fn label_row(
    recording: bool,
    label: String,
    group: String,
    status_line: gpui::AnyElement,
    theme: &Theme,
) -> gpui::Div {
    div()
        .h(px(LABEL_HEIGHT))
        .flex()
        .flex_col()
        .justify_center()
        .items_center()
        .gap(px(1.))
        .child(
            div()
                        .max_w_full()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        // Being recorded: a red dot, as in the Viewer, named
                        // in its tooltip and the tile's label.
                        .when(recording, |d| {
                            d.child(
                                div()
                                    .id("recording-dot")
                                    .flex_none()
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(theme.red)
                                    .tooltip(|_, cx| kit::hint(t("Recording", "录制中"), cx)),
                            )
                        })
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme.secondary)
                                .group_hover(group, |s| s.text_color(theme.label))
                                .child(label),
                        ),
        )
        .child(
            div()
                .max_w_full()
                .flex()
                .justify_center()
                .child(status_line),
        )
}

/// What stands where display `id`'s picture goes until a frame comes, or
/// while Screen Recording is off. A display that shares its unit number
/// with another isn't captured (`cg::unit_twin`); say so rather than wait.
pub(crate) fn waiting(id: DisplayId, size: f32) -> gpui::Div {
    let text = if !crate::mac::permissions::last().screen {
        // A frame from before would only look live; the Viewer this
        // opens offers the fix.
        t("Screen Recording is off", "录屏权限已关闭")
    } else if crate::mac::cg::unit_twin(id).is_some() {
        t(
            "macOS mixes this display up with another one, so its picture stays hidden",
            "macOS 把这块显示器和另一块混淆了，画面先隐藏",
        )
    } else {
        t("Waiting for picture…", "等待画面…")
    };
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .px(px(size))
        .text_center()
        .text_size(px(size))
        .text_color(gpui::white().opacity(0.85))
        .child(text)
}
