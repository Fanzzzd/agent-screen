//! The Displays Window's body: the overview and How to Fix, the line and
//! buttons under the map, and the status rows for the Park Side and the
//! Stored Link.

use super::Displays;
use super::map::{Fit, MAP, TileLook, tile_view};
use super::text::{LineLook, fix_note, fix_sentence, hidden_line, line, tile_name};
use crate::i18n::t;
use crate::mac::uc::Snapshot;
use crate::ui::kit::{Tone, button};
use crate::ui::setup::{park_detail, park_segments};
use crate::ui::shell::tell;
use crate::ui::theme::Theme;
use agent_screen_model::arrangement::{ParkChoice, Side};
use agent_screen_model::model::Rect;
use agent_screen_model::uc::Diagnosis;
use gpui::prelude::FluentBuilder;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Role, StatefulInteractiveElement,
    Styled, div, px, svg,
};

impl Displays {
    pub(super) fn overview(
        &self,
        s: &Snapshot,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let park = self.park();
        let canvas = self.map_view(s, theme, cx);
        let arrange_line = self.arrange_line();
        let hidden = hidden_line(&s.inventory);
        let diagnoses: Vec<(bool, bool, String)> = s
            .diagnoses
            .iter()
            .filter_map(|d| {
                let ok = matches!(d, Diagnosis::OnUser { .. });
                line(d, &s.inventory).map(|l| (d.needs_fix(), ok, l))
            })
            .collect();
        let buttons = self.buttons(park);
        let offer = self.park_offer(park);
        let (park_text, park_warn) = park_detail(park.0, park.1);
        let live = self.preview.is_none();
        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(canvas)
            .child(self.arrange_bar(arrange_line, hidden, theme, cx))
            .child(section(t("Agent Displays", "Agent 显示器"), theme))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(status_icon(
                        if park_warn {
                            ("icons/alert.svg", theme.orange)
                        } else {
                            ("icons/display.svg", theme.secondary)
                        },
                        0.,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .child(park_text),
                    )
                    .child(park_segments(
                        "displays-side",
                        park.0,
                        &self.shell,
                        live,
                        theme,
                    )),
            )
            .child(section(t("Universal Control", "通用控制"), theme))
            .children(diagnoses.into_iter().map(|(fix, ok, text)| {
                let icon = if fix {
                    ("icons/alert.svg", theme.orange)
                } else if ok {
                    ("icons/check.svg", gpui::rgb(0x34c759).into())
                } else {
                    ("icons/display.svg", theme.secondary)
                };
                div()
                    .flex()
                    .gap(px(10.))
                    .items_start()
                    .child(status_icon(icon, 2.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .child(text),
                    )
            }))
            .child(div().flex_1())
            .child(self.button_row(buttons, offer, theme, cx))
    }

    /// The editor's line and buttons under the map, and what the map
    /// leaves out.
    fn arrange_bar(
        &self,
        line: Option<(String, LineLook)>,
        hidden: Option<String>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let buttons = self.arrange_buttons();
        let text = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .when_some(line, |d, (text, look)| {
                let (icon, color, label) = match look {
                    LineLook::Plain => (None, theme.secondary, theme.secondary),
                    LineLook::Ok => (
                        Some("icons/check.svg"),
                        gpui::rgb(0x34c759).into(),
                        theme.label,
                    ),
                    LineLook::Warn => (Some("icons/alert.svg"), theme.orange, theme.label),
                };
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .when_some(icon, |d, icon| {
                            d.child(svg().path(icon).flex_none().size(px(13.)).text_color(color))
                        })
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(11.5))
                                .line_height(px(16.))
                                .text_color(label)
                                .child(text),
                        ),
                )
            })
            .when_some(hidden, |d, hidden| {
                d.child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(15.))
                        .text_color(theme.secondary.opacity(0.8))
                        .child(hidden),
                )
            });
        div()
            .flex_none()
            .min_h(px(30.))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(text)
            .children(buttons.into_iter().map(|(id, label)| {
                let tone = if id == "displays-apply" {
                    Tone::Accent
                } else {
                    Tone::Plain
                };
                let entity = cx.entity().downgrade();
                button(id, label, tone, theme)
                    .px(px(14.))
                    .on_click(move |_, _, cx| {
                        let _ = entity.update(cx, |d, cx| match id {
                            "displays-apply" => d.apply(false, cx),
                            "displays-reset" => d.reset(cx),
                            "displays-main" => {
                                if let Some(selected) = d.selected {
                                    d.set_main(selected, cx);
                                }
                            }
                            _ => {}
                        });
                    })
            }))
    }

    fn button_row(
        &self,
        buttons: Vec<(&'static str, String)>,
        park: Option<Side>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let preview = self.preview.is_some();
        div()
            .flex_none()
            .flex()
            .justify_end()
            .gap(px(8.))
            .children(buttons.into_iter().map(|(id, label)| {
                let tone = match id {
                    "displays-how" | "displays-fix-open" => Tone::Accent,
                    _ => Tone::Plain,
                };
                let shell = self.shell.clone();
                let entity = cx.entity().downgrade();
                button(id, label, tone, theme)
                    .px(px(16.))
                    .on_click(move |_, _, cx| match id {
                        "displays-open" | "displays-fix-open" => open_settings(),
                        "displays-how" => {
                            let _ = entity.update(cx, |d, cx| d.set_fix(true, cx));
                        }
                        "displays-fix-done" => {
                            let _ = entity.update(cx, |d, cx| d.set_fix(false, cx));
                        }
                        // As a click on the side selector (#351). A preview's
                        // made-up data moves nothing.
                        "displays-park" if !preview => {
                            if let Some(side) = park {
                                tell(&shell, cx, move |shell, cx| {
                                    shell.choose_park(ParkChoice::Side(side), cx);
                                });
                            }
                        }
                        _ => {}
                    })
            }))
    }

    pub(super) fn fix_card(
        &self,
        s: &Snapshot,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let target = s.diagnoses.iter().find_map(|d| d.fix_target(&s.inventory));
        let set = s.inventory.uc_set();
        let rects: Vec<Rect> = set.iter().map(|d| d.bounds).collect();
        let fit = Fit::new(&rects, MAP);
        let map = div()
            .id("displays-map")
            .relative()
            .flex_none()
            .w(px(MAP.0))
            .h(px(MAP.1))
            .children(set.iter().map(|d| {
                let target_here = target.is_some_and(|(t, _)| t.id() == d.id);
                let look = if d.class.hidden() {
                    TileLook::Hidden
                } else {
                    TileLook::User {
                        linked: target_here,
                        selected: false,
                        dragging: false,
                    }
                };
                let label = if d.class.hidden() {
                    String::new()
                } else {
                    tile_name(&s.inventory, d.id)
                };
                tile_view(
                    fit.place(&d.bounds),
                    label,
                    None,
                    d.main,
                    look,
                    target.filter(|_| target_here).and_then(|(_, side)| side),
                    theme,
                )
            }));
        let sentence = fix_sentence(s);
        let park = self.park();
        div()
            .id("displays-fix")
            .role(Role::Dialog)
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(16.))
            .rounded(px(18.))
            .bg(theme.control.opacity(0.5))
            .border_1()
            .border_color(theme.card_border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(
                        svg()
                            .path("icons/display.svg")
                            .size(px(15.))
                            .text_color(theme.accent),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(t(
                                "Link the Other Mac to Your Screen",
                                "把另一台 Mac 链接到你的屏幕",
                            )),
                    ),
            )
            .child(div().flex().justify_center().child(map))
            .children(
                sentence.map(|text| div().text_size(px(12.5)).line_height(px(18.)).child(text)),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(theme.secondary)
                    .child(fix_note()),
            )
            .child(div().flex_1())
            .child(self.button_row(self.buttons(park), None, theme, cx))
    }
}

/// A small heading over a part of the window.
fn section(title: &'static str, theme: &Theme) -> impl IntoElement {
    div()
        .mt(px(4.))
        .text_size(px(11.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme.secondary)
        .child(title)
}

fn status_icon((path, color): (&'static str, gpui::Hsla), top: f32) -> impl IntoElement {
    svg()
        .path(path)
        .flex_none()
        .mt(px(top))
        .size(px(14.))
        .text_color(color)
}

/// Open System Settings > Displays on the user's screen. Only a click
/// does; no script presses it.
pub fn open_settings() {
    let _ = std::process::Command::new("/usr/bin/open")
        .arg("x-apple.systempreferences:com.apple.Displays-Settings.extension")
        .spawn();
}
