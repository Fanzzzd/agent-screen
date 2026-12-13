//! The Input Bar: while an Input Grant lets agents use the pointer (ADR
//! 0013), a pill at the bottom centre of the user's screen says which
//! agent uses it, with how to take control back, or while the grant
//! idles, how long until it ends. During a Keyboard Borrow (ADR 0008) it
//! names the agent using the keyboard. It stays clear of the queue card
//! under the menu bar icon, never takes the keyboard, and sits just above
//! the Red Glow. Its Stop ends the grant as the card's does, or the
//! borrow before its next key.

use super::cards::help::queue::{Phase, queue_title, running_view};
use super::kit::{self, Tone};
use super::shell::{Shell, UNNAMED_CLIENT, shown_client, tell};
use super::theme;
use crate::core::Core;
use crate::i18n::t;
use crate::model::DisplayId;
use agent_screen_model::autonomy::Mode;
use std::cell::Cell;

use gpui::{
    App, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, Role,
    SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window, canvas, div,
    prelude::FluentBuilder, px,
};

thread_local! {
    /// The bar's size at its last paint, which its window takes. Before
    /// the first paint, a guess.
    static FIT: Cell<(f32, f32)> = const { Cell::new((420., HEIGHT)) };
    /// `debugShow input-bar-keyboard`: the bar as during a Keyboard Borrow
    /// on that display, with no keys going.
    static KEYBOARD_PREVIEW: Cell<Option<DisplayId>> = const { Cell::new(None) };
}

/// Show the bar as during a Keyboard Borrow on `display`, or stop.
pub(crate) fn preview_keyboard(display: Option<DisplayId>) {
    KEYBOARD_PREVIEW.with(|p| p.set(display));
}

pub(crate) fn previewing() -> bool {
    KEYBOARD_PREVIEW.with(Cell::get).is_some() || switched()
}

/// How long the bar says "Switched to Ask" after Stop in Auto or YOLO.
pub(crate) const SWITCHED_MS: u64 = 3_000;

thread_local! {
    static SWITCHED: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
}

/// Stop in Auto or YOLO switched to Ask: the bar says so for 3 s.
pub(crate) fn note_switched() {
    SWITCHED.with(|s| s.set(Some(std::time::Instant::now())));
}

fn switched() -> bool {
    SWITCHED
        .with(Cell::get)
        .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(SWITCHED_MS))
}

/// The bar's Stop during a Keyboard Borrow: no key goes after the one
/// going now, and a preview ends.
pub(crate) fn stop_keyboard() {
    crate::mac::ime::stop_typing();
    preview_keyboard(None);
}

/// What the bar's Stop ends: in Auto and YOLO, Stop also switches to Ask
/// (ADR 0025).
#[derive(Clone, Copy)]
enum Stops {
    Grant,
    Keyboard,
    Autonomy,
    Nothing,
}

/// The pill's height; its ends are round.
const HEIGHT: f32 = 40.;

/// The size the bar's window should have.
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

/// What the bar says: its title, how to stop, the idle clock and what Stop
/// ends.
struct BarState {
    title: String,
    how: Option<&'static str>,
    clock: Option<String>,
    stops: Stops,
}

/// The bar's state for the grant or borrow in force, or `None` when it
/// has nothing to say.
fn bar_state(core: &Core) -> Option<BarState> {
    let preview = KEYBOARD_PREVIEW.with(Cell::get);
    let borrowing = core
        .displays
        .list
        .iter()
        .find(|d| (d.keyboard_borrowed() || preview == Some(d.id)) && !d.is_ended());
    let mode = crate::autonomy::mode();
    let chord = t("⌃⌥⌘. to stop", "按 ⌃⌥⌘. 停止");
    let state = if core.input_queue.queue.grant().is_some() {
        let view = running_view(core, None);
        let title = queue_title(&view);
        let (how, clock) = match view.phase {
            _ if mode == Mode::Yolo => (Some(chord), None),
            Phase::Waiting { idle, limit, .. } => (
                None,
                Some(format!("{} / {}", kit::clock(idle), kit::clock(limit))),
            ),
            _ => (Some(t("Move the mouse to stop", "动鼠标即可停止")), None),
        };
        let stops = if mode.acts() {
            Stops::Autonomy
        } else {
            Stops::Grant
        };
        BarState {
            title,
            how,
            clock,
            stops,
        }
    } else if borrowing.is_some() || crate::mac::ime::borrowing() {
        // The display can end while its worker still types.
        let agent = shown_client(borrowing.map_or(UNNAMED_CLIENT, |d| d.agent_name()));
        BarState {
            title: tf!("{agent} is using your keyboard", "{agent} 正在用你的键盘"),
            how: Some(if mode == Mode::Yolo {
                chord
            } else {
                t("Press a key to stop", "按任意键停止")
            }),
            clock: None,
            stops: if mode.acts() {
                Stops::Autonomy
            } else {
                Stops::Keyboard
            },
        }
    } else if switched() {
        BarState {
            title: t("Switched to Ask", "已切换到询问").to_string(),
            how: None,
            clock: None,
            stops: Stops::Nothing,
        }
    } else {
        return None;
    };
    Some(state)
}

/// The bar's Stop: ends what `stops` names.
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
            preview_keyboard(None);
            tell(shell, cx, |shell, cx| {
                shell.stop_autonomy(crate::autonomy::Source::InputBar, cx);
            });
        }
        Stops::Nothing => {}
    }
}

impl Render for InputBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::theme(window);
        let core = self.core.read(cx);
        let Some(state) = bar_state(core) else {
            return div().into_any_element();
        };
        let BarState {
            title,
            how,
            clock,
            stops,
        } = state;
        let chip = core.input_queue.queue.mode_grant();
        let (shell, stop) = (self.shell.clone(), self.shell.clone());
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
                    .pr(px(5.))
                    .bg(theme.card)
                    .border_1()
                    .border_color(theme.card_border)
                    .rounded(px(HEIGHT / 2.))
                    .shadow(theme::panel_shadow())
                    .text_size(px(12.))
                    .text_color(theme.label)
                    .whitespace_nowrap()
                    // A red dot in a soft ring of its color.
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
                    // A grant the mode opened: Auto neutral, YOLO red.
                    .when_some(chip, |d, chip| {
                        let (label, color) = match chip {
                            Mode::Yolo => ("YOLO", theme.red),
                            _ => (t("Auto", "自动"), theme.secondary),
                        };
                        d.child(
                            div()
                                .flex_none()
                                .px(px(7.))
                                .py(px(1.))
                                .rounded_full()
                                .bg(color.opacity(0.16))
                                .text_size(px(10.5))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(color)
                                .child(label),
                        )
                    })
                    .when_some(how, |d, how| {
                        d.child(div().flex_none().text_color(theme.secondary).child(how))
                    })
                    .when_some(clock, |d, clock| {
                        d.child(
                            div()
                                .flex_none()
                                .text_color(theme.secondary)
                                .font_features(kit::tabular())
                                .child(clock),
                        )
                    })
                    .when(!matches!(stops, Stops::Nothing), |d| {
                        d.child(
                            kit::button("input-bar-stop", t("Stop", "停止"), Tone::Stop, &theme)
                                .flex_none()
                                .h(px(30.))
                                .px(px(13.))
                                .on_click(move |_, _, cx| press_stop(stops, &stop, cx)),
                        )
                    })
                    .when(matches!(stops, Stops::Nothing), |d| d.pr(px(14.)))
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                // The canvas fills the bar inside its
                                // border, a point on each side.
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
