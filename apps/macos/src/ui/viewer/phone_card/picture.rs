//! The phone's screen: the live picture, the connecting view or a Setup
//! view, with the agent's last touch over it.

use super::super::layout::content_rect;
use super::super::setup_view::{setup_button, setup_view};
use super::super::{Viewer, measure};
use crate::i18n::t;
use crate::phone::setup::SetupPlan;
use crate::ui::theme::{self, Theme};
use agent_screen_model::phone::PhoneSession;
use core_video::pixel_buffer::CVPixelBuffer;
use gpui::{
    Bounds, Context, InteractiveElement, IntoElement, ParentElement, Role,
    StatefulInteractiveElement, Styled, Window, canvas, div, point, prelude::FluentBuilder, px,
    svg,
};

impl Viewer {
    /// The phone's screen. It sits straight on the card, inset on each
    /// side, with no well or border of its own: its rounded glass is the
    /// only edge between the picture and the card.
    pub(super) fn phone_screen(
        &self,
        phone: &PhoneSession,
        frame: Option<CVPixelBuffer>,
        size: (f64, f64),
        screen_size: (u32, u32),
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let ratio = theme::phone_screen_ratio(phone.info.platform);
        // `setup_view` sets the code again when a Setup screen renders.
        self.active_setup_code.set(None);
        let setup_preview = self.phone_setup_preview.clone();
        let has_frame = phone.info.available && frame.is_some() && setup_preview.is_none();
        let picture = self.phone_picture(phone, frame, setup_preview, theme);
        let is_live = phone.owner.is_some();
        let in_takeover = phone.takeover;

        // Before a frame arrives, a faint well in the phone's own shape
        // holds the place of the picture.
        let well_color = theme.control;
        let well = canvas(
            |_, _, _| {},
            move |bounds, (), window: &mut Window, _| {
                let c = content_rect(bounds, size);
                theme::paint_phone_shape(
                    window,
                    c,
                    theme::phone_screen_radius(ratio, c),
                    well_color,
                );
            },
        )
        .absolute()
        .inset_0();

        // Measures where the picture sits for input, rounds its corners in
        // the card's color (a surface only clips to rectangles), and draws
        // the agent's last touch. All on the fitted picture, not the box,
        // so a window a point off the phone's aspect leaks no corner.
        let pointer = (!in_takeover && is_live).then_some(phone.pointer).flatten();
        let phone_rect_measure = self.phone_rect.clone();
        let (card, accent) = (theme.card, theme.accent);
        let overlay = canvas(
            |_, _, _| {},
            move |bounds, (), window: &mut Window, _| {
                let c = content_rect(bounds, size);
                phone_rect_measure.set(Some((
                    f32::from(c.origin.x),
                    f32::from(c.origin.y),
                    f32::from(c.size.width),
                    f32::from(c.size.height),
                )));
                if has_frame {
                    theme::paint_phone_corners(
                        window,
                        c,
                        theme::phone_screen_radius(ratio, c),
                        card,
                    );
                }
                if let Some(pt) = pointer {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_precision_loss,
                        reason = "phone pixels and points fit f32"
                    )]
                    let (x, y) = (
                        f32::from(c.origin.x)
                            + (pt.x as f32 / screen_size.0.max(1) as f32) * f32::from(c.size.width),
                        f32::from(c.origin.y)
                            + (pt.y as f32 / screen_size.1.max(1) as f32)
                                * f32::from(c.size.height),
                    );
                    let dot = Bounds::new(
                        point(px(x - 10.), px(y - 10.)),
                        gpui::size(px(20.), px(20.)),
                    );
                    window.paint_quad(
                        gpui::fill(dot, accent.opacity(0.32))
                            .corner_radii(px(10.))
                            .border_widths(px(2.))
                            .border_color(accent),
                    );
                }
            },
        )
        .absolute()
        .inset_0();
        let screen = div()
            .id("phone-screen")
            .track_focus(&self.phone_focus)
            .role(Role::Image)
            .aria_label(t("Phone screen", "手机画面"))
            .relative()
            .size_full()
            .overflow_hidden()
            .when(!has_frame, |d| d.child(well))
            .child(picture)
            .when(has_frame, |d| d.child(overlay))
            .child(measure("phone-screen"));
        Self::with_phone_input(screen, phone, screen_size, cx)
    }

    /// The live picture, the connecting view, or a Setup view.
    fn phone_picture(
        &self,
        phone: &PhoneSession,
        frame: Option<CVPixelBuffer>,
        setup_preview: Option<SetupPlan>,
        theme: &Theme,
    ) -> gpui::AnyElement {
        match frame {
            _ if setup_preview.is_some() => setup_view(
                &phone.info,
                self.phone_retrying,
                setup_preview,
                &self.active_setup_code,
                theme,
                &self.shell,
            )
            .into_any_element(),
            Some(frame) if phone.info.available => {
                let screen = phone.info.screen_size;
                // What iOS leaves out of the stream on a locked phone (the
                // passcode keypad), from a screenshot, over the picture.
                let hidden = crate::phone::secure_overlay(&phone.info);
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window: &mut Window, _| {
                        if let Some(visible) = theme::phone_frame_size(&frame, screen) {
                            let c =
                                content_rect(bounds, (f64::from(visible.0), f64::from(visible.1)));
                            theme::paint_phone_frame(window, c, &frame, visible);
                            if let Some(hidden) = &hidden {
                                theme::paint_phone_overlay(
                                    window,
                                    c,
                                    &hidden.shot.0,
                                    &hidden.rects,
                                );
                            }
                        }
                    },
                )
                .size_full()
                .into_any_element()
            }
            None if phone.info.available => self.connecting_view(phone, theme).into_any_element(),
            // Whenever `!phone.info.available`, always show `setup_view` even if
            // a stale frame was cached before the disconnect, so Reconnect and
            // setup actions stay immediately reachable (#378).
            _ => setup_view(
                &phone.info,
                self.phone_retrying,
                None,
                &self.active_setup_code,
                theme,
                &self.shell,
            )
            .into_any_element(),
        }
    }

    /// A live phone with no frame yet: connecting, or busy with a call.
    fn connecting_view(&self, phone: &PhoneSession, theme: &Theme) -> gpui::Div {
        let reconnect_id = phone.info.id.clone();
        // During a call the iPhone refuses its screen's stream.
        let media_busy = crate::phone::media_busy(&phone.info);
        let show_unlock_hint = crate::phone::caps(&phone.info).unlock_hint && !media_busy;
        div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .px(px(24.))
                .child(
                    svg()
                        .path("icons/phone.svg")
                        .size(px(26.))
                        .text_color(theme.secondary),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.secondary)
                        .text_center()
                        .child(if media_busy {
                            t(
                                "The iPhone’s microphone or camera is in use, as during a call. Its screen shows again once they are free.",
                                "iPhone 的麦克风或摄像头正在使用中（例如通话），空闲后画面自动恢复。",
                            )
                        } else {
                            t("Connecting to phone…", "正在连接手机画面…")
                        }),
                )
                .when(show_unlock_hint, |d| {
                    d.child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.secondary)
                            .text_center()
                            .child(t(
                                "If the iPhone is locked, press Power / Lock on the right or unlock on the phone.",
                                "如果 iPhone 已锁屏，可点击右侧“电源 / 锁屏”键唤醒或在手机上解锁。",
                            )),
                    )
                })
                .child(
                    div().w(px(140.)).pt(px(4.)).child(setup_button(
                        "connecting-reconnect",
                        t("Reconnect", "重新连接"),
                        false,
                        false,
                        theme,
                        move |shell, cx| shell.reconnect_phone(reconnect_id.clone(), cx),
                        self.shell.clone(),
                    )),
                )
    }
}
