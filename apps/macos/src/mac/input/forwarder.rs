use super::probe::{Probe, inspect_loop};
use super::routing::hits;
use super::worker::Worker;
use crate::model::Rect;
use agent_screen_model::app_turn::What;
use agent_screen_model::viewer_keys::Secrecy;
use futures::channel::oneshot;
use objc2_core_graphics::CGEventFlags;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Instant;

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

/// Whether the agent's input must stop, read on the input thread before
/// each event and inside the App Turn lock, so it reads only flags.
#[derive(Clone, Default)]
pub(crate) struct AgentStop {
    /// Set while the user has taken the display over.
    pub(super) display: Arc<AtomicBool>,
    /// The display's Takeover epoch, stored before each change of `display`.
    epoch: Arc<AtomicU64>,
    /// The epoch this input began in: any Takeover since stops it for good.
    since: Option<u64>,
    /// Set for good once the queued action this input runs for may send no
    /// more.
    run: Option<RunStop>,
}

/// What stops one run of a queued action, for good.
#[derive(Clone, Default)]
pub(crate) struct RunStop {
    /// `InputQueue::claim_front`'s flag: also a withdrawal or the session's
    /// end sets it.
    pub(crate) ended: Arc<AtomicBool>,
    cancel: tokio_util::sync::CancellationToken,
    /// The display's Takeover epoch as the run began.
    epoch: u64,
}

impl RunStop {
    pub(crate) fn with_cancellation(mut self, cancel: tokio_util::sync::CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }

    fn stopped(&self) -> bool {
        self.ended.load(Ordering::Acquire) || self.cancel.is_cancelled()
    }
}

impl AgentStop {
    pub(super) fn is_set(&self) -> bool {
        self.display.load(Ordering::Acquire)
            || self
                .since
                .is_some_and(|since| self.epoch.load(Ordering::Acquire) != since)
            || self.run.as_ref().is_some_and(RunStop::stopped)
    }

    /// The same stop, which a Takeover from now on sets for good.
    pub(super) fn until_takeover(mut self) -> Self {
        let now = self.epoch.load(Ordering::Acquire);
        self.since.get_or_insert(now);
        self
    }

    /// The part that holds only while the user has the display: for what
    /// the user's own input left to do.
    pub(super) fn while_taken_over(&self) -> Self {
        Self {
            since: None,
            run: None,
            ..self.clone()
        }
    }
}

/// One display's input queue. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Forwarder {
    jobs: mpsc::Sender<Job>,
    /// An agent's typing or drag still running stops at its next step.
    pub(super) stopped: AgentStop,
    /// What has the keyboard in the target, for the Viewer's input
    /// method, looked up on a thread of its own.
    pub(super) probe: Arc<(parking_lot::Mutex<Probe>, parking_lot::Condvar)>,
    /// Why the last job sent nothing, when an App Turn refused it.
    busy: Arc<parking_lot::Mutex<Option<crate::mac::app_turn::Busy>>>,
}

impl Default for Forwarder {
    fn default() -> Self {
        Self::spawn(None)
    }
}

impl Forwarder {
    /// Display `id`'s input queue: its input takes App Turns as `id`'s.
    pub(crate) fn for_display(id: crate::model::DisplayId) -> Self {
        Self::spawn(Some(id))
    }

    pub(super) fn spawn(display: Option<crate::model::DisplayId>) -> Self {
        let (jobs, rx) = mpsc::channel::<Job>();
        let stopped = AgentStop::default();
        let busy = Arc::<parking_lot::Mutex<Option<crate::mac::app_turn::Busy>>>::default();
        thread::Builder::new()
            .name("agent-screen-input".into())
            .spawn(move || {
                if let Some(display) = display {
                    crate::mac::app_turn::bind(display);
                }
                let mut worker = Worker::new();
                loop {
                    // A hand-back that failed runs again on its own, and an
                    // activation ends on its own, unless other input comes
                    // first.
                    let retry = worker.retry.clone();
                    let idle = worker.active.as_ref().map(|lease| lease.until);
                    let rest = worker.hover.as_ref().map(|hover| hover.next);
                    let due = retry.iter().map(|(at, _)| *at).chain(idle).chain(rest);
                    let job = match due.min() {
                        Some(at) => {
                            match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                                Ok(job) => job,
                                Err(mpsc::RecvTimeoutError::Timeout) => {
                                    if let Some((_, stopped)) = retry.filter(|(due, _)| *due == at)
                                    {
                                        worker.retry_hand_backs(&stopped);
                                        crate::mac::app_turn::job_done();
                                    } else if rest == Some(at) {
                                        worker.rest_on();
                                        crate::mac::app_turn::job_done();
                                    } else {
                                        worker.end_idle_lease();
                                    }
                                    continue;
                                }
                                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            }
                        }
                        None => match rx.recv() {
                            Ok(job) => job,
                            Err(_) => break,
                        },
                    };
                    job(&mut worker);
                    // The job's App Turns end with it. A job sent with no
                    // caller waiting has nobody to tell why it was refused.
                    crate::mac::app_turn::job_done();
                }
                worker.leave_for(None);
            })
            .expect("input thread");
        let probe = Arc::<(parking_lot::Mutex<Probe>, parking_lot::Condvar)>::default();
        let weak = Arc::downgrade(&probe);
        thread::Builder::new()
            .name("agent-screen-focus".into())
            .spawn(move || inspect_loop(&weak))
            .expect("focus thread");
        Self {
            jobs,
            stopped,
            probe,
            busy,
        }
    }
}

impl Forwarder {
    /// Whether the agent's input stops: the user is in control, or the
    /// queued action it runs for ended (`for_run`).
    pub(crate) fn agent_stopped(&self) -> bool {
        self.stopped.is_set()
    }

    /// The stop of a run of a queued action that begins now, which the queue
    /// ends through `ended`.
    pub(crate) fn run_stop(&self, ended: Arc<AtomicBool>) -> RunStop {
        RunStop {
            ended,
            epoch: self.takeover_epoch(),
            cancel: tokio_util::sync::CancellationToken::new(),
        }
    }

    /// The same display's input, for one run of a queued action, which
    /// `stop` stops for good. None leaves it as it is.
    pub(crate) fn for_run(mut self, stop: Option<&RunStop>) -> Self {
        if let Some(stop) = stop {
            self.stopped.run = Some(stop.clone());
            self.stopped.since = Some(stop.epoch);
        }
        self
    }

    /// The same input, which a Takeover from now on stops for good: the
    /// user's hand-back doesn't let it go on.
    pub(crate) fn until_takeover(mut self) -> Self {
        self.stopped = self.stopped.until_takeover();
        self
    }

    /// The same display's input once the run's input went out: what follows
    /// it, such as reading it back or giving the user's window its focus
    /// again, stops only for a Takeover.
    pub(crate) fn once_sent(&self) -> Self {
        Self {
            stopped: self.taken_over(),
            ..self.clone()
        }
    }

    /// Only the Takeover part of what stops this input.
    pub(super) fn taken_over(&self) -> AgentStop {
        AgentStop {
            run: None,
            ..self.stopped.clone()
        }
    }

    /// The display's Takeover started or ended: the agent's input stops
    /// or goes on, and the user's input after it is stamped with it.
    pub(crate) fn takeover(&self, takeover: agent_screen_model::takeover_end::Takeover) {
        self.stopped.epoch.store(takeover.epoch, Ordering::Release);
        self.set_stopped(takeover.on, Worker::release_for_takeover);
    }

    pub(crate) fn takeover_epoch(&self) -> u64 {
        self.stopped.epoch.load(Ordering::Acquire)
    }

    /// Stop the agent's long input at its next step, while the user is in
    /// control.
    pub(crate) fn stop_agent(&self, stop: bool) {
        self.set_stopped(stop, Worker::release_agent_button);
    }

    fn set_stopped(&self, stop: bool, cleanup: fn(&mut Worker)) {
        self.stopped.display.store(stop, Ordering::Release);
        if stop {
            self.send(cleanup);
        }
    }

    pub(super) fn send(&self, job: impl FnOnce(&mut Worker) + Send + 'static) {
        if self.jobs.send(Box::new(job)).is_err() {
            tracing::debug!("input: the display's input thread is gone; dropped a job");
        }
    }

    /// Run `job` on the worker and wait for it to finish. Its App Turns
    /// end, and why one refused it is in `take_busy`, before the caller
    /// hears back.
    pub(super) async fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Worker) -> T + Send + 'static,
    ) -> Option<T> {
        let (out, busy) = self.run_with_busy(job).await?;
        *self.busy.lock() = busy;
        Some(out)
    }

    /// Deliver the refusal on the job's own channel. Another queued job
    /// may finish before the caller gets to read this reply.
    pub(super) async fn run_with_busy<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Worker) -> T + Send + 'static,
    ) -> Option<(T, Option<crate::mac::app_turn::Busy>)> {
        let (tx, rx) = oneshot::channel();
        self.send(move |worker| {
            let out = job(worker);
            let busy = crate::mac::app_turn::job_done();
            // The caller may have stopped waiting; the result is then unwanted.
            tx.send((out, busy)).ok();
        });
        rx.await.ok()
    }

    /// Run `job` on the input thread once the events sent before it are
    /// delivered.
    #[cfg(test)]
    pub(crate) fn after(&self, job: impl FnOnce() + Send + 'static) {
        self.send(move |_| job());
    }

    pub(crate) fn key(&self, code: u16, down: bool, flags: CGEventFlags, within: Rect) {
        self.send(move |w| w.viewer_key(code, down, flags, within));
    }

    pub(crate) fn flags_changed(&self, code: u16, flags: CGEventFlags) {
        self.send(move |w| w.flags_changed(code, flags));
    }

    /// Text the user's input method finished in the Viewer: to the window
    /// the user's keys go to, as Unicode text.
    pub(crate) fn text(&self, text: String, within: Rect) {
        self.send(move |w| w.viewer_text(&text, within));
    }

    /// Look up what has the keyboard in the target and its caret, once
    /// the input queued before has gone out: the window the user's keys go
    /// to, or the display's topmost one. Nobody waits for it: keys go by
    /// what was last looked up. With `moved`, the focus may have moved, and
    /// whether it is a password field is unknown until this answers.
    pub(crate) fn inspect(&self, within: Rect, moved: bool) {
        let probe = self.probe.clone();
        let ticket = {
            let mut p = probe.0.lock();
            if moved {
                p.moved();
            }
            p.ask()
        };
        // The worker only notes where its keys go; the lookup runs on
        // the focus thread.
        self.send(move |w| {
            let (lock, changed) = &*probe;
            let mut p = lock.lock();
            // The key or click before went out just now: the app gets it
            // from here.
            if moved {
                p.moved_at = Some(Instant::now());
            }
            p.waiting = Some((w.focused.clone(), w.known.clone(), within, ticket));
            changed.notify_all();
        });
    }

    /// Look up the focus unless a lookup is already on its way: keys
    /// typed faster than lookups answer would otherwise keep the latest
    /// one ahead of every answer.
    pub(crate) fn inspect_unless_pending(&self, within: Rect) {
        let pending = self.probe.0.lock().pending();
        if !pending {
            self.inspect(within, false);
        }
    }

    /// Whether the target's focus is a password field, as last looked up.
    pub(crate) fn secrecy(&self) -> Secrecy {
        self.probe.0.lock().secrecy()
    }

    /// How many lookups the Viewer has asked for, for tests.
    pub(crate) fn inspections(&self) -> u64 {
        self.probe.0.lock().asked
    }

    /// Where the user's text goes on the display, in global points: the
    /// caret the target last reported, else the point last pressed.
    pub(crate) fn note_press(&self, at: (f64, f64)) {
        self.probe.0.lock().press(at);
    }

    pub(crate) fn caret(&self) -> Option<Rect> {
        self.probe.0.lock().rect()
    }

    /// Focus the display's window of app `pid` for a menu command: the one
    /// last clicked if it is that app's, else its topmost window there.
    /// False when the app has no window there: then a menu command would
    /// act on its key window elsewhere, maybe the user's.
    pub(crate) async fn focus_app(&self, pid: i32, within: Rect) -> bool {
        self.run(move |w| {
            let there: Vec<_> = hits()
                .into_iter()
                .filter(|h| h.layer == 0 && h.host.pid == pid && within.contains(h.bounds.mid()))
                .map(|h| h.host)
                .collect();
            // The one last clicked, if it is still there.
            let target = w
                .focused
                .target()
                .filter(|t| there.contains(t))
                .or_else(|| there.first().copied());
            let Some(target) = target else {
                return false;
            };
            if !crate::mac::app_turn::take(pid, What::Keys) {
                return false;
            }
            w.focus(target);
            true
        })
        .await
        .unwrap_or(false)
    }

    /// Why the last call sent nothing, if another display's App Turn
    /// refused it (ADR 0030); cleared by reading it. Read right after a
    /// call that sent nothing.
    pub(crate) fn take_busy(&self) -> Option<crate::mac::app_turn::Busy> {
        self.busy.lock().take()
    }
}
