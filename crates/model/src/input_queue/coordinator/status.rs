use super::{EXECUTOR_AVAILABLE, InputQueue, Plan};
use crate::input_queue::{Owner, RequestId, Status};
use crate::model::{DisplayId, Displays};
use crate::popup_hold;
#[cfg(not(test))]
use crate::prelude::*;
use serde_json::{Value, json};

const LAPSED_NEXT: &str = "The user allowed this request, but the approval ended before it ran and they will not be asked about it again. Waiting or retrying the same operation returns at once. Make a new request to ask again, use a background alternative or request_help, then withdraw this one.";

impl InputQueue {
    /// Compact shared read-only queue summary across all sessions (`queue: [...]`, #412).
    /// Never exposes other sessions' raw `reason` or `operation` tokens.
    pub fn queue_summary<H>(&self, displays: &Displays<H>) -> Vec<Value> {
        self.queue
            .entries(self.now(), |owner| peer_label(displays, owner))
            .into_iter()
            .map(|e| e.to_json())
            .collect()
    }

    /// A waiting request the user has not allowed yet. Status stays queued
    /// for the agent either way; this only decides the card and the
    /// notification. Beside an open mode grant, an uncovered `ask_only`
    /// request (such as a Protected App action) still asks for Allow.
    pub fn asks(&self, id: RequestId) -> bool {
        let mode_grant = self.queue.mode_grant().is_some();
        (self.queue.grant().is_none() || mode_grant)
            && !self.approved.contains(&id)
            && !self.plans.get(&id).is_some_and(Plan::needs_popup_hold)
            && self.queue.request(id).is_some_and(|r| {
                r.status == Status::Queued
                    && !self.queue.grant_covers(r)
                    && (r.ask_only || !(self.gate.mode)().acts())
            })
    }

    /// In Auto or YOLO, a runnable request waiting for the mode to open a
    /// grant: no card, and the call keeps waiting.
    pub fn mode_waits(&self, id: RequestId) -> bool {
        self.queue.grant().is_none() && self.runs_by_mode(id)
    }

    /// Queued, and runs in a grant the mode opens.
    pub(super) fn runs_by_mode(&self, id: RequestId) -> bool {
        (self.gate.mode)().acts()
            && self.plans.contains_key(&id)
            && self
                .queue
                .request(id)
                .is_some_and(|r| r.status == Status::Queued && !r.front && !r.ask_only)
    }

    /// In Auto, whether real input on display `display` has waited
    /// `HANDS_LINE_MS` for the user's hands: its tile says so, with "Let
    /// the agent continue", which is the user's Allow. A click that needs
    /// a pop-up hold must keep waiting for Auto, so it cannot offer Allow.
    pub fn hands_line(&self, display: DisplayId) -> bool {
        self.hands_preview.contains(&display)
            || ((self.gate.mode)() == crate::autonomy::Mode::Auto
                && self.queue.waiting().any(|r| {
                    r.owner.display == display
                        && self.mode_waits(r.id)
                        && !self.plans.get(&r.id).is_some_and(Plan::needs_popup_hold)
                        && r.times.elapsed_ms(self.now()) >= crate::user_activity::HANDS_LINE_MS
                }))
    }

    pub fn approval_count(&self) -> usize {
        self.queue.waiting().filter(|r| self.asks(r.id)).count()
    }

    /// The display the queue's card shows, while it needs one: the first
    /// request still to ask about, or during a grant the user allowed,
    /// the grant's display. A grant the mode opened shows no card: only a
    /// request still to ask about beside it does (ADR 0025).
    pub fn card_display<H>(&self, displays: &Displays<H>) -> Option<DisplayId> {
        if self.queue.grant().is_some() && self.queue.mode_grant().is_none() {
            return self.grant_display(displays);
        }
        self.queue
            .waiting()
            .find(|r| self.asks(r.id))
            .map(|r| r.owner.display)
            .filter(|id| displays.get(*id).is_some())
    }

    /// The display an open grant names, for the card and the Input Bar:
    /// the first request still to ask about, the running loan's display,
    /// the first waiting request's, the last loan's while it is live, or
    /// any live display. None without a grant.
    pub fn grant_display<H>(&self, displays: &Displays<H>) -> Option<DisplayId> {
        self.queue.grant()?;
        self.queue
            .waiting()
            .find(|r| self.asks(r.id))
            .or_else(|| self.queue.active())
            .or_else(|| self.queue.waiting().next())
            .map(|r| r.owner.display)
            .or_else(|| {
                self.ran
                    .last()
                    .map(|(_, display, _)| *display)
                    .filter(|id| {
                        displays
                            .get(*id)
                            .is_some_and(crate::model::Display::is_live)
                    })
            })
            .or_else(|| displays.list.iter().find(|d| d.is_live()).map(|d| d.id))
            .filter(|id| displays.get(*id).is_some())
    }

    /// When a request was asked, allowed, started and ended, in
    /// milliseconds since 1970, and the waits between, in milliseconds.
    fn timing(&self, id: RequestId, times: &crate::input_queue::Times) -> Value {
        let walls = self.walls.get(&id).copied().unwrap_or_default();
        json!({
            "askedAt": walls.asked,
            "allowedAt": walls.allowed,
            "startedAt": walls.started,
            "endedAt": walls.ended,
            "approvalMs": times.approval_ms(),
            "turnMs": times.turn_ms(),
            "runMs": times.run_ms(),
        })
    }

    pub fn elapsed_seconds(&self) -> Option<u64> {
        self.queue
            .grant()
            .map(|grant| self.now().saturating_sub(grant.since_ms) / 1000)
    }

    /// How long the grant has had nothing to run, which ends it at
    /// `IDLE_MS`. None while a request runs or waits to run.
    pub fn idle_seconds(&self) -> Option<u64> {
        self.queue
            .grant()
            .and_then(|grant| grant.idle_since_ms)
            .map(|idle| self.now().saturating_sub(idle) / 1000)
    }

    /// How long the grant has been held for a pop-up a real click opened,
    /// which ends it at `POPUP_HOLD_CAP_MS` (ADR 0028). None with no hold.
    pub fn popup_hold_seconds(&self) -> Option<u64> {
        let hold = self.queue.popup_hold()?;
        let since = hold.until_ms.saturating_sub(popup_hold::POPUP_HOLD_CAP_MS);
        Some(self.now().saturating_sub(since) / 1000)
    }

    /// Only this owner's requests cross the agent protocol. Other agents'
    /// raw reasons and operation tokens stay in the user's UI; the compact
    /// shared `queue` summary exposes only peer, opt-in purpose (<=40 chars),
    /// elapsed seconds, and state.
    pub fn status_with_queue<H>(
        &self,
        displays: &Displays<H>,
        owner: &Owner,
        request_id: Option<RequestId>,
        paused: bool,
    ) -> Value {
        let requests: Vec<_> = self
            .queue
            .requests()
            .filter(|request| {
                &request.owner == owner && request_id.is_none_or(|id| id == request.id)
            })
            .map(|request| {
                let position = self
                    .queue
                    .waiting()
                    .position(|r| r.id == request.id)
                    .map(|p| p + 1);
                let state = match request.status {
                    Status::Queued if paused => "takeover",
                    Status::Queued if request.front => "waiting_for_app",
                    Status::Queued if self.queue.grant_covers(request) => "approved",
                    // Nothing will ask the user again, so nothing is left
                    // to wait for.
                    Status::Queued if self.approved.contains(&request.id) => "approval_lapsed",
                    Status::Queued => "queued",
                    Status::Running => "running",
                    Status::Stopping(_) => "stopping",
                    Status::Stopped(_) => "stopped",
                    Status::Completed => "completed",
                    Status::Declined => "declined",
                };
                json!({
                    "requestId": request.id,
                    "state": state,
                    "reason": request.reason,
                    "position": position,
                    "next": (state == "approval_lapsed").then_some(LAPSED_NEXT),
                    "stopReason": match request.status {
                        Status::Stopped(why) | Status::Stopping(why) => Some(format!("{why:?}")),
                        _ => None,
                    },
                    "failure": self.failures.get(&request.id),
                    "sent": request.sent,
                    "runnable": self.plans.contains_key(&request.id)
                        || self.fronts.contains_key(&request.id),
                    "elapsedSeconds": seconds(request.times.elapsed_ms(self.now())),
                    "timing": self.timing(request.id, &request.times),
                    "waitingOn": match state {
                        "queued" if self.mode_waits(request.id) => Some(
                            crate::autonomy::mode_waiting_on(
                                request.attached(),
                                self.waits.get(&request.id).copied(),
                            ),
                        ),
                        "queued" if self.asks(request.id) => Some("approval"),
                        "approved" => Some("turn"),
                        "waiting_for_app" if !request.attached() => Some("detached"),
                        _ => None,
                    },
                    "lastWaitingOn": self
                        .waits
                        .get(&request.id)
                        .filter(|_| !request.attached() && self.mode_waits(request.id))
                        .map(|wait| wait.waiting_on()),
                })
            })
            .collect();
        json!({
            "executorAvailable": EXECUTOR_AVAILABLE,
            "mode": (self.gate.mode)().as_str(),
            "grantActive": self.queue.grant().is_some(),
            "openedBy": self.queue.grant().map(|_| match self.queue.mode_grant() {
                Some(_) => "mode",
                None => "user",
            }),
            "elapsedSeconds": self.elapsed_seconds(),
            "popupHold": self.queue.popup_hold().map(|hold| json!({
                "windowId": hold.window,
                "displayId": hold.owner.display,
                "secondsLeft": seconds(hold.until_ms.saturating_sub(self.now())),
            })),
            "waiting": self.queue.waiting().count(),
            "queue": self.queue_summary(displays),
            "requests": requests,
            "note": "Only completed means the action ran: with the user's pointer, or for waiting_for_app through the background route once the user's window of that app no longer had focus. waiting_for_app waits for that, for up to 10 minutes from its ask, and runs only while a call waits on it: with waitingOn detached, nothing runs it until you call input_queue wait or repeat the same action. withdraw of one answers once it is over: completed means it finished, and stopped with sent true that part of its input went out, so check sent before you retry. approved means allowed and waiting its turn; a request made with input_queue's request action is then answered: retry the drag or click with real_input while the approval lasts. elapsedSeconds at the top is how long the current approval has lasted, null with none; popupHold names the pop-up a real_input click opened while Agent Screen keeps its app in front for it, until the next input on that display, null with none; a request's elapsedSeconds runs from your ask to its end, or to now. timing gives when it was asked, allowed, started and ended, in milliseconds since 1970: approvalMs is the user's time, turnMs the wait for its turn, runMs the run with the user's pointer. In Auto or YOLO, waitingOn of a queued request says what keeps the mode from running it: userActive, composing, secureInput, systemPrompt or locked from the last look at the user's hands; observerUnavailable, armedHoldUnavailable or inputBusy while Agent Screen can't open a grant yet, and it looks again by itself; noUserScreen when no screen can show the red glow, as while the user's displays sleep, or glowUnproven when nothing proves that it would show on every screen, as while displays change, which both end your wait at once, as real input runs only while the glow shows, and a request the glow left while it waited is stopped, never run later (it needs one of the user's screens on or, with none of theirs connected, as with the lid closed, every connected Agent Display on); pending before the first look; detached when no call waits on it, so nothing runs it until you call input_queue wait or retry the same action. lastWaitingOn then says what held it back as your call left.",
        })
    }
}

/// Milliseconds as seconds with one decimal.
#[expect(
    clippy::cast_precision_loss,
    reason = "tenths of a second stay far below 2^52"
)]
pub(super) fn seconds(ms: u64) -> f64 {
    (ms / 100) as f64 / 10.0
}

pub(super) fn peer_label<H>(displays: &Displays<H>, owner: &Owner) -> String {
    displays
        .get(owner.display)
        .and_then(|d| {
            d.owner
                .as_ref()
                .map(|o| crate::window_turn::peer(&o.client, &o.title))
        })
        .unwrap_or_else(|| format!("display-{}", owner.display))
}
