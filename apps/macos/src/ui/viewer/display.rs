//! A display's Viewer card: header, access line, Help steps and the live
//! picture with its menu strip.

use super::controls::{HeaderParts, button, header};
use super::layout::content_rect;
use super::{HEADER_IN, IMAGE, INSET, RADIUS, SCREEN_RADIUS, SHEET_IN, SHEET_OUT, TITLES, Viewer};
use crate::i18n::t;
use crate::mac::viewer_input;
use crate::model::DisplayId;
use crate::ui::pointer;
use crate::ui::shell::{Shell, tell};
use crate::ui::status::{AccessLine, Kind, Status};
use crate::ui::theme::{self, Theme};
use gpui::{
    Animation, AnimationExt, Context, ElementInputHandler, Entity, FocusHandle, InteractiveElement,
    IntoElement, ObjectFit, ParentElement, Role, SharedString, StatefulInteractiveElement, Styled,
    WeakEntity, Window, canvas, div, prelude::FluentBuilder, px, surface, svg,
};
use std::cell::Cell;
use std::time::Instant;

impl Viewer {
    pub(super) fn render_display(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = *theme;
        let Some(id) = self.display else {
            return div().size_full().into_any_element();
        };
        let core = self.core.read(cx);
        let Some(display) = core.displays.get(id) else {
            return div().size_full().into_any_element();
        };
        let (status, waiting) =
            crate::ui::status::with_waits(core, id, Status::of(display, self.count, &theme));
        let label = crate::ui::peek::label(core, id);
        let agent = display.agent_name().to_string();
        // The Help Request's steps, for the user to follow while in control.
        let steps = if display.takeover {
            display
                .requests
                .help()
                .map(|(_, steps)| steps.to_vec())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let session_access = core.displays.access(id);
        let access = AccessLine::of(display, session_access);
        let instruction = session_access
            .and_then(|a| a.last.as_ref())
            .map(|i| i.text.clone());
        let size = (display.width, display.height);
        let pointer = (!display.takeover && !display.is_ended())
            .then_some(display.pointer)
            .flatten();
        let frame = self.streams.read(cx).frame(id);
        // Keys typed on the display go to its input method, if the user
        // has one, unless the sheet or a missing permission covers it. A
        // Review or Disconnected display's windows still take the user's
        // keys.
        let typing = display.user_operable()
            && self.sheet.is_none()
            && crate::mac::permissions::last().screen;
        let input = self.sync_typing(typing, window, cx);
        let status_line = self.status_line(&status, &agent, &theme);

        let aria = SharedString::from(label.clone());
        let header = header(
            HeaderParts {
                id,
                label: &label,
                recording: crate::mac::recording::is_recording(id),
                status: status_line,
                kind: status.kind,
                waiting,
                agent: &agent,
            },
            &theme,
            &self.shell,
        );
        let screen = self.screen(id, size, frame, pointer, input, &theme);
        let card = div()
            .id("viewer")
            .role(Role::Group)
            .aria_label(aria)
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.card)
            .border_1()
            .border_color(theme.card_border)
            .rounded(px(RADIUS))
            .child({
                let morphing = self.morphing;
                div().flex_none().child(header).with_animation(
                    gpui::ElementId::NamedInteger("header-in".into(), self.landed),
                    Animation::new(HEADER_IN),
                    move |header, t| header.opacity(if morphing { 0. } else { t }),
                )
            })
            .when_some(access, |d, access| {
                d.child(access_view(id, access, instruction, &theme, &self.shell))
            })
            .when(!steps.is_empty(), |d| d.child(steps_view(&steps, &theme)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .px(px(INSET))
                    .pb(px(INSET))
                    // Switching displays crossfades instead of swapping.
                    .child(div().size_full().child(screen).with_animation(
                        gpui::ElementId::NamedInteger("screen-in".into(), self.switches),
                        Animation::new(std::time::Duration::from_millis(200)),
                        gpui::Styled::opacity,
                    ))
                    .when_some(self.sheet.as_ref(), |d, sheet| {
                        d.child(self.sheet_view(sheet, &theme, cx).with_animation(
                            "sheet-in",
                            Animation::new(SHEET_IN).with_easing(gpui::ease_out_quint()),
                            gpui::Styled::opacity,
                        ))
                    })
                    .when(self.sheet.is_none(), |d| {
                        d.when_some(self.leaving.as_ref(), |d, sheet| {
                            d.child(self.sheet_view(sheet, &theme, cx).with_animation(
                                "sheet-out",
                                Animation::new(SHEET_OUT).with_easing(gpui::quadratic),
                                |sheet, t| sheet.opacity(1. - t),
                            ))
                        })
                    }),
            );
        // The card draws the one outline and the one shadow (`native::own_shadow`).
        theme::shadowed(RADIUS, card).into_any_element()
    }

    /// The line under the display's name: a drop hint, a Help reason in
    /// full on hover, or the status.
    fn status_line(&self, status: &Status, agent: &str, theme: &Theme) -> gpui::AnyElement {
        if self.drop_target {
            div()
                .text_size(px(12.))
                .text_color(theme.accent)
                .truncate()
                .child(tf!("Drop to give it to {agent}", "松手即交给 {agent}"))
                .into_any_element()
        } else if matches!(status.kind, Kind::Help | Kind::Takeover) {
            // The reason is the one line the user must read, through the
            // Takeover that answers it; one line can't hold a long one, so
            // it shows in full on hover.
            let reason = status.long.clone();
            div()
                .id("status")
                .min_w_0()
                .tooltip(move |_, cx| crate::ui::shell::hint(reason.clone(), cx))
                .tooltip_show_delay(crate::ui::shell::HINT_DELAY)
                .child(status.line(&status.long, 12.))
                .into_any_element()
        } else {
            status.line(&status.long, 12.).into_any_element()
        }
    }

    /// The image holds the keyboard while `typing`, so the user's input
    /// method composes there; otherwise the composition ends. Returns what
    /// the picture needs to take the keys.
    fn sync_typing(
        &mut self,
        typing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(FocusHandle, Entity<Self>)> {
        // A composition ends when the keys can't reach the image; the
        // Takeover's end drops it as it happens.
        if !typing && (self.marked.is_some() || viewer_input::marked().is_some()) {
            viewer_input::drop_composition();
        }
        if viewer_input::marked().is_none() {
            self.marked = None;
        }
        if typing && !self.typing.is_focused(window) {
            window.focus(&self.typing, cx);
        }
        typing.then(|| (self.typing.clone(), cx.entity()))
    }

    fn screen(
        &self,
        id: DisplayId,
        size: (f64, f64),
        frame: Option<core_video::pixel_buffer::CVPixelBuffer>,
        pointer: Option<crate::model::AgentPointer>,
        typing: Option<(FocusHandle, Entity<Self>)>,
        theme: &Theme,
    ) -> impl IntoElement {
        let flashing = self.flash_until.is_some_and(|t| t > Instant::now());
        let outline = if self.drop_target || flashing {
            Some((theme.accent, 4.))
        } else {
            None
        };
        let frame_pixels = crate::mac::click_diagnostics::enabled()
            .then(|| {
                frame
                    .as_ref()
                    .map(|f| [f.get_width_of_plane(0), f.get_height_of_plane(0)])
            })
            .flatten();
        let picture = match frame {
            Some(frame) => surface(frame)
                .object_fit(ObjectFit::Contain)
                .size_full()
                .into_any_element(),
            None => crate::ui::peek::waiting(id, 13.).into_any_element(),
        };
        // The native input monitor needs to know where the image is.
        // Without Screen Recording the picture stops; the notice over it
        // takes the clicks.
        let denied = !crate::mac::permissions::last().screen;
        // Posting input to an app needs Accessibility, the Viewer's too.
        let no_input = !crate::mac::permissions::last().accessibility;
        let blocked = self.sheet.is_some() || denied || no_input;
        let input = canvas(
            |_, _, _| {},
            move |bounds, (), window: &mut Window, cx| {
                if let Some((focus, viewer)) = typing {
                    window.handle_input(&focus, ElementInputHandler::new(bounds, viewer), cx);
                }
                let c = content_rect(bounds, size);
                IMAGE.with(|i| {
                    i.set(Some((
                        f32::from(c.origin.x - bounds.origin.x),
                        f32::from(c.origin.y - bounds.origin.y),
                        f32::from(c.size.width),
                    )));
                });
                let rect = [c.origin.x, c.origin.y, c.size.width, c.size.height]
                    .map(|v| f64::from(f32::from(v)));
                viewer_input::layout(Some(rect), blocked, frame_pixels);
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        div()
            .id("screen")
            .role(Role::Image)
            .aria_label(t("Display picture", "显示器画面"))
            .relative()
            .size_full()
            .rounded(px(SCREEN_RADIUS))
            .overflow_hidden()
            .bg(theme.screen_empty)
            .child(picture)
            .child(theme::round_corners(SCREEN_RADIUS, theme.card))
            // The capture leaves out the user's menu bar; the agent app's
            // own menus go in its place, where a click opens them.
            .when_some(IMAGE.with(Cell::get), |d, image| {
                d.child(menu_strip(
                    self.menu_bar.clone(),
                    image,
                    id,
                    size,
                    self.refused,
                    theme,
                ))
            })
            .child(pointer::layer(id, pointer, size, theme.accent))
            .when_some(outline, |d, (color, width)| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(SCREEN_RADIUS))
                        .border(px(width))
                        .border_color(color),
                )
            })
            .child(input)
            .when(denied, |d| {
                d.child(denied_notice(self.shell.clone(), theme))
            })
            .when(!denied && no_input, |d| {
                d.child(ax_notice(self.shell.clone(), theme))
            })
    }
}

/// Says the agent is recording the display to video.
pub(crate) fn recording_badge(theme: &Theme) -> gpui::Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.))
        .text_size(px(11.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(theme.red)
        .child(div().size(px(7.)).rounded_full().bg(theme.red))
        .child(t("Recording", "录制中"))
}

/// The session's Window Access under the header: what the agent may take
/// of the user's windows, whether a Takeover pauses it, and Revoke. The
/// words the agent relayed show on hover.
pub(super) fn access_view(
    id: DisplayId,
    access: AccessLine,
    instruction: Option<String>,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> gpui::Div {
    let shell = shell.clone();
    let color = if access.paused {
        theme.secondary
    } else {
        theme.orange
    };
    let hint = match instruction {
        Some(words) => tf!(
            "{}\nThe agent relayed: “{words}”",
            "{}\nagent 转达：“{words}”",
            access.long
        ),
        None => access.long.clone(),
    };
    div()
        .flex_none()
        // In line with the header's title.
        .pl(px(16.))
        .pr(px(12.))
        .pb(px(8.))
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .id("access")
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(4.))
                .text_size(px(12.))
                .text_color(color)
                .tooltip(move |_, cx| crate::ui::shell::hint(hint.clone(), cx))
                .tooltip_show_delay(crate::ui::shell::HINT_DELAY)
                .child(
                    svg()
                        .path("icons/give.svg")
                        .flex_none()
                        .size(px(12.))
                        .text_color(color),
                )
                .child(div().min_w_0().truncate().child(access.long)),
        )
        .child(button(
            "revoke-access",
            t("Revoke", "撤销授权").to_string(),
            None,
            None,
            theme,
            move |cx| tell(&shell, cx, move |shell, cx| shell.revoke_access(id, cx)),
        ))
}

/// The steps of the Help Request the user is answering, numbered, between
/// the header and the display. Not over the display: clicks there are the
/// user's input to it.
pub(super) fn steps_view(steps: &[String], theme: &Theme) -> gpui::Div {
    div()
        .flex_none()
        // In line with the header's title.
        .pl(px(16.))
        .pr(px(12.))
        .pb(px(8.))
        .flex()
        .flex_col()
        .gap(px(3.))
        .children(steps.iter().enumerate().map(|(index, step)| {
            div()
                .flex()
                .gap(px(6.))
                .text_size(px(12.))
                .child(
                    div()
                        .flex_none()
                        .w(px(14.))
                        .text_color(theme.accent)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(format!("{}.", index + 1)),
                )
                .child(div().min_w_0().text_color(theme.label).child(step.clone()))
        }))
}

/// Over the picture while Screen Recording is off.
pub(super) fn denied_notice(shell: WeakEntity<Shell>, theme: &Theme) -> impl IntoElement {
    div()
        .absolute()
        .inset_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .bg(theme.scrim)
        .child(
            div()
                .text_size(px(15.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(gpui::white())
                .child(t(
                    "Screen & System Audio Recording is off",
                    "录屏与系统录音权限已关闭",
                )),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(gpui::white().opacity(0.8))
                .child(t(
                    "The picture stopped updating, and the agent can’t take screenshots.",
                    "画面已停止更新，agent 也无法截图。",
                )),
        )
        .child(div().mt(px(6.)).child(button(
            "denied-fix",
            t("Fix Permissions…", "修复权限…").into(),
            None,
            Some(theme.accent),
            theme,
            move |cx| tell(&shell, cx, super::super::shell::Shell::open_setup),
        )))
}

/// Along the picture's top while Accessibility is off: the picture still
/// updates, but no click or key reaches the apps, the agent's or the
/// user's through the Viewer.
pub(super) fn ax_notice(shell: WeakEntity<Shell>, theme: &Theme) -> impl IntoElement {
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(12.))
        .py(px(8.))
        .bg(theme.scrim)
        .child(
            svg()
                .path("icons/alert.svg")
                .flex_none()
                .size(px(15.))
                .text_color(theme.orange),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.5))
                .text_color(gpui::white())
                .child(t(
                    "Accessibility is off. Clicks and typing don’t reach the apps.",
                    "辅助功能权限已关闭，点击和输入无法送达 app。",
                )),
        )
        .child(button(
            "ax-fix",
            t("Fix Permissions…", "修复权限…").into(),
            None,
            Some(theme.accent),
            theme,
            move |cx| tell(&shell, cx, super::super::shell::Shell::open_setup),
        ))
}

/// The display's front app menu bar, laid over the image's menu bar strip
/// at the strip's own size. Clicks on it reach the shell through the native
/// input monitor, which looks titles up with `title_at`.
/// The strip where macOS draws the user's menu bar, left out of the
/// picture. With an agent app in front it holds that app's menus; without,
/// it stays clear and turns red under the pointer, since nothing there can
/// be clicked. A click that reaches no menu flashes it red.
pub(super) fn menu_strip(
    bar: Option<crate::mac::menubar::Bar>,
    (left, top, width): (f32, f32, f32),
    id: DisplayId,
    size: (f64, f64),
    refused: u64,
    theme: &Theme,
) -> impl IntoElement {
    let empty = bar.is_none();
    #[expect(
        clippy::cast_possible_truncation,
        reason = "display sizes in points fit f32"
    )]
    let (scale, height) = {
        let scale = width / size.0 as f32;
        (scale, crate::mac::menubar_height(id) as f32 * scale)
    };
    let font = (13.0 * scale).max(8.0);
    TITLES.with(|t| t.borrow_mut().clear());
    let title = |index: usize, text: String, bold: bool| {
        div()
            .relative()
            .h_full()
            .flex()
            .items_center()
            .px(px(7.0 * scale))
            .rounded(px(4.0 * scale))
            .cursor(gpui::CursorStyle::Arrow)
            .hover(|s| s.bg(theme.control_hover))
            .when(bold, |d| d.font_weight(gpui::FontWeight::BOLD))
            .child(text)
            .child(
                canvas(
                    move |b, _, _| {
                        let rect = [b.origin.x, b.origin.y, b.size.width, b.size.height]
                            .map(|v| f64::from(f32::from(v)));
                        TITLES.with(|t| {
                            let mut t = t.borrow_mut();
                            if t.len() <= index {
                                t.resize(index + 1, [0.0; 4]);
                            }
                            t[index] = rect;
                        });
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
    };
    div()
        // Full width: in the first frame of a resize the image position is
        // the last paint's, and a strip only as wide as that would let the
        // user's menu bar show at the edge.
        .absolute()
        .left_0()
        .top(px(top))
        .w_full()
        .h(px(height))
        .flex()
        .items_center()
        .pl(px(left + 6.0 * scale))
        .pr(px(6.0 * scale))
        .group("menu-strip")
        .cursor(gpui::CursorStyle::OperationNotAllowed)
        .when(!empty, |d| d.bg(theme.menu_strip))
        .when(empty, |d| d.hover(|s| s.bg(theme.red.opacity(0.75))))
        .text_size(px(font))
        .text_color(theme.label)
        .overflow_hidden()
        // The first menu is the app's own, named in bold as on a Mac.
        .children(
            bar.map(|b| b.titles)
                .unwrap_or_default()
                .into_iter()
                .enumerate()
                .map(|(i, t)| title(i, t, i == 0)),
        )
        .when(empty, |d| {
            d.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(font.max(11.)))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(gpui::white())
                    .opacity(0.)
                    .group_hover("menu-strip", |s| s.opacity(1.))
                    .child(t(
                        "No menus here: no app is open on this display yet",
                        "此处无可用菜单：此显示器上尚无 app",
                    )),
            )
        })
        .when(refused > 0, |d| {
            d.child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(theme.red.opacity(0.9))
                    .with_animation(
                        gpui::ElementId::NamedInteger("menu-refused".into(), refused),
                        Animation::new(std::time::Duration::from_millis(600)),
                        |flash, t| flash.opacity(1. - t),
                    ),
            )
        })
}
