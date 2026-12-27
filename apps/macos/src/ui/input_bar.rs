//! The Input Bar: while an Input Grant lets agents use the pointer (ADR
//! 0013), a pill at the bottom centre of the user's screen says which
//! agent uses it, with how to take control back, or while the grant
//! idles, how long until it ends. During a Keyboard Borrow (ADR 0008) it
//! names the agent using the keyboard. While input is hard-locked, the
//! unclickable Stop button is replaced by the `⌃ + ⌥ + ⌘ + .` chord keycaps.

use super::cards::help::queue::{Phase, queue_title, running_view};
use super::kit::{self, Keycap, Tone};
use super::shell::{Shell, UNNAMED_CLIENT, shown_client, tell};
use super::theme;
use crate::core::Core;
use crate::i18n::t;
use crate::model::DisplayId;
use agent_screen_model::autonomy::Mode;
use agent_screen_model::input_lock::Modifiers;
use std::cell::Cell;

use gpui::{
    App, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, Role,
    SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window, canvas, div,
    prelude::FluentBuilder, px,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Preview {
    Keyboard(DisplayId),
    Locked(DisplayId),
}

thread_local! {
    /// The bar's size at its last paint, which its window takes. Before
    /// the first paint, a guess.
    static FIT: Cell<(f32, f32)> = const { Cell::new((420., HEIGHT)) };
    static PREVIEW: Cell<Option<Preview>> = const { Cell::new(None) };
    static SWITCHED: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
}

pub(crate) fn preview_keyboard(display: Option<DisplayId>) {
    PREVIEW.with(|p| p.set(display.map(Preview::Keyboard)));
}

pub(crate) fn preview_locked(display: Option<DisplayId>) {
    PREVIEW.with(|p| p.set(display.map(Preview::Locked)));
}

pub(crate) fn clear_preview() {
    PREVIEW.with(|p| p.set(None));
}

pub(crate) fn previewing() -> bool {
    PREVIEW.with(Cell::get).is_some() || switched()
}

/// How long the bar says "Switched to Ask" after Stop in Auto or YOLO.
pub(crate) const SWITCHED_MS: u64 = 3_000;

pub(crate) fn note_switched() {
    SWITCHED.with(|s| s.set(Some(std::time::Instant::now())));
}

fn switched() -> bool {
    SWITCHED
        .with(Cell::get)
        .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(SWITCHED_MS))
}

pub(crate) fn stop_keyboard() {
    crate::mac::ime::stop_typing();
    clear_preview();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stops {
    Grant,
    Keyboard,
    Autonomy,
    Nothing,
}

const HEIGHT: f32 = 40.;

pub(crate) fn size() -> (f32, f32) {
    FIT.with(Cell::get)
}

pub(crate) struct InputBar {
    shell: WeakEntity<Shell>,
    core: Entity<Core>,
}

impl InputBar {
    pub(crate) fn new(
        shell: WeakEntity<Shell>,
        core: Entity<Core>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&core, |_, _, cx| cx.notify()).detach();
        cx.observe_window_appearance(window, |_, _, cx| cx.notify())
            .detach();
        Self { shell, core }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum UnlockedDetail {
    StopChord,
    Text(&'static str),
    Clock(String),
}

#[derive(Debug, PartialEq, Eq)]
enum BarTrailing {
    Locked,
    Unlocked {
        detail: Option<UnlockedDetail>,
        stops: Stops,
    },
}

#[derive(Debug, PartialEq, Eq)]
struct BarState {
    title: String,
    trailing: BarTrailing,
}

fn bar_state(core: &Core) -> Option<BarState> {
    let preview = PREVIEW.with(Cell::get);
    let keyboard_preview = match preview {
        Some(Preview::Keyboard(id)) => Some(id),
        _ => None,
    };
    let locked_preview = match preview {
        Some(Preview::Locked(id)) => Some(id),
        _ => None,
    };
    let locked = crate::mac::armed_hold::locked() || locked_preview.is_some();
    let grant = core.input_queue.queue.grant().is_some().then(|| {
        let view = running_view(core, None);
        (queue_title(&view), view.phase)
    });
    let borrowing = core
        .displays
        .list
        .iter()
        .find(|d| (d.keyboard_borrowed() || keyboard_preview == Some(d.id)) && !d.is_ended());
    let borrowing_agent = (borrowing.is_some() || crate::mac::ime::borrowing())
        .then(|| shown_client(borrowing.map_or(UNNAMED_CLIENT, |d| d.agent_name())));
    let locked_preview_agent = locked_preview.map(|preview_id| {
        shown_client(
            core.displays
                .list
                .iter()
                .find(|d| d.id == preview_id && !d.is_ended())
                .map_or(UNNAMED_CLIENT, |d| d.agent_name()),
        )
    });
    bar_state_from(
        grant,
        borrowing_agent,
        locked_preview_agent,
        locked,
        crate::autonomy::mode(),
        switched(),
    )
}

fn bar_state_from(
    grant: Option<(String, Phase)>,
    borrowing_agent: Option<String>,
    locked_preview_agent: Option<String>,
    locked: bool,
    mode: Mode,
    switched: bool,
) -> Option<BarState> {
    let state = if let Some((title, phase)) = grant {
        let trailing = if locked {
            BarTrailing::Locked
        } else {
            let detail = match phase {
                _ if mode == Mode::Yolo => Some(UnlockedDetail::StopChord),
                Phase::Waiting { idle, limit, .. } => Some(UnlockedDetail::Clock(format!(
                    "{} / {}",
                    kit::clock(idle),
                    kit::clock(limit)
                ))),
                _ => Some(UnlockedDetail::Text(t(
                    "Move the mouse to stop",
                    "动鼠标即可停止",
                ))),
            };
            let stops = if mode.acts() {
                Stops::Autonomy
            } else {
                Stops::Grant
            };
            BarTrailing::Unlocked { detail, stops }
        };
        BarState { title, trailing }
    } else if let Some(agent) = borrowing_agent {
        let title = tf!("{agent} is using your keyboard", "{agent} 正在用你的键盘");
        let trailing = if locked {
            BarTrailing::Locked
        } else {
            let detail = Some(if mode == Mode::Yolo {
                UnlockedDetail::StopChord
            } else {
                UnlockedDetail::Text(t("Press a key to stop", "按任意键停止"))
            });
            let stops = if mode.acts() {
                Stops::Autonomy
            } else {
                Stops::Keyboard
            };
            BarTrailing::Unlocked { detail, stops }
        };
        BarState { title, trailing }
    } else if let Some(agent) = locked_preview_agent {
        BarState {
            title: tf!("{agent} is using your mouse", "{agent} 正在用你的鼠标"),
            trailing: BarTrailing::Locked,
        }
    } else if locked {
        // Post-grant restoration can keep the HID input lock active after the
        // grant ends; keep showing the `Input locked` pill and `⌃ + ⌥ + ⌘ + .`
        // escape chord until the lock actually releases.
        BarState {
            title: t("Returning control", "正在归还控制").to_string(),
            trailing: BarTrailing::Locked,
        }
    } else if switched {
        BarState {
            title: t("Switched to Ask", "已切换到询问").to_string(),
            trailing: BarTrailing::Unlocked {
                detail: None,
                stops: Stops::Nothing,
            },
        }
    } else {
        return None;
    };
    Some(state)
}

fn press_stop(stops: Stops, shell: &WeakEntity<Shell>, cx: &mut App) {
    match stops {
        Stops::Grant => {
            tell(shell, cx, Shell::revoke_input);
        }
        Stops::Keyboard => {
            stop_keyboard();
            tell(shell, cx, |shell, cx| {
                shell.sync_glow(cx);
            });
        }
        Stops::Autonomy => {
            clear_preview();
            tell(shell, cx, |shell, cx| {
                shell.stop_autonomy(crate::autonomy::Source::InputBar, cx);
            });
        }
        Stops::Nothing => {}
    }
}

fn stop_chord_keycaps(live_mods: bool) -> [Keycap; 4] {
    let mods = if live_mods {
        crate::mac::armed_hold::held_stop_mods()
    } else {
        Modifiers::empty()
    };
    [
        Keycap {
            label: "⌃",
            pressed: mods.contains(Modifiers::CONTROL),
            lift_glyph: false,
        },
        Keycap {
            label: "⌥",
            pressed: mods.contains(Modifiers::OPTION),
            lift_glyph: false,
        },
        Keycap {
            label: "⌘",
            pressed: mods.contains(Modifiers::COMMAND),
            lift_glyph: false,
        },
        Keycap {
            label: ".",
            pressed: false,
            lift_glyph: true,
        },
    ]
}

fn render_chord_callout(emphasized: bool, theme: &theme::Theme) -> gpui::Div {
    let caps = stop_chord_keycaps(emphasized);
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(
            div()
                .flex_none()
                .text_color(theme.secondary)
                .child(t("Press", "按")),
        )
        .child(kit::kbd_chord(&caps, theme))
        .child(
            div()
                .flex_none()
                .when(emphasized, |d| {
                    d.font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.red)
                })
                .when(!emphasized, |d| d.text_color(theme.secondary))
                .child(t("to stop", "停止")),
        )
}

fn render_mode_chip(chip: Mode, theme: &theme::Theme) -> gpui::Div {
    let (label, color) = match chip {
        Mode::Yolo => ("YOLO", theme.red),
        _ => (t("Auto", "自动"), theme.secondary),
    };
    div()
        .flex_none()
        .px(px(7.))
        .py(px(1.))
        .rounded_full()
        .bg(color.opacity(0.16))
        .text_size(px(10.5))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(color)
        .child(label)
}

fn render_locked_trailing(theme: &theme::Theme) -> gpui::Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .flex_none()
                .px(px(7.))
                .py(px(1.5))
                .rounded_full()
                .bg(theme.control)
                .text_size(px(10.5))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.secondary)
                .child(t("Input locked", "输入已锁定")),
        )
        .child(div().flex_none().w(px(1.)).h(px(18.)).bg(theme.card_border))
        .child(render_chord_callout(true, theme))
}

fn render_unlocked_detail(detail: UnlockedDetail, theme: &theme::Theme) -> gpui::Div {
    match detail {
        UnlockedDetail::StopChord => render_chord_callout(false, theme),
        UnlockedDetail::Text(text) => div().flex_none().text_color(theme.secondary).child(text),
        UnlockedDetail::Clock(clock) => div()
            .flex_none()
            .text_color(theme.secondary)
            .font_features(kit::tabular())
            .child(clock),
    }
}

impl Render for InputBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::theme(window);
        let core = self.core.read(cx);
        let Some(BarState { title, trailing }) = bar_state(core) else {
            return div().into_any_element();
        };
        let chip = core.input_queue.queue.mode_grant();
        let (shell, stop) = (self.shell.clone(), self.shell.clone());
        let has_stop_button = matches!(
            trailing,
            BarTrailing::Unlocked { stops, .. } if !matches!(stops, Stops::Nothing)
        );
        // The root fills the window; the bar keeps its own size, which
        // the window then takes. Stretched to the root's height, it would
        // follow the window down a point a paint.
        // The bar draws the one outline and the one shadow; its window has
        // none (`native::own_shadow`).
        theme::in_margin(
            div().flex().items_start().child(
                div()
                    .id("input-bar")
                    .role(Role::Status)
                    .aria_label(SharedString::from(title.clone()))
                    .relative()
                    .flex_none()
                    .h(px(HEIGHT))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .pl(px(14.))
                    .pr(if has_stop_button { px(5.) } else { px(14.) })
                    .bg(theme.card)
                    .border_1()
                    .border_color(theme.card_border)
                    .rounded(px(HEIGHT / 2.))
                    .shadow(kit::Panel::Floating.shadows())
                    .text_size(px(12.))
                    .text_color(theme.label)
                    .whitespace_nowrap()
                    .child(
                        div()
                            .flex_none()
                            .size(px(13.))
                            .rounded_full()
                            .bg(theme.red.opacity(0.25))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(div().size(px(7.)).rounded_full().bg(theme.red)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .max_w(px(300.))
                            .truncate()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .when_some(chip, |d, chip| d.child(render_mode_chip(chip, &theme)))
                    .map(|d| match trailing {
                        BarTrailing::Locked => d.child(render_locked_trailing(&theme)),
                        BarTrailing::Unlocked { detail, stops } => d
                            .when_some(detail, |d, detail| {
                                d.child(render_unlocked_detail(detail, &theme))
                            })
                            .when(!matches!(stops, Stops::Nothing), |d| {
                                d.child(
                                    kit::button(
                                        "input-bar-stop",
                                        t("Stop", "停止"),
                                        Tone::Stop,
                                        &theme,
                                    )
                                    .flex_none()
                                    .px(px(kit::BUTTONS / 2.))
                                    .on_click(move |_, _, cx| press_stop(stops, &stop, cx)),
                                )
                            }),
                    })
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                let fit = (
                                    f32::from(bounds.size.width).ceil() + 2.,
                                    f32::from(bounds.size.height).ceil() + 2.,
                                );
                                let old = FIT.with(Cell::get);
                                if (fit.0 - old.0).abs() > 0.5 || (fit.1 - old.1).abs() > 0.5 {
                                    FIT.with(|f| f.set(fit));
                                    tell(&shell, cx, Shell::fit_bar);
                                }
                            },
                            |_, (), _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    ),
            ),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, set_for_test};

    #[test]
    fn bar_stays_visible_with_locked_escape_chord_during_restoration() {
        set_for_test(Lang::En);
        let restored_en = bar_state_from(None, None, None, true, Mode::Auto, false)
            .expect("locked restoration must keep the Input Bar visible");
        assert_eq!(restored_en.title, "Returning control");
        assert_eq!(restored_en.trailing, BarTrailing::Locked);

        set_for_test(Lang::ZhHans);
        let restored_zh = bar_state_from(None, None, None, true, Mode::Auto, false)
            .expect("locked restoration must keep the Input Bar visible in Chinese");
        assert_eq!(restored_zh.title, "正在归还控制");
        assert_eq!(restored_zh.trailing, BarTrailing::Locked);

        // Once the lock releases after restoration, the bar hides cleanly.
        assert_eq!(
            bar_state_from(None, None, None, false, Mode::Auto, false),
            None
        );

        // Switched-to-Ask banner takes over once unlocked.
        set_for_test(Lang::En);
        let switched_state = bar_state_from(None, None, None, false, Mode::Ask, true)
            .expect("switched banner shows after unlock");
        assert_eq!(switched_state.title, "Switched to Ask");
        assert_eq!(
            switched_state.trailing,
            BarTrailing::Unlocked {
                detail: None,
                stops: Stops::Nothing,
            }
        );
    }
}
