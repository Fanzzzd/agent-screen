use super::{Viewer, WIDTH};
use crate::i18n::t;
use crate::model::DisplayId;
use crate::ui::kit;
use crate::ui::peek;
use crate::ui::shell::{Dismissal, tell};
use crate::ui::status::Status;
use crate::ui::theme::Theme;
use crate::ui::viewer::INSET;
use gpui::{
    AnyElement, App, FontWeight, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};

const THUMB: f32 = WIDTH - 3. * INSET;
const HEIGHT: f32 = THUMB * 10. / 16.;
const CORNER: f32 = 8.;
pub(super) const PAD: f32 = 7.;

fn tile(
    id: DisplayId,
    title: String,
    selected: bool,
    theme: &Theme,
    picture: impl IntoElement,
    status: &Status,
    close: impl Fn(&mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let hint = format!("{title}\n{}", status.long);
    let group = format!("viewer-display-{id}");
    let bg = if selected {
        theme.card.blend(theme.sidebar_selected)
    } else {
        theme.card
    };
    let outset = if selected { 2. } else { 0. };
    let outline = div()
        .absolute()
        .top(px(-outset))
        .left(px(-outset))
        .w(px(THUMB + 2. * outset))
        .h(px(HEIGHT + 2. * outset))
        .rounded(px(CORNER + outset))
        .when(selected, |d| d.border_2().border_color(theme.accent))
        .when(!selected, |d| {
            d.border_1()
                .border_color(theme.card_border)
                .group_hover(group.clone(), |s| s.border_color(theme.label.opacity(0.55)))
        });
    div()
        .id(("viewer-display", id))
        .role(Role::Button)
        .group(group.clone())
        .aria_label(SharedString::from(hint.clone()))
        .aria_selected(selected)
        .tooltip(move |_, cx| kit::hint(hint.clone(), cx))
        .tooltip_show_delay(kit::HINT_DELAY)
        .flex_none()
        .flex()
        .flex_col()
        .items_center()
        .w(px(THUMB + 2. * PAD))
        .p(px(PAD))
        .rounded(px(CORNER + PAD))
        .bg(bg)
        .active(|s| s.opacity(0.8))
        .child(
            div()
                .relative()
                .w(px(THUMB))
                .h(px(HEIGHT))
                .rounded(px(CORNER))
                .bg(theme.card.blend(theme.sidebar))
                .child(picture)
                .child(kit::corner_mask(CORNER, bg))
                .child(outline)
                .child(kit::corner_close(
                    format!("viewer-close-{id}"),
                    peek::close_label(&title),
                    close,
                )),
        )
        .child(
            div()
                .mt(px(7.))
                .w_full()
                .text_center()
                .truncate()
                .line_height(px(16.))
                .text_size(px(12.))
                .text_color(if selected {
                    theme.label
                } else {
                    theme.label.opacity(0.79)
                })
                .group_hover(group, |s| s.text_color(theme.label))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .child(title),
        )
        .child(
            div()
                .w_full()
                .flex()
                .justify_center()
                .mt(px(1.))
                .line_height(px(15.))
                .child(status.line(&status.short, 11.)),
        )
}

impl Viewer {
    pub(in crate::ui::viewer) fn sidebar_view(
        &self,
        shown: DisplayId,
        theme: &Theme,
        cx: &App,
    ) -> Option<impl IntoElement + use<>> {
        if self.sidebar.displays.is_empty() {
            return None;
        }
        let sidebar = div()
            .id("viewer-sidebar")
            .role(Role::Group)
            .aria_label(t("Agent Displays", "Agent 显示器"))
            .w(px(WIDTH + INSET))
            .mr(px(-INSET))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.))
            .pt(px(INSET))
            .overflow_y_scroll()
            .track_scroll(&self.sidebar.scroll)
            .children(self.sidebar_tiles(shown, theme, cx));
        Some(sidebar)
    }

    fn sidebar_tiles(&self, shown: DisplayId, theme: &Theme, cx: &App) -> Vec<AnyElement> {
        let core = self.core.read(cx);
        self.sidebar
            .displays
            .iter()
            .filter_map(|&other| {
                let display = core.displays.get(other)?;
                let label = peek::label(core, other);
                let status = Status::of(
                    display,
                    self.sidebar.counts.get(&other).copied().unwrap_or(0),
                    theme,
                );
                let frame = self.streams.read(cx).frame(other);
                let picture = kit::display_thumb(
                    other,
                    frame,
                    (THUMB, HEIGHT),
                    theme,
                    theme.card,
                    CORNER,
                    |d| d,
                );
                let (shell, dismiss) = (self.shell.clone(), self.shell.clone());
                let close = move |cx: &mut App| {
                    tell(&dismiss, cx, move |shell, cx| {
                        shell.dismiss(Dismissal::Display(other), cx);
                    });
                };
                Some(
                    tile(other, label, other == shown, theme, picture, &status, close)
                        .on_click(move |_, _, cx| {
                            tell(&shell, cx, move |shell, cx| shell.select(other, cx));
                        })
                        .into_any_element(),
                )
            })
            .collect()
    }
}
