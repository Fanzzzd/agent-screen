use super::Core;
use crate::model::{DisplayId, EndReason};
use gpui::Context;

impl Core {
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
        // To Ask: a grant the mode opened ends, with restoration; waiting
        // requests show the approval card again (ADR 0025).
        if !mode.acts() && self.input_queue.queue.mode_grant().is_some() {
            self.input_queue.revoke();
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

    /// The user's input on display `id` in the Viewer: it takes the
    /// display over, and the Takeover's watch notes it (ADR 0027).
    pub(crate) fn user_touched(&mut self, id: DisplayId, cx: &mut Context<Self>) -> bool {
        let changed = self.take_over(id, cx);
        // Viewer Passthrough stopped the agent's input before the user's
        // press went (`input::user_takes`): it goes on when no Takeover
        // came of it.
        if crate::mac::input::acknowledged(id)
            && self
                .displays
                .get(id)
                .is_some_and(|d| d.is_live() && !d.takeover)
            && let Some(forwarder) = self.forwarders.get(&id)
        {
            forwarder.stop_agent(false);
        }
        self.displays
            .note_takeover_input(id, std::time::Instant::now());
        changed
    }

    /// Any input the Viewer forwarded to display `id`, with a press still
    /// `held` after it: the Takeover's watch notes it (ADR 0027).
    pub(crate) fn viewer_input(&mut self, id: DisplayId, held: bool) {
        self.displays
            .note_takeover_press(id, std::time::Instant::now(), held);
        crate::transit::viewer_input(self, id);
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
        let (signal, effects) = crate::mac::passthrough::with_resolved_input(id, || {
            self.displays
                .agent_resume(id, signal, std::time::Instant::now())
        })
        .ok_or(agent_screen_model::takeover_end::Refused::RecentInput(
            std::time::Duration::ZERO,
        ))??;
        tracing::info!(
            "display {id}: the agent ended the Takeover after a Done Signal ({}): {reason:?}",
            signal.tag()
        );
        self.apply(effects, cx);
        cx.notify();
        Ok(signal)
    }
}
