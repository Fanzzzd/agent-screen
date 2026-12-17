//! The phone Viewer's card: a title bar, the phone's screen and its dock,
//! with the side keys beside it.

mod header;
mod input;
mod keys;
mod picture;

use super::display::steps_view;
use super::layout::oriented_phone_sizes;
use super::notices::phone_stream_notice_banner;
use super::{PHONE_CONTROLS, PHONE_INSET, PHONE_RADIUS, Viewer, measure};
use crate::ui::theme::{self, Theme};
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Role, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

impl Viewer {
    pub(super) fn render_phone(
        &mut self,
        phone_id: &str,
        theme: &Theme,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        PHONE_CONTROLS.with(|c| c.borrow_mut().clear());
        let core = self.core.read(cx);
        let Some(phone) = core.phones.get(phone_id).cloned() else {
            return div().size_full().into_any_element();
        };
        let label = phone.label();
        let frame = phone
            .info
            .available
            .then(|| self.phone_streams.read(cx).frame(phone_id))
            .flatten();
        // Match the layout and input space to the live frame's aspect and
        // orientation: when the phone rotates to landscape while `wm size`
        // still reports portrait, `surface` fits the landscape frame, so
        // `content_rect` and `map_viewer_point` must follow it.
        // The screen's part of the frame: an iPhone's CoreDevice stream
        // pads it to whole coding blocks at the right and bottom.
        let frame_dims = frame
            .as_ref()
            .and_then(|f| theme::phone_frame_size(f, phone.info.screen_size));
        let (size, screen_size) = oriented_phone_sizes(
            frame_dims,
            phone.info.logical_size(),
            phone.info.screen_size,
        );
        let steps = if phone.takeover {
            phone.help_steps.clone()
        } else {
            Vec::new()
        };

        let header_row = self.phone_header(&phone, theme);
        let screen = self.phone_screen(&phone, frame, size, screen_size, theme, cx);
        let dock = self.phone_dock(&phone, theme);
        let stream_notice = self.active_phone_stream_notice(cx);
        let card = div()
            .id("viewer-phone")
            .role(Role::Group)
            .aria_label(SharedString::from(label))
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme.card)
            .border_1()
            .border_color(theme.card_border)
            .rounded(px(PHONE_RADIUS))
            // The one shadow: the window has none (`native::own_shadow`).
            .shadow(crate::ui::kit::Panel::Floating.shadows())
            .overflow_hidden()
            .child(measure("viewer-phone"))
            .child(header_row)
            .when(!steps.is_empty(), |d| d.child(steps_view(&steps, theme)))
            .when_some(stream_notice, |d, notice| {
                d.child(phone_stream_notice_banner(
                    phone.info.id.clone(),
                    notice,
                    theme,
                    &self.shell,
                    cx,
                ))
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .px(px(PHONE_INSET))
                    .child(screen),
            )
            .child(dock);
        self.with_side_keys(card, &phone, screen_size, theme)
    }
}
