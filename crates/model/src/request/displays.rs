use super::{
    Answer, Ask, ControlAsk, Effect, HelpAsked, Kind, NamedWindow, Request, RequestId, Resolution,
    Unanswered, Wait, Woken, reply_text,
};
use crate::held::Held;
use crate::host::Instant;
use crate::model::{Display, DisplayId, Displays};
#[cfg(not(test))]
use crate::prelude::*;
use futures_channel::oneshot;

impl<H> Display<H> {
    /// The request the card asks about on this display, if it is live.
    pub fn asking(&self) -> Option<&Request> {
        self.is_live()
            .then(|| self.requests.on_card(self.takeover))
            .flatten()
    }

    /// The display's open request of `kind`, if it is live: the menu bar
    /// icon and the notifications show each one, in a Takeover too.
    pub fn open_request(&self, kind: Kind) -> Option<&Request> {
        self.is_live().then(|| self.requests.get(kind)).flatten()
    }
}

impl<H> Displays<H> {
    fn live_mut(&mut self, id: DisplayId) -> Option<&mut Display<H>> {
        self.get_mut(id).filter(|d| d.is_live())
    }

    /// Open a Help Request, replacing an earlier one. When the user
    /// answered the agent's last one after its wait ended, an asker that
    /// understands answers hears that answer instead, outside a Takeover.
    /// None when the display isn't live.
    pub fn request_help(
        &mut self,
        id: DisplayId,
        reason: String,
        steps: Vec<String>,
        answers: bool,
    ) -> Option<HelpAsked> {
        let d = self.live_mut(id)?;
        if answers
            && !d.takeover
            && let Some(woken) = d.requests.unheard.take()
        {
            return Some(HelpAsked::Answered(woken));
        }
        if !answers {
            // It would read the answer as "You have control".
            d.requests.unheard = None;
        }
        let ask = Ask::Help {
            reason,
            steps,
            answers,
        };
        Some(HelpAsked::Opened(d.requests.open(ask, None)))
    }

    /// The agent no longer needs the user: its Help Request ends as
    /// Withdrawn. A wait hears that, unless the user is in control, which
    /// it still waits out.
    pub fn withdraw_help(&mut self, id: DisplayId) -> bool {
        let Some(d) = self.get_mut(id) else {
            return false;
        };
        if d.requests
            .resolve(Kind::Help, Resolution::Withdrawn)
            .is_none()
        {
            return false;
        }
        if !d.takeover {
            d.requests
                .wake(Woken::of(Some(Kind::Help), Resolution::Withdrawn));
        }
        true
    }

    /// The user put the display's Help Request off with Later.
    pub fn put_off_help(&mut self, id: DisplayId) -> bool {
        let Some(request) = self
            .get_mut(id)
            .and_then(|d| d.requests.open.iter_mut().find(|r| r.kind() == Kind::Help))
        else {
            return false;
        };
        request.put_off = true;
        true
    }

    /// The user went back to a Help Request they put off, as by replying
    /// from its notification: the card shows it again.
    pub fn recall_help(&mut self, id: DisplayId) {
        if let Some(request) = self
            .get_mut(id)
            .and_then(|d| d.requests.open.iter_mut().find(|r| r.kind() == Kind::Help))
        {
            request.put_off = false;
        }
    }

    /// Ask the user for a window, replacing an earlier Window Request,
    /// whose waiter hears Replaced. The receiver gets this one's end.
    /// `held`: another Agent Session or a Review Display holds the window,
    /// and the card names it (ADR 0017).
    pub fn request_window(
        &mut self,
        id: DisplayId,
        window: NamedWindow,
        held: Option<Held>,
    ) -> Option<(RequestId, oneshot::Receiver<Resolution>)> {
        let d = self.live_mut(id)?;
        let (tx, rx) = oneshot::channel();
        Some((d.requests.open(Ask::Window { window, held }, Some(tx)), rx))
    }

    /// The Window Request `request` went unanswered for too long. False
    /// when it had ended already.
    pub fn time_out_window(&mut self, id: DisplayId, request: RequestId) -> bool {
        let Some(d) = self.get_mut(id) else {
            return false;
        };
        if d.requests.get(Kind::Window).map(|r| r.id) != Some(request) {
            return false;
        }
        d.requests
            .resolve(Kind::Window, Resolution::TimedOut)
            .is_some()
    }

    /// Like `time_out_window`, but also requires display `id` to still belong
    /// to `lifetime` so an expired timer from an ended display can never time
    /// out a replacement display's request sharing the same handle and ID.
    pub fn time_out_window_in_lifetime(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        request: RequestId,
    ) -> bool {
        let Some(d) = self.get_mut(id) else {
            return false;
        };
        if d.lifetime != lifetime || d.requests.get(Kind::Window).map(|r| r.id) != Some(request) {
            return false;
        }
        d.requests
            .resolve(Kind::Window, Resolution::TimedOut)
            .is_some()
    }

    /// Withdraw an open Window Request matching `(lifetime, request)` when a
    /// mode change (Ask -> Auto/YOLO or turning on Unrestricted) makes the
    /// card unnecessary (#414). Returns true if the matching request was
    /// withdrawn.
    pub fn withdraw_window_in_lifetime(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        request: RequestId,
    ) -> bool {
        let Some(d) = self.get_mut(id) else {
            return false;
        };
        if d.lifetime != lifetime || d.requests.get(Kind::Window).map(|r| r.id) != Some(request) {
            return false;
        }
        d.requests
            .resolve(Kind::Window, Resolution::Withdrawn)
            .is_some()
    }

    /// Replace any open Window Request on `id` when a newer request or Auto
    /// wait takes over the display, so two actionable requests can never sit
    /// open at once (#414).
    pub fn cancel_window_request(&mut self, id: DisplayId) -> bool {
        let Some(d) = self.get_mut(id) else {
            return false;
        };
        d.requests
            .resolve(Kind::Window, Resolution::Replaced)
            .is_some()
    }

    /// During a Takeover, ask the user to hand the display back. One
    /// request per display: asking again while one is open changes
    /// nothing, so the user isn't notified twice, and the agent waits on.
    /// The agent's ask takes the place of the one Agent Screen opened when
    /// the user left the Viewer (ADR 0027).
    pub fn request_control(&mut self, id: DisplayId, reason: String) -> ControlAsk {
        match self.live_mut(id) {
            Some(d) if d.takeover => {
                if let Some(Ask::Control { left: false, .. }) =
                    d.requests.get(Kind::Control).map(|r| &r.ask)
                {
                    ControlAsk::AlreadyAsked
                } else {
                    let ask = Ask::Control {
                        reason,
                        left: false,
                    };
                    d.requests.open(ask, None);
                    ControlAsk::Asked
                }
            }
            _ => ControlAsk::NotNeeded,
        }
    }

    /// The agent no longer needs the display back. The Takeover goes on,
    /// and so does a wait for it.
    pub fn withdraw_control_request(&mut self, id: DisplayId) -> bool {
        self.get_mut(id).is_some_and(|d| {
            d.requests.agent_asked_control()
                && d.requests
                    .resolve(Kind::Control, Resolution::Withdrawn)
                    .is_some()
        })
    }

    /// The user takes the display over. Only a live Agent Display has an
    /// Agent Session to refuse. Empty when nothing changed.
    pub fn begin_takeover(&mut self, id: DisplayId) -> Vec<Effect> {
        let changed = match self.live_mut(id) {
            Some(d) if !d.takeover && d.kind.capabilities().allows_takeover => {
                d.takeover = true;
                d.takeover_watch.reset();
                true
            }
            _ => false,
        };
        if changed {
            self.publish_recorded_owners();
            vec![Effect::Takeover {
                display: id,
                takeover: self.takeover(id),
            }]
        } else {
            Vec::new()
        }
    }

    /// The user hands the display back, through the interface or their
    /// words in the conversation (ADR 0004). This answers a Control
    /// Request with `HandedBack` and a Help Request with `TookOver`, and the
    /// agent's waits hear the Help Request's end first: the user stepped in
    /// for it. With no Help Request open, an answer the agent hasn't heard
    /// comes as `TookOver` too, as the Takeover came after it; else the plain
    /// hand-back. Empty when the user wasn't in control.
    pub fn end_takeover(&mut self, id: DisplayId) -> Vec<Effect> {
        let Some(d) = self.get_mut(id).filter(|d| d.takeover) else {
            return Vec::new();
        };
        d.takeover = false;
        d.takeover_watch.reset();
        let control = d
            .requests
            .resolve(Kind::Control, Resolution::HandedBack)
            .is_some();
        let help = d
            .requests
            .resolve(Kind::Help, Resolution::TookOver)
            .is_some();
        // The user answered, then took over: the Takeover supersedes the
        // answer, and things may have changed since. A Reply's words or a
        // Give's window still go to the agent with it.
        let unheard = d.requests.unheard.take();
        let woken = if help || unheard.is_some() {
            Woken::took_over(unheard)
        } else {
            Woken::of(control.then_some(Kind::Control), Resolution::HandedBack)
        };
        d.requests.wake(woken);
        self.publish_recorded_owners();
        vec![Effect::Takeover {
            display: id,
            takeover: self.takeover(id),
        }]
    }

    /// The user answers the display's request of `kind`. `request` is the
    /// one they saw, when the card or notification knows it: an answer to
    /// a request the agent has replaced since changes nothing. The answers:
    /// - Help: Continue, or Reply with their words, both outside a Takeover
    ///   and only for an asker that understands them.
    /// - Control: Continue hands the display back; Keep leaves the Takeover.
    /// - Window: Give hands the window over; Keep leaves it theirs.
    ///
    /// A Handover the user makes with Give answers a Help Request too; see
    /// `commit_hand_over`. `at`: when the user answered.
    pub fn answer(
        &mut self,
        id: DisplayId,
        kind: Kind,
        request: Option<RequestId>,
        answer: Answer,
        at: Instant,
    ) -> Result<Vec<Effect>, Unanswered> {
        // Another session took the user's window while the card was open.
        let claimed = kind == Kind::Window
            && self
                .get(id)
                .and_then(|d| d.requests.window())
                .is_some_and(|w| self.owned_elsewhere(id, w.target));
        let d = self
            .live_mut(id)
            .filter(|d| {
                d.requests
                    .get(kind)
                    .is_some_and(|r| request.is_none_or(|id| r.id == id))
            })
            .ok_or(Unanswered::NotOpen)?;
        let resolution = match (kind, answer) {
            (Kind::Control, Answer::Continue) => return Ok(self.end_takeover(id)),
            (Kind::Help, _) if d.takeover => return Err(Unanswered::InTakeover),
            (Kind::Help, _) if !d.requests.help_answers() => return Err(Unanswered::Unfit),
            (Kind::Help, Answer::Continue) => Resolution::Continue,
            (Kind::Help, Answer::Reply(text)) => {
                Resolution::Instructions(reply_text(&text).ok_or(Unanswered::Unfit)?)
            }
            (Kind::Control, Answer::Keep) => Resolution::Kept,
            (Kind::Window, Answer::Keep) => Resolution::Declined,
            (Kind::Window, Answer::Give) => {
                let window = d.requests.window().cloned().ok_or(Unanswered::NotOpen)?;
                let held = d.requests.window_held().is_some();
                // Another session's window: the waiting place_window looks
                // for its holder again and moves it from there, as a
                // Placement (ADR 0017).
                if held {
                    d.requests.resolve(kind, Resolution::HandedOver(window));
                    return Ok(Vec::new());
                }
                // The user's window, but another session holds it now:
                // nothing moves, and the asker asks again, naming it.
                if claimed {
                    d.requests.resolve(kind, Resolution::Claimed);
                    return Ok(Vec::new());
                }
                d.requests
                    .resolve(kind, Resolution::HandedOver(window.clone()));
                return Ok(vec![Effect::HandOver {
                    display: id,
                    target: window.target,
                }]);
            }
            _ => return Err(Unanswered::Unfit),
        };
        d.requests.resolve(kind, resolution.clone());
        // The user keeps control on purpose: no Done Signal issued before
        // it can end the Takeover (ADR 0027).
        if resolution == Resolution::Kept {
            d.takeover_watch.keep(at);
        }
        d.requests.wake(Woken::of(Some(kind), resolution));
        Ok(Vec::new())
    }

    /// The user gave `window` to display `id` with Give: it answers the
    /// display's open Help Request, outside a Takeover and for an asker
    /// that understands it. True when it did.
    pub(crate) fn user_gave(&mut self, id: DisplayId, window: NamedWindow) -> bool {
        self.answer_help_with(id, Resolution::HandedOver(window))
    }

    fn answer_help_with(&mut self, id: DisplayId, resolution: Resolution) -> bool {
        let Some(d) = self
            .live_mut(id)
            .filter(|d| !d.takeover && d.requests.help_answers())
        else {
            return false;
        };
        d.requests.resolve(Kind::Help, resolution.clone());
        d.requests.wake(Woken::of(Some(Kind::Help), resolution));
        true
    }

    /// The agent relayed the user's answer from the conversation itself,
    /// so no later wait needs to hear it again.
    pub fn forget_unheard(&mut self, id: DisplayId) {
        if let Some(d) = self.get_mut(id) {
            d.requests.unheard = None;
        }
    }

    /// Every request of display `id` ends with it.
    pub(crate) fn end_requests(&mut self, id: DisplayId) {
        if let Some(d) = self.get_mut(id) {
            d.requests.end();
        }
    }

    /// Wait until the agent may go on: the user hands the display back or
    /// answers its Help Request, keeps control after a Control Request, or
    /// the display ends. A Help Request's answer that came while nobody
    /// waited comes at once, unless the user is in control now: a Takeover
    /// wins, and the hand-back brings it. The caller adds the timeout.
    pub fn wait_for_control(&mut self, id: DisplayId) -> Wait {
        let Some(d) = self.get_mut(id) else {
            return Wait::Now(Woken::of(None, Resolution::Ended));
        };
        if d.is_ended() {
            return Wait::Now(Woken::of(None, Resolution::Ended));
        }
        if !d.takeover
            && let Some(woken) = d.requests.unheard.take()
        {
            return Wait::Now(woken);
        }
        if !d.awaits_user() {
            return Wait::Now(Woken::of(None, Resolution::HandedBack));
        }
        d.requests.waiters.retain(|w| !w.is_canceled());
        let (tx, rx) = oneshot::channel();
        d.requests.waiters.push(tx);
        Wait::Later(rx)
    }

    /// What a wait that timed out was waiting on: a Control Request, else
    /// the Help Request. In a Takeover with no Control Request it waited on
    /// the user, who is still operating the display: None.
    pub fn waiting_on(&self, id: DisplayId) -> Option<Kind> {
        let d = self.get(id)?;
        if d.requests.agent_asked_control() {
            Some(Kind::Control)
        } else {
            (d.requests.is_open(Kind::Help) && !d.takeover).then_some(Kind::Help)
        }
    }
}
