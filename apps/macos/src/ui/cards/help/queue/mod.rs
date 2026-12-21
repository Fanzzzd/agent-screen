//! The Input Queue card: asks to use the user's mouse, or shows the running grant with Stop.
//!
//! A member of the Help Card family. Waiting drag paths and click targets
//! are drawn on the display's live picture; an open grant shows the step
//! that runs, or the idle clock, and Stop (ADR 0013).

mod picture;
mod view;

use super::HelpCard;
use crate::core::Core;
use crate::i18n::t;
use crate::ui::kit::{
    Badge, GAP, PADDING, Panel, RADIUS, Tone, button_row, card_button, clock, label_row, painted,
    reason_text, title_row, zh,
};
use crate::ui::shell::{hint, tell};
use crate::ui::theme::{self, Theme};
use gpui::{
    Context, HighlightStyle, InteractiveElement, IntoElement, ParentElement, Role, SharedString,
    StatefulInteractiveElement, Styled, StyledText, canvas, div, prelude::FluentBuilder, px,
};
use picture::{list_row, queue_picture, waiting_rows};
use std::cell::Cell;
use view::{Kind, QueueView, Step, one_reason};

pub(crate) use view::{
    Phase, preview_running, preview_steps, queue_title, queue_view, request_text, running_view,
};

impl HelpCard {
    /// The Input Queue's card, a member of the Help Card family: asking to
    /// use the user's mouse, with each request's path drawn on its
    /// display's picture, or during a grant, the step that runs and Stop.
    /// Its height follows its content: nothing in it shrinks, as GPUI sizes
    /// a shrinkable child of a content-sized column at its minimum.
    pub(super) fn render_queue(&self, theme: &Theme, cx: &Context<Self>) -> gpui::AnyElement {
        let core = self.core.read(cx);
        let view = queue_view(core, self.display);
        let zh = zh();
        let shell = self.shell.clone();
        let title = queue_title(&view);
        let shown = self.display.and_then(|id| core.displays.get(id));
        let label = shown
            .map(agent_screen_model::model::Display::label)
            .unwrap_or_default();
        let asking = matches!(view.phase, Phase::Asking { .. });
        let background = if asking {
            theme.asking_card
        } else {
            theme.card
        };
        let picture = shown.filter(|d| d.is_virtual()).map(|d| {
            let size = (d.width, d.height);
            let frame = self.streams.read(cx).frame(d.id);
            queue_picture(d.id, size, frame, &view, theme, background)
        });
        let waiting = waiting_rows(core, theme, &self.shell);
        let border_pad = if asking { 4. } else { 2. };
        let root = div()
            .id("help-card")
            .role(Role::Dialog)
            .aria_label(SharedString::from(title.clone()))
            .relative()
            .flex()
            .flex_col()
            .gap(px(if zh { 6. } else { GAP }))
            .p(px(if asking { PADDING - 1. } else { PADDING }))
            .bg(background)
            .when(asking, |d| d.border_2().border_color(theme.asking_border))
            .when(!asking, |d| d.border_1().border_color(theme.card_border))
            .rounded(px(RADIUS))
            // The one shadow, at the card's height as it paints.
            .shadow(Panel::Floating.shadows())
            .text_color(theme.label)
            // The window takes the card's height once it is painted. The
            // card has its content's height, wherever the window is.
            .child(
                canvas(
                    move |bounds, _, cx| {
                        // The canvas fills the card inside its border.
                        let height = f32::from(bounds.size.height).ceil() + border_pad;
                        if (height - QUEUE_FIT.with(Cell::get)).abs() > 0.5 {
                            QUEUE_FIT.with(|f| f.set(height));
                            tell(&shell, cx, crate::ui::shell::Shell::fit_card);
                        }
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );

        let parts = QueueParts {
            title,
            label,
            picture,
            waiting,
            zh,
        };
        if let Phase::Asking { can_approve } = view.phase {
            return self.asking_card(root, &view, parts, can_approve, core, theme);
        }
        self.running_card(root, &view, parts, theme)
    }

    fn asking_card(
        &self,
        root: gpui::Stateful<gpui::Div>,
        view: &QueueView,
        parts: QueueParts,
        can_approve: bool,
        core: &Core,
        theme: &Theme,
    ) -> gpui::AnyElement {
        let QueueParts {
            title,
            label,
            picture,
            waiting,
            zh,
        } = parts;
        let count = view.items.len();
        let reason = approval_reason(view, count);
        let several = view.agent.is_none();
        let rows = view.items.iter().enumerate().map(|(i, item)| {
            let row = list_row(i, item, several, zh, theme).relative();
            // The first and last rows report where they were
            // painted, as buttons do.
            let row = row.when(i == 0, |d| d.child(painted("input-request")));
            row.when(i + 1 == count, |d| d.child(painted("input-request-last")))
        });
        let (allow, decline) = (self.shell.clone(), self.shell.clone());
        let approval = core.input_queue.queue.approval();
        let scope = approval_scope(can_approve, count, zh, theme);
        queue_window(
            root.child(title_row(
                "icons/hand.svg",
                theme.orange,
                title,
                Some(Badge::Approval),
            ))
            // With one request, the reason is the request.
            .child(
                reason_text("help-reason", reason, zh)
                    .when(count == 1, |d| d.child(painted("input-request"))),
            )
            .children(picture)
            .when(count <= 1, |d| {
                d.child(label_row(label.clone(), None, theme))
            })
            .when(count > 1, |d| {
                d.child(
                    div()
                        .id("input-requests")
                        .flex_none()
                        .flex()
                        .flex_col()
                        .when(count > LIST_ROWS, |d| {
                            d.h(px(theme::count_f32(LIST_ROWS) * list_row_height(zh)))
                                .overflow_y_scroll()
                        })
                        .children(rows),
                )
            })
            .children(waiting)
            .child(scope)
            .child(
                button_row()
                    .mt(px(if zh { 3. } else { 2. }))
                    .child(
                        card_button("input-allow", t("Allow", "允许"), Tone::Orange, theme)
                            .flex_1()
                            .when(!can_approve, |d| {
                                // Dimmed while the user holds the display: say why
                                // to VoiceOver and on hover.
                                let why = t(
                                    "Unavailable. Hand control back first.",
                                    "暂不可用。请先交还控制。",
                                );
                                d.opacity(0.5)
                                    .aria_description(why)
                                    .tooltip(move |_, cx| hint(why, cx))
                            })
                            .on_click(move |_, _, cx| {
                                if can_approve {
                                    tell(&allow, cx, move |shell, cx| {
                                        shell.answer_input(approval, true, cx);
                                    });
                                }
                            }),
                    )
                    .child(
                        card_button("input-decline", t("Not Now", "暂不"), Tone::Plain, theme)
                            .px(px(16.))
                            .on_click(move |_, _, cx| {
                                tell(&decline, cx, move |shell, cx| {
                                    shell.answer_input(approval, false, cx);
                                });
                            }),
                    ),
            ),
        )
    }

    fn running_card(
        &self,
        root: gpui::Stateful<gpui::Div>,
        view: &QueueView,
        parts: QueueParts,
        theme: &Theme,
    ) -> gpui::AnyElement {
        let QueueParts {
            title,
            label,
            picture,
            waiting,
            zh,
        } = parts;
        let count = view.items.len();
        let (reason, right) = match view.phase {
            Phase::Running { step } => (
                view.items
                    .iter()
                    .find(|i| i.step == Step::Now)
                    .or_else(|| view.items.iter().find(|i| i.step == Step::Pending))
                    .map(|i| i.text.clone())
                    .unwrap_or_else(|| t("Starting the next step.", "马上开始下一步。").into()),
                (count > 0).then(|| {
                    let n = count.max(step);
                    tf!("Step {step} of {n}", "第 {step} / {n} 步")
                }),
            ),
            Phase::Waiting { idle, limit, popup } => (
                if popup {
                    popup_wait_reason()
                } else {
                    t(
                        "Nothing running. Ends after 30 seconds idle.",
                        "当前无操作，空闲 30 秒后自动结束。",
                    )
                    .to_string()
                },
                Some(tf!(
                    "Idle {} / {}",
                    "空闲 {} / {}",
                    clock(idle),
                    clock(limit)
                )),
            ),
            Phase::Asking { .. } => unreachable!(),
        };
        let revoke = self.shell.clone();
        queue_window(
            root.child(title_row("icons/pointer.svg", theme.red, title, None))
                .child(reason_text("help-reason", reason, zh))
                .children(picture)
                .child(label_row(label, right, theme))
                .children(waiting)
                .child(scope_lines(
                    None,
                    stop_hint(
                        crate::mac::armed_hold::locked()
                            || matches!(
                                view.phase,
                                Phase::Running { .. } | Phase::Waiting { popup: true, .. }
                            ),
                    ),
                    zh,
                    theme,
                ))
                .child(
                    button_row().mt(px(if zh { 3. } else { 2. })).child(
                        card_button("input-revoke", t("Stop", "停止"), Tone::Stop, theme)
                            .flex_1()
                            .on_click(move |_, _, cx| {
                                tell(&revoke, cx, crate::ui::shell::Shell::revoke_input);
                            }),
                    ),
                ),
        )
    }
}

fn popup_wait_reason() -> String {
    let max = agent_screen_model::popup_hold::POPUP_HOLD_MAX_MS / 1000;
    tf!(
        "The pop-up waits for the agent. Typing resets the timer, up to {max} s from the click.",
        "弹窗等待 agent 操作。每次键入会重新计时，从点击起最多 {max} 秒。"
    )
}

struct QueueParts {
    title: String,
    label: String,
    picture: Option<gpui::AnyElement>,
    waiting: Vec<gpui::Stateful<gpui::Div>>,
    zh: bool,
}

fn approval_reason(view: &QueueView, count: usize) -> String {
    match (count, view.kind()) {
        (0 | 1, _) => view.items.first().map(one_reason).unwrap_or_default(),
        (n, Kind::Drags) => tf!(
            "These {n} drags can’t run in the background.",
            "这 {n} 次拖拽无法在后台完成。"
        ),
        (n, Kind::Clicks) => tf!(
            "These {n} clicks had no effect in the background.",
            "这 {n} 次点击在后台未生效。"
        ),
        (n, _) => tf!(
            "These {n} actions need your mouse.",
            "这 {n} 个操作需要你的鼠标。"
        ),
    }
}

fn approval_scope(can_approve: bool, count: usize, zh: bool, theme: &Theme) -> gpui::Div {
    if can_approve {
        let (strong, rest) = if count > 1 {
            (
                t("Allow", "允许"),
                t(
                    " runs them and any new requests in turn.",
                    "后依次执行，之后的新请求也会执行。",
                ),
            )
        } else {
            (
                t("Allow", "允许"),
                t(
                    " runs it and any new requests in turn.",
                    "后依次执行，之后的新请求也会执行。",
                ),
            )
        };
        scope_lines(
            Some((strong, rest)),
            t(
                "Ends after 30 s idle. Press ⌃⌥⌘. while locked, or move/type between steps.",
                "空闲 30 秒后自动结束。锁定期间按 ⌃⌥⌘. 停止，步骤间隙动鼠标或按键也可停止。",
            ),
            zh,
            theme,
        )
    } else {
        scope_lines(
            None,
            t(
                "You are using this display. Hand it back to allow.",
                "你正在操作此显示器，交还后才能允许。",
            ),
            zh,
            theme,
        )
    }
}

/// How to take the mouse back, on the card during a grant.
fn stop_hint(locked: bool) -> &'static str {
    if locked {
        t(
            "Input locked. Press ⌃⌥⌘. to stop.",
            "输入已锁定，按 ⌃⌥⌘. 停止。",
        )
    } else {
        t(
            "Move the mouse or press a key to stop.",
            "动鼠标或按任意键即可停止。",
        )
    }
}

/// The window around the queue card. GPUI gives the window's root the
/// window's size, so the card inside it keeps its own height, which the
/// window then takes: a root measured instead follows the window down.
fn queue_window(card: gpui::Stateful<gpui::Div>) -> gpui::AnyElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .child(card.flex_none())
        .into_any_element()
}

/// Past this many requests, the list keeps this many rows' height and
/// scrolls.
const LIST_ROWS: usize = 5;

fn list_row_height(zh: bool) -> f32 {
    if zh { 16. + 6. } else { 17. + 10. }
}

thread_local! {
    /// The queue card's height at its last paint, which its window takes.
    /// Before the first paint, a guess.
    static QUEUE_FIT: Cell<f32> = const { Cell::new(420.) };
}

/// The height the queue card's window should have.
pub(crate) fn queue_height() -> f32 {
    QUEUE_FIT.with(Cell::get)
}

/// What approval covers, or how to stop: secondary lines, the first
/// opening with a word in the label's color.
fn scope_lines(
    first: Option<(&'static str, &'static str)>,
    last: &'static str,
    zh: bool,
    theme: &Theme,
) -> gpui::Div {
    div()
        .flex_none()
        .flex()
        .flex_col()
        .text_size(px(11.))
        .line_height(px(if zh { 15. } else { 16. }))
        .text_color(theme.secondary)
        .when_some(first, |d, (strong, rest)| {
            let text = format!("{strong}{rest}");
            d.child(div().child(StyledText::new(text).with_highlights([(
                0..strong.len(),
                HighlightStyle {
                    color: Some(theme.label),
                    font_weight: Some(gpui::FontWeight::SEMIBOLD),
                    ..Default::default()
                },
            )])))
        })
        .child(div().child(last))
}

#[test]
fn popup_hold_copy_explains_renewal_in_both_languages() {
    use crate::i18n::{Lang, set_for_test};

    let max_s = agent_screen_model::popup_hold::POPUP_HOLD_MAX_MS / 1_000;
    set_for_test(Lang::En);
    let en = popup_wait_reason();
    assert!(en.contains("Typing resets the timer"), "{en}");
    assert!(en.contains(&format!("{max_s} s from the click")), "{en}");

    set_for_test(Lang::ZhHans);
    let zh = popup_wait_reason();
    assert!(zh.contains("键入会重新计时"), "{zh}");
    assert!(zh.contains(&format!("从点击起最多 {max_s} 秒")), "{zh}");
}
