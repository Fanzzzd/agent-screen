//! Peek tiles: an Agent Display or Review Display as a live thumbnail with its status, and the shapes that grow it in and out.

use super::add::reminder;
use super::pills::{access_pill, wait_pills};
use super::{RESIZE, Remind, SPACING};
use crate::i18n::t;
use crate::model::DisplayId;
use crate::num::to_f32;
use crate::ui::kit;
use crate::ui::pointer;
use crate::ui::shell::{Shell, tell};
use crate::ui::status::{AccessLine, Status, Wait};
use crate::ui::theme::Theme;
use gpui::{
    AnimationExt, InteractiveElement, IntoElement, MouseButton, ParentElement, Role,
    StatefulInteractiveElement, Styled, WeakEntity, div, prelude::FluentBuilder, px, svg,
};

pub(crate) use agent_screen_ui::peek::thumb_height;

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
    pub(super) frame: Option<objc2_core_foundation::CFRetained<objc2_core_video::CVPixelBuffer>>,
    pub(super) size: (f64, f64),
}

/// For peekanim, in test builds: how far a tile has grown in, 0 to 1.
fn log_tile((kind, id): (&'static str, DisplayId), shown: f32) {
    if cfg!(debug_assertions) {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        tracing::debug!("peek {kind} {id} {shown} at {ms}");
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
    frame: Option<objc2_core_foundation::CFRetained<objc2_core_video::CVPixelBuffer>>,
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
    let thumb = thumb_height(width);
    let fit = (width / to_f32(size.0)).min(thumb / to_f32(size.1));
    let fit = (to_f32(size.0) * fit, to_f32(size.1) * fit);
    let select = shell.clone();
    let menu_shell = shell.clone();
    let dismiss = shell.clone();
    let revoke = shell.clone();
    let picture = kit::display_thumb(id, frame, fit, theme, theme.card, super::TILE_RADIUS, |d| {
        d.child(pointer::layer(id, pointer, size, theme.accent))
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
    });
    let badge = recording.then(|| {
        div()
            .id("recording-dot")
            .flex_none()
            .size(px(6.))
            .rounded_full()
            .bg(theme.red)
            .tooltip(|_, cx| kit::hint(t("Recording", "录制中"), cx))
            .into_any_element()
    });
    let description = if recording {
        tf!("{label}, Recording, {}", "{label}，录制中，{}", status.long)
    } else {
        tf!("{label}, {}", "{label}，{}", status.long)
    };
    let text = format!("{label}\n{}", status.long);
    agent_screen_ui::peek::tile(
        agent_screen_ui::peek::Tile {
            id: u64::from(id),
            label,
            status: status_line,
            badge,
            active,
            focused,
            width,
        },
        theme,
        picture,
        Some(
            hover_close(
                format!("close-{id}"),
                &group,
                t("Close Display", "关闭显示器"),
                move |cx| tell(&dismiss, cx, move |shell, cx| shell.dismiss(id, cx)),
            )
            .into_any_element(),
        ),
        move |_, cx| tell(&select, cx, move |shell, cx| shell.select(id, cx)),
    )
    .aria_label(description)
    .tooltip(move |_, cx| kit::hint(text.clone(), cx))
    .tooltip_show_delay(crate::ui::shell::TILE_HINT_DELAY)
    .on_mouse_down(MouseButton::Right, move |_, _, cx| {
        cx.stop_propagation();
        tell(&menu_shell, cx, move |shell, cx| {
            shell.display_menu(id, None, cx);
        });
    })
}

pub(super) fn hover_close(
    id: String,
    group: &str,
    label: &'static str,
    close: impl Fn(&mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
                                .id(gpui::ElementId::Name(id.clone().into()))
                                .role(Role::Button)
                                .aria_label(label)
                                .tooltip(move |_, cx| kit::hint(label, cx))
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
                                .group(id.clone())
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    close(cx);
                                })
                                .child(
                                    div()
                                        .size(px(17.))
                                        .rounded_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .bg(gpui::black().opacity(0.55))
                                        .group_hover(id, |s| {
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
