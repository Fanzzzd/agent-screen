use super::Core;
use crate::model::{DisplayId, EndReason};
use gpui::Context;

impl Core {
    /// The live display a loan's real input is about to go to, with what
    /// proves now whose its windows are.
    pub(crate) fn loan_stage(&mut self, id: DisplayId) -> Option<crate::loan::Stage> {
        self.displays.get(id).filter(|d| d.is_live())?;
        self.sync_user_made(id);
        let forwarder = self.forwarder(id);
        let grant = self.input_queue.queue.grant().map(|grant| grant.id);
        let popup = self.last_popup.in_grant(grant);
        let d = self.displays.get(id)?;
        Some(crate::loan::Stage::new(d, forwarder, popup))
    }

    /// The user picked an Autonomy Mode, in Settings or the menu: Ask or
    /// Auto at once, YOLO from the confirmation only (ADR 0025).
    pub(crate) fn choose_autonomy(
        &mut self,
        mode: agent_screen_model::autonomy::Mode,
        source: crate::autonomy::Source,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = self.autonomy.choose(mode, source);
        if changed {
            self.autonomy_changed(cx);
        }
        changed
    }

    pub(crate) fn set_user_displays(
        &mut self,
        on: bool,
        source: crate::autonomy::Source,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = self.autonomy.set_user_displays(on, source);
        if changed {
            if !on {
                let ids: Vec<DisplayId> = self
                    .displays
                    .list
                    .iter()
                    .filter(|d| d.is_user_display())
                    .map(|d| d.id)
                    .collect();
                for id in ids {
                    self.end(id, EndReason::ClosedByUser, cx);
                }
            }
            cx.notify();
        }
        changed
    }

    pub(crate) fn set_unrestricted(
        &mut self,
        on: bool,
        source: crate::autonomy::Source,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = self.autonomy.set_unrestricted(on, source);
        if changed {
            self.wake_autonomy_waiters();
            cx.notify();
        }
        changed
    }

    /// Receive a wakeup when the user changes Autonomy Mode or `unrestricted`
    /// while a Window Request card is open (#414).
    pub(crate) fn watch_autonomy(&mut self) -> futures::channel::oneshot::Receiver<()> {
        let (tx, rx) = futures::channel::oneshot::channel();
        self.autonomy_waiters.push(tx);
        rx
    }

    fn wake_autonomy_waiters(&mut self) {
        for tx in self.autonomy_waiters.drain(..) {
            tx.send(()).ok();
        }
    }

    /// Stop in Auto or YOLO: the chord, the Input Bar's Stop or the menu's.
    /// The mode goes to Ask.
    pub(crate) fn stop_autonomy(
        &mut self,
        source: crate::autonomy::Source,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = self.autonomy.stop(source);
        if changed {
            self.autonomy_changed(cx);
        }
        changed
    }

    /// What a change of mode does to work in progress.
    fn autonomy_changed(&mut self, cx: &mut Context<Self>) {
        let mode = self.autonomy.mode();
        crate::autonomy::sync_monitor(mode);
        // Stop mode-only requests before the approval card is drawn, even
        // if the user's hands were busy and no grant opened (ADR 0025).
        if !mode.acts() {
            if self.input_queue.queue.mode_grant().is_some() {
                self.input_queue.revoke();
            } else {
                self.input_queue.tick();
            }
        }
        self.wake_autonomy_waiters();
        cx.notify();
    }

    /// The user takes the display over: by their first input in the
    /// Viewer, Take Over, or by telling the agent in chat. The agent's
    /// input stops and Window Access pauses. False when nothing changed.
    pub(crate) fn take_over(&mut self, id: DisplayId, cx: &mut Context<Self>) -> bool {
        let effects = self.displays.begin_takeover(id);
        let changed = !effects.is_empty();
        self.apply(effects, cx);
        changed
    }

    /// The user hands the display back: by Let … Continue in the Viewer or
    /// on the card, or by telling the agent in chat. One action for all of
    /// them. False when the user wasn't in control.
    pub(crate) fn hand_back(&mut self, id: DisplayId, cx: &mut Context<Self>) -> bool {
        let effects = self.displays.end_takeover(id);
        let changed = !effects.is_empty();
        self.apply(effects, cx);
        changed
    }

    /// The user's input the Viewer forwarded, in order, through the one
    /// entry: the first takes its display over, and a Takeover's watch
    /// notes the rest (ADR 0027). Each decision on a Takeover the user
    /// didn't make admits it first, so it never races a press already
    /// sent to the display.
    pub(crate) fn user_input(&mut self, cx: &mut Context<Self>) {
        for (id, input) in crate::mac::viewer_input::take_input() {
            let effects = self.displays.user_input(id, input);
            self.apply(effects, cx);
            crate::transit::viewer_input(self, id);
        }
    }

    /// The user operated display `id` outside its picture, as from its
    /// menu bar's menus: input like a press there, after what the Viewer
    /// forwarded before it.
    pub(crate) fn user_touched(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        self.user_input(cx);
        let input = agent_screen_model::takeover_end::UserInput {
            at: std::time::Instant::now(),
            epoch: self.displays.takeover(id).epoch,
            takes_over: true,
            held: self.displays.takeover_press_held(id),
        };
        let effects = self.displays.user_input(id, input);
        self.apply(effects, cx);
    }

    /// The agent saw its step done after Done Signal `signal` and ends
    /// the Takeover itself; the hand-back's transition (ADR 0027).
    pub(crate) fn agent_resume(
        &mut self,
        id: DisplayId,
        signal: u64,
        reason: &str,
        cx: &mut Context<Self>,
    ) -> Result<agent_screen_model::takeover_end::Signal, agent_screen_model::takeover_end::Refused>
    {
        self.user_input(cx);
        let (signal, effects) =
            self.displays
                .agent_resume(id, signal, std::time::Instant::now())?;
        tracing::info!(
            "display {id}: the agent ended the Takeover after a Done Signal ({}): {reason:?}",
            signal.tag()
        );
        self.apply(effects, cx);
        cx.notify();
        Ok(signal)
    }
}
