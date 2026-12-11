//! Peek's "+" tiles, and the Remind that shows where an app's windows are on a Review Display.

use super::{EMPTY_ADD_TILE, LABEL_HEIGHT, NARROW, SPACING, WIDE_ADD, thumb_height};
use crate::i18n::t;
use crate::model::{DisplayId, Rect, WindowTarget};
use crate::ui::kit;
use crate::ui::shell::{Shell, tell};
use crate::ui::theme::Theme;
use gpui::{
    AnimationExt, InteractiveElement, IntoElement, MouseButton, ParentElement, Role,
    StatefulInteractiveElement, Styled, WeakEntity, div, px, svg,
};
use std::time::Duration;

/// Where an app the user went to has its windows: Peek came down to show
/// it, and rings that display's tile and outlines the windows on it.
#[derive(Clone)]
pub struct Remind {
    pub display: DisplayId,
    pub app: String,
    /// The app's windows on the display, with their frames in the
    /// display's points.
    pub windows: Vec<(WindowTarget, Rect)>,
    /// Counts reminders, so each one's glow plays from its start.
    pub seq: u64,
}

/// The reminded app on a tile, `fit` big for a display `size` points: its
/// windows outlined, a ring that glows twice, and Take Back.
pub(super) fn reminder(
    remind: &Remind,
    size: (f64, f64),
    fit: (f32, f32),
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement {
    let scale = fit.0 / size.0 as f32;
    let orange = theme.orange;
    let outlines = remind.windows.iter().map(move |(_, frame)| {
        div()
            .absolute()
            .left(px(frame.x as f32 * scale))
            .top(px(frame.y as f32 * scale))
            .w(px(frame.width as f32 * scale))
            .h(px(frame.height as f32 * scale))
            .rounded(px(3.))
            .border(px(1.5))
            .border_color(orange)
    });
    let targets: Vec<WindowTarget> = remind.windows.iter().map(|(t, _)| *t).collect();
    let (display, shell) = (remind.display, shell.clone());
    let seq = remind.seq;
    div()
        .absolute()
        .inset_0()
        .children(outlines)
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(9.))
                .border(px(2.))
                .border_color(orange)
                // A glow that swells twice, then stays as a ring.
                .with_animation(
                    gpui::ElementId::NamedInteger("remind".into(), seq),
                    gpui::Animation::new(Duration::from_millis(2400)),
                    move |d, t| {
                        let swell = (t * 2. * std::f32::consts::TAU).cos() * -0.5 + 0.5;
                        d.shadow(vec![gpui::BoxShadow {
                            color: orange.opacity(0.85 * swell),
                            offset: gpui::point(px(0.), px(0.)),
                            blur_radius: px(4. + 10. * swell),
                            spread_radius: px(2. * swell),
                            inset: true,
                        }])
                    },
                ),
        )
        .child(
            div()
                .id(gpui::ElementId::Name(format!("take-back-{display}").into()))
                .role(Role::Button)
                .aria_label(t("Take Back", "取回"))
                .absolute()
                .bottom(px(6.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let targets = targets.clone();
                    tell(&shell, cx, move |shell, cx| {
                        shell.take_back_reminded(display, targets, cx)
                    });
                })
                .child(
                    div()
                        .px(px(10.))
                        .py(px(3.))
                        .rounded_full()
                        .bg(gpui::black().opacity(0.6))
                        .hover(|s| s.bg(gpui::black().opacity(0.8)))
                        .text_size(px(11.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(gpui::white())
                        .child(t("Take Back", "取回")),
                ),
        )
}

pub(super) fn add_tiles(
    narrow: bool,
    tile: f32,
    display_focused: bool,
    device_focused: bool,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement {
    let display_shell = shell.clone();
    let device_shell = shell.clone();
    let thumb = thumb_height(tile);
    if narrow {
        let narrow_btn =
            |id: &'static str,
             group: &'static str,
             label: &'static str,
             icon: &'static str,
             focused: bool,
             on_press: Box<dyn Fn(&mut gpui::App) + 'static>| {
                div()
                    .id(id)
                    .group(group)
                    .role(Role::Button)
                    .aria_label(label)
                    .tooltip(move |_, cx| kit::hint(label, cx))
                    .tooltip_show_delay(kit::HINT_DELAY)
                    .w_full()
                    .flex_1()
                    .rounded(px(9.))
                    .bg(theme.label.opacity(0.06))
                    .border(px(if focused { 2. } else { 0. }))
                    .border_color(theme.accent.opacity(0.6))
                    .group_hover(group, |s| {
                        s.border(px(1.5)).border_color(theme.label.opacity(0.55))
                    })
                    .active(|s| s.opacity(0.7))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(2.))
                    .on_click(move |_, _, cx| on_press(cx))
                    .child(
                        svg()
                            .path("icons/plus.svg")
                            .size(px(10.))
                            .text_color(theme.secondary)
                            .group_hover(group, |s| s.text_color(theme.label)),
                    )
                    .child(
                        svg()
                            .path(icon)
                            .size(px(13.))
                            .text_color(theme.secondary)
                            .group_hover(group, |s| s.text_color(theme.label)),
                    )
            };
        return div()
            .w(px(NARROW))
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .h(px(thumb))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(narrow_btn(
                        "add",
                        "add",
                        t("New Display", "新建显示器"),
                        "icons/display.svg",
                        display_focused,
                        Box::new(move |cx| {
                            tell(&display_shell, cx, |shell, cx| shell.create_display(cx))
                        }),
                    ))
                    .child(narrow_btn(
                        "add-device",
                        "add-device",
                        t("Add Device", "添加设备"),
                        "icons/phone.svg",
                        device_focused,
                        Box::new(move |cx| {
                            tell(&device_shell, cx, |shell, cx| shell.open_device_card(cx))
                        }),
                    )),
            )
            .child(div().h(px(LABEL_HEIGHT)));
    }
    let wide_card = |id: &'static str,
                     group: &'static str,
                     label: &'static str,
                     hint: &'static str,
                     icon: &'static str,
                     focused: bool,
                     on_press: Box<dyn Fn(&mut gpui::App) + 'static>| {
        div()
            .id(id)
            .group(group)
            .role(Role::Button)
            .aria_label(label)
            .w(px(EMPTY_ADD_TILE))
            .flex()
            .flex_col()
            .active(|s| s.opacity(0.7))
            .on_click(move |_, _, cx| on_press(cx))
            .child(
                div()
                    .w_full()
                    .h(px(thumb))
                    .rounded(px(9.))
                    .bg(theme.label.opacity(0.06))
                    .border(px(if focused { 2. } else { 0. }))
                    .border_color(theme.accent.opacity(0.6))
                    .group_hover(group, |s| {
                        s.border(px(1.5)).border_color(theme.label.opacity(0.55))
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                svg()
                                    .path("icons/plus.svg")
                                    .size(px(14.))
                                    .text_color(theme.secondary)
                                    .group_hover(group, |s| s.text_color(theme.label)),
                            )
                            .child(
                                svg()
                                    .path(icon)
                                    .size(px(18.))
                                    .text_color(theme.secondary)
                                    .group_hover(group, |s| s.text_color(theme.label)),
                            ),
                    )
                    .child(
                        div()
                            .px(px(10.))
                            .text_center()
                            .text_size(px(10.5))
                            .text_color(theme.secondary)
                            .child(hint),
                    ),
            )
            .child(
                div()
                    .h(px(LABEL_HEIGHT))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.secondary)
                    .group_hover(group, |s| s.text_color(theme.label))
                    .child(label),
            )
    };
    div()
        .w(px(WIDE_ADD))
        .flex()
        .gap(px(SPACING))
        .child(wide_card(
            "add",
            "add",
            t("New Display", "新建显示器"),
            t("Agents create their own too.", "Agent 也会自己创建显示器。"),
            "icons/display.svg",
            display_focused,
            Box::new(move |cx| tell(&display_shell, cx, |shell, cx| shell.create_display(cx))),
        ))
        .child(wide_card(
            "add-device",
            "add-device",
            t("Add Device", "添加设备"),
            t(
                "iPhone, Android, or Simulator.",
                "iPhone、Android 或模拟器。",
            ),
            "icons/phone.svg",
            device_focused,
            Box::new(move |cx| tell(&device_shell, cx, |shell, cx| shell.open_device_card(cx))),
        ))
}
