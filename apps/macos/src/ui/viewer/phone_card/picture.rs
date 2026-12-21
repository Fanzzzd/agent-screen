//! The phone's screen: the live picture, the connecting view or a Setup
//! view, with the agent's last touch over it.

use super::super::layout::content_rect;
use super::super::setup_view::{Controls, setup_view};
use super::super::{Viewer, measure};
use crate::i18n::t;
use crate::phone::setup::{SetupPlan, retry_button};
use crate::ui::kit::paint_corner_mask;
use crate::ui::theme::{self, Theme};
use agent_screen_model::phone::PhoneSession;
use gpui::{
    Bounds, Context, InteractiveElement, IntoElement, ParentElement, Role,
    StatefulInteractiveElement, Styled, Window, canvas, div, point, prelude::FluentBuilder, px,
};
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;

impl Viewer {
    /// The phone's screen. It sits straight on the card, inset on each
    /// side, with no well or border of its own: its rounded glass is the
    /// only edge between the picture and the card.
    pub(super) fn phone_screen(
        &mut self,
        phone: &PhoneSession,
        frame: Option<CFRetained<CVPixelBuffer>>,
        size: (f64, f64),
        screen_size: (u32, u32),
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let ratio = theme::phone_screen_ratio(phone.info.platform);
        let has_frame =
            phone.info.available && frame.is_some() && self.phone_setup_preview.is_none();
        let picture = if let Some(frame) = frame.filter(|_| has_frame) {
            self.setup_controls = Controls::default();
            Self::phone_picture(phone, frame)
        } else {
            let plan = self
                .phone_setup_preview
                .clone()
                .or_else(|| crate::phone::setup(&phone.info, self.phone_retrying))
                .unwrap_or_else(|| self.connecting_plan(phone));
            setup_view(self, &phone.info, plan, theme, cx).into_any_element()
        };
        let is_live = phone.owner.is_some();
        let in_takeover = phone.takeover;

        // Before a frame arrives, a faint well in the phone's own shape
        // holds the place of the picture.
        let well_color = theme.control;
        let well = canvas(
            |_, _, _| {},
            move |bounds, (), window: &mut Window, _| {
                let c = content_rect(bounds, size);
                let radius = theme::phone_screen_radius(ratio, c);
                window.paint_quad(gpui::fill(c, well_color).corner_radii(px(radius)));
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
                paint_corner_mask(window, c, theme::phone_screen_radius(ratio, c), card);
            },
        )
        .absolute()
        .inset_0();
        let screen = div()
            .id("phone-screen")
            .track_focus(&self.phone_focus)
            .role(if has_frame { Role::Image } else { Role::Group })
            .aria_label(t("Phone screen", "手机画面"))
            .relative()
            .size_full()
            .overflow_hidden()
            .when(!has_frame, |d| d.child(well))
            .child(picture)
            .when(has_frame, |d| d.child(overlay))
            .child(measure("phone-screen"));
        if has_frame {
            Self::with_phone_input(screen, phone, screen_size, cx)
        } else {
            screen
        }
    }

    fn phone_picture(phone: &PhoneSession, frame: CFRetained<CVPixelBuffer>) -> gpui::AnyElement {
        let screen = phone.info.screen_size;
        // What iOS leaves out of the stream on a locked phone (the
        // passcode keypad), from a screenshot, over the picture.
        let hidden = crate::phone::secure_overlay(&phone.info);
        canvas(
            |_, _, _| {},
            move |bounds, (), window: &mut Window, _| {
                if let Some(visible) = theme::phone_frame_size(&frame, screen) {
                    let c = content_rect(bounds, (f64::from(visible.0), f64::from(visible.1)));
                    theme::paint_phone_frame(window, c, &frame, visible);
                    if let Some(hidden) = &hidden {
                        theme::paint_phone_overlay(window, c, &hidden.shot.0, &hidden.rects);
                    }
                }
            },
        )
        .size_full()
        .into_any_element()
    }

    fn connecting_plan(&self, phone: &PhoneSession) -> SetupPlan {
        let busy = crate::phone::media_busy(&phone.info);
        let mut plan = if busy {
            SetupPlan::new(
                "ios-media-busy",
                t("iPhone screen paused", "iPhone 画面已暂停"),
            )
        } else {
            SetupPlan::new("connecting", t("Connecting to phone…", "正在连接手机画面…"))
        };
        if busy {
            plan.note = Some(
                t(
                    "The screen resumes when the microphone and camera are free.",
                    "麦克风和摄像头停止使用后，画面会自动恢复。",
                )
                .into(),
            );
        } else if crate::phone::caps(&phone.info).unlock_hint {
            plan.note = Some(t(
                "If the iPhone is locked, wake it with the side button or unlock it on the phone.",
                "如果 iPhone 已锁屏，请按侧键唤醒或在手机上解锁。",
            ).into());
        }
        plan.actions.push(retry_button(
            "connecting-reconnect",
            self.phone_retrying,
            false,
        ));
        plan
    }
}
