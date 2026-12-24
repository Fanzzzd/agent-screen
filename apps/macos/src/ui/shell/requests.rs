use super::Shell;
use crate::mac::native;
use crate::mac::{notify, windows};
use crate::model::DisplayId;
use crate::ui::viewer::WindowMenu;
use agent_screen_model::request::{Answer, Kind, RequestId, Unanswered};
use gpui::{AppContext, Context};

impl Shell {
    /// The user answers a Window Request from the card: a window given
    /// goes over as a Handover. False when there was no matching request.
    pub(crate) fn answer_window(
        &mut self,
        id: DisplayId,
        lifetime: Option<u64>,
        request: Option<RequestId>,
        give: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let answer = if give { Answer::Give } else { Answer::Keep };
        self.core.update(cx, |core, cx| {
            if let Some(lt) = lifetime
                && core.displays.get(id).is_none_or(|d| d.lifetime != lt)
            {
                return false;
            }
            core.answer(id, Kind::Window, request, answer, cx).is_ok()
        })
    }

    /// The user answers a Control Request from the card: Continue hands
    /// the display back as the Viewer's button does, Keep Control leaves
    /// the Takeover. False when there was no request.
    pub(crate) fn answer_control(
        &mut self,
        id: DisplayId,
        give: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let answer = if give { Answer::Continue } else { Answer::Keep };
        self.core
            .update(cx, |core, cx| {
                core.answer(id, Kind::Control, None, answer, cx)
            })
            .is_ok()
    }

    /// The user answers a Help Request without taking over: Continue, or
    /// Reply with their words, from the card or the notification, for the
    /// `request` they saw.
    pub(crate) fn answer_help(
        &mut self,
        id: DisplayId,
        request: Option<RequestId>,
        answer: Answer,
        cx: &mut Context<Self>,
    ) -> Result<(), Unanswered> {
        let answered = self.core.update(cx, |core, cx| {
            core.answer(id, Kind::Help, request, answer, cx)
        });
        self.sync_card(cx);
        answered
    }

    /// Give a Window, on the Help Card: the Viewer's Give menu, for the
    /// display that asked, dropping from the card's button at `button`.
    /// The window the user picks goes over as a Handover, which answers
    /// the Help Request (ADR 0015).
    pub(crate) fn card_give(
        &mut self,
        id: DisplayId,
        button: Option<gpui::Bounds<gpui::Pixels>>,
        cx: &mut Context<Self>,
    ) {
        let at = button.zip(self.card.as_ref()).map(|(b, (_, window))| {
            let frame = native::frame(window);
            (
                frame.origin.x + f64::from(f32::from(b.origin.x)),
                frame.origin.y + frame.size.height
                    - f64::from(f32::from(b.origin.y + b.size.height))
                    - 4.0,
            )
        });
        self.pop_window_menu(id, WindowMenu::Give, at, None, cx);
    }

    /// A notification's click or action. Clicking only opens the display;
    /// the user's first input there, or Take Over, starts a Takeover.
    /// Continue and Reply answer the Help Request `request` the
    /// notification was posted for, if it still stands.
    pub(super) fn notification_action(
        &mut self,
        display: DisplayId,
        request: Option<RequestId>,
        action: notify::Action,
        cx: &mut Context<Self>,
    ) {
        let Some((open, allows_takeover)) = self.core.read(cx).displays.get(display).map(|d| {
            (
                d.open_request(Kind::Help).map(|r| r.id),
                d.kind.capabilities().allows_takeover,
            )
        }) else {
            return;
        };
        let helping = open.is_some();
        if helping && request.is_some() && request != open {
            // Posted for a request the agent replaced since: the new one's
            // notification and card stand, and this answer goes nowhere.
            let display_id = display;
            tracing::info!("display {display_id}: notification answer for a replaced Help Request");
            return;
        }
        let (answered, draft) = match action {
            notify::Action::TakeOver if helping => {
                if allows_takeover {
                    self.open_for_help(display, cx);
                }
                return;
            }
            notify::Action::Continue if helping => (
                self.answer_help(display, request, Answer::Continue, cx),
                None,
            ),
            notify::Action::Reply(text) if helping => (
                self.answer_help(display, request, Answer::Reply(text.clone()), cx),
                Some(text),
            ),
            _ => {
                self.card_open(display, cx);
                return;
            }
        };
        let Err(why) = answered else {
            return;
        };
        let display_id = display;
        tracing::info!(
            "display {display_id}: notification answer not taken: {}",
            why.message()
        );
        // Too long to send: the card opens the field with what they typed,
        // for them to shorten.
        if let (Unanswered::Unfit, Some(text), Some(open)) = (why, draft, open)
            && !text.trim().is_empty()
        {
            self.core
                .update(cx, |core, _| core.displays.recall_help(display));
            self.reply_draft = Some((display, open, text));
            self.sync_card(cx);
            return;
        }
        // A Takeover began, or an older agent's request: open the display,
        // where the card or the Viewer shows what stands.
        self.card_open(display, cx);
    }

    /// Test hook: answer the display's Help Request as a click on the card
    /// or a notification's action would. True when it was answered.
    pub(crate) fn debug_answer_help(
        &mut self,
        id: DisplayId,
        answer: &str,
        text: String,
        via_notification: bool,
        request: Option<RequestId>,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        let open = |shell: &Self, cx: &mut Context<Self>| {
            shell
                .core
                .read(cx)
                .displays
                .get(id)
                .is_some_and(|d| d.requests.is_open(Kind::Help))
        };
        let was_open = open(self, cx);
        if via_notification {
            let action = match answer {
                "continue" => notify::Action::Continue,
                "reply" => notify::Action::Reply(text),
                "takeOver" => notify::Action::TakeOver,
                "open" => notify::Action::Open,
                other => return Err(format!("no notification action {other:?}")),
            };
            self.notification_action(id, request, action, cx);
            return Ok(was_open && !open(self, cx));
        }
        match answer {
            "continue" => Ok(self.answer_help(id, request, Answer::Continue, cx).is_ok()),
            "later" => {
                self.card_later(id, cx);
                Ok(false)
            }
            "takeOver" => {
                self.open_for_help(id, cx);
                Ok(was_open)
            }
            other => Err(format!("no Help Card answer {other:?}")),
        }
    }

    /// The user's own revoke, from the Viewer or Peek: the agent takes no
    /// more of their windows without asking. Nothing moves.
    pub(crate) fn revoke_access(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| {
            if let Some(access) = core.displays.access_mut(id)
                && access.revoke(None).unwrap_or(false)
            {
                tracing::info!("display {id}: the user revoked window access");
                crate::mac::recording::note(
                    id,
                    serde_json::json!({ "action": "windowAccess", "revoke": "user" }),
                );
                cx.notify();
            }
        });
    }

    /// Window counts for the status lines.
    pub(super) fn refresh_counts(&mut self, cx: &mut Context<Self>) {
        if !self.peek.shown() && !self.viewer_open {
            return;
        }
        self.sync_sidebar(cx);
        let ids: Vec<DisplayId> = self.known.iter().copied().collect();
        // The window list can wait on WindowServer; count off the UI thread.
        cx.spawn(async move |shell, cx| {
            let counts = cx
                .background_spawn(async move { windows::counts(&ids) })
                .await;
            shell
                .update(cx, |shell, cx| shell.show_counts(counts, cx))
                .ok();
        })
        .detach();
    }

    fn show_counts(
        &mut self,
        counts: std::collections::HashMap<DisplayId, usize>,
        cx: &mut Context<Self>,
    ) {
        if counts != self.window_counts {
            self.window_counts.clone_from(&counts);
            if self.setup.is_some() {
                self.push_setup(cx);
            }
        }
        let viewer_count = self
            .viewer_display
            .and_then(|id| counts.get(&id).copied())
            .unwrap_or(0);
        if let Some(peek) = self.peek.handle() {
            peek.update(cx, |peek, _, cx| {
                if peek.counts != counts {
                    peek.counts = counts;
                    cx.notify();
                }
            })
            .ok();
        }
        if let Some((viewer, _)) = &self.viewer {
            viewer
                .update(cx, |viewer, _, cx| {
                    viewer.count_sidebar(&self.window_counts, cx);
                    if viewer.count != viewer_count {
                        viewer.count = viewer_count;
                        cx.notify();
                    }
                })
                .ok();
        }
    }

    pub(crate) fn asking_count(&self) -> usize {
        self.icon.asking_count()
    }
}
