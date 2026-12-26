use super::{Shell, main_screen_name, user_screens};
use crate::model::{DisplayId, WindowTarget};
use gpui::{App, Context};
use std::time::{Duration, Instant};
use window::{Flow, Subject};

mod window;

#[derive(Default)]
pub(super) struct RegatherState {
    /// A newer regather supersedes window moves but keeps pending observations.
    generation: u64,
    running: Option<u64>,
    claim_checks: agent_screen_model::regather::ClaimChecks,
    claim_timer: Option<gpui::Task<()>>,
}

enum RegatherRecord {
    /// A newer regather started: this one stops.
    Superseded,
    /// The record is gone, or the display ended.
    Gone,
    /// The record is there; `left` marks that the window left on its own.
    Recorded { left: bool },
}

impl Shell {
    /// Stock AeroSpace manages every display, virtual ones included, and may
    /// show one of the user's workspaces on a new Agent Display. After a
    /// display change, move such a workspace back to the monitor it was on,
    /// then show and focus what the user had before. Workspaces
    /// force-assigned to a monitor number cannot move; those become
    /// conflicts the menu explains. While nothing needs fixing, note where
    /// the user's workspaces are, for the next time.
    /// The displays changed. When one comes or goes, macOS moves the others
    /// and may drop their windows on the user's screen, where AeroSpace
    /// tiles them in the user's workspace, or on a spare, a unit twin or
    /// another session's display. Put each window of a live Agent Display
    /// back on the display it is recorded on (#291).
    ///
    /// `agent_screen_model::regather` decides each pass. Before each move,
    /// return and record dropped, the window must still be recorded there
    /// and this regather still the latest: a Take Back or a newer display
    /// change meanwhile wins. A window that doesn't leave on its return
    /// keeps its record.
    ///
    /// A window its app or the user moves to the user's screen meanwhile is
    /// left there and its record marked. Each look reads the mark from the
    /// record, so this regather and the next leave the window there, and a
    /// placement that drops the mark meanwhile is heeded at the next look.
    pub(super) fn schedule_regather(&mut self, cx: &mut Context<Self>) {
        use agent_screen_model::regather::{self, Regather, Step};
        self.schedule_claim_checks(cx);
        self.regather.generation += 1;
        let generation = self.regather.generation;
        self.regather.running = Some(generation);
        self.gather_stray_spaces(cx);
        cx.spawn(async move |this, cx| {
            let mut state = Regather::new();
            let mut pass = 0;
            while state.runs(pass) {
                cx.background_executor()
                    .timer(Duration::from_millis(regather::wait_before(pass)))
                    .await;
                pass += 1;
                let Ok(Some(windows)) = this.update(cx, |shell, cx| {
                    let latest = shell.regather.generation == generation;
                    if latest {
                        // A window on a Space its display doesn't show is in
                        // no list of what shows: move it back first.
                        shell.gather_stray_spaces(cx);
                    }
                    latest.then(|| shell.recorded_live(cx))
                }) else {
                    return;
                };
                let keys: Vec<regather::Key> =
                    windows.iter().map(|&(id, t)| (t.window_id, id)).collect();
                state.retain(&keys);
                for (id, target) in windows {
                    let subject = Subject {
                        this: &this,
                        generation,
                        id,
                        target,
                    };
                    match subject.owns(cx) {
                        None => return,
                        Some(false) => continue,
                        Some(true) => {}
                    }
                    let look = subject.look(cx).await;
                    if look.on_hidden_space {
                        subject.on_hidden_space(cx).await;
                        continue;
                    }
                    let marked = match subject.marked(cx) {
                        RegatherRecord::Superseded => return,
                        RegatherRecord::Gone => continue,
                        RegatherRecord::Recorded { left } => left,
                    };
                    let place = look.place;
                    let window = target.window_id;
                    if look.may_be_users_move {
                        state.user_may_have_moved(window, id);
                    }
                    let flow = match state.step(window, id, place, marked) {
                        Step::Stay => Flow::Next,
                        Step::Back => {
                            tracing::info!(
                                "window {window} is back on display {id} after the displays changed"
                            );
                            Flow::Next
                        }
                        Step::PutBack => subject.put_back(cx, &mut state, &look, place).await,
                        Step::Vanished => {
                            subject.vanished(cx);
                            Flow::Next
                        }
                        Step::Left => {
                            subject.left(cx, look.frame);
                            Flow::Next
                        }
                        Step::Returned => {
                            subject.returned(cx);
                            Flow::Next
                        }
                        Step::HandToUser => subject.hand_to_user(cx, &mut state).await,
                    };
                    if matches!(flow, Flow::Stop) {
                        return;
                    }
                }
            }
            this.update(cx, |shell, _| {
                if shell.regather.running == Some(generation) {
                    shell.regather.running = None;
                }
            })
            .ok();
        })
        .detach();
    }

    /// Only the frame checks share this timer. Window moves still stop
    /// when superseded, and their AX calls never block the timer.
    fn schedule_claim_checks(&mut self, cx: &mut Context<Self>) {
        if !self.regather.claim_checks.schedule(Instant::now()) {
            return;
        }
        let core = self.core.clone();
        self.regather.claim_timer = Some(cx.spawn(async move |this, cx| {
            while let Ok(Some(deadline)) =
                this.update(cx, |shell, _| shell.regather.claim_checks.next_deadline())
            {
                cx.background_executor()
                    .timer(deadline.saturating_duration_since(Instant::now()))
                    .await;
                crate::core::heal_claims(&core, cx).await;
                this.update(cx, |shell, _| {
                    shell
                        .regather
                        .claim_checks
                        .completed(deadline, Instant::now());
                })
                .ok();
            }
        }));
    }

    /// The windows recorded on live Agent Displays.
    fn recorded_live(&self, cx: &App) -> Vec<(DisplayId, WindowTarget)> {
        self.core
            .read(cx)
            .displays
            .virtual_displays()
            .filter(|d| !d.is_ended())
            .flat_map(|d| d.records.values().map(move |r| (d.id, r.target)))
            .collect()
    }

    /// None once a newer regather started; else whether `target` is still
    /// recorded on live display `id`.
    fn regather_owns(
        &self,
        generation: u64,
        id: DisplayId,
        target: WindowTarget,
        cx: &App,
    ) -> Option<bool> {
        match self.regather_record(generation, id, target, cx) {
            RegatherRecord::Superseded => None,
            RegatherRecord::Gone => Some(false),
            RegatherRecord::Recorded { .. } => Some(true),
        }
    }

    fn regather_record(
        &self,
        generation: u64,
        id: DisplayId,
        target: WindowTarget,
        cx: &App,
    ) -> RegatherRecord {
        if self.regather.generation != generation {
            return RegatherRecord::Superseded;
        }
        self.core
            .read(cx)
            .displays
            .get(id)
            .filter(|d| !d.is_ended())
            .and_then(|d| d.records.get(&target.window_id))
            .filter(|r| r.target == target)
            .map_or(RegatherRecord::Gone, |r| RegatherRecord::Recorded {
                left: r.left,
            })
    }

    /// Where `window`, recorded on `id`, came from.
    fn record_home(&self, id: DisplayId, window: u32, cx: &App) -> Option<crate::model::Home> {
        self.core
            .read(cx)
            .displays
            .get(id)
            .and_then(|d| d.records.get(&window))
            .and_then(|r| r.home.clone())
    }

    fn regather_forget(&mut self, id: DisplayId, window: u32, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| {
            core.displays.forget_on(id, window);
            cx.notify();
        });
    }

    /// A regather saw `window` leave display `id` on its own (`left`), or
    /// come home again.
    fn regather_mark(&mut self, id: DisplayId, window: u32, left: bool, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, _| core.displays.mark_left_on(id, window, left));
    }

    /// For `debugRegather`: the latest display change's regather and
    /// whether it still runs.
    pub(crate) fn regather_status(&self) -> (u64, bool) {
        (self.regather.generation, self.regather.running.is_some())
    }
}
