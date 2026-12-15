use super::Button;
use super::ViewerDragGuard;
use super::drag::{held, keep_on_display};
use super::mouse::{PointerSource, ViewerHit};
use super::probe::{Probe, inspect_loop};
use super::routing::hits;
use super::worker::Worker;
use crate::mac::cg;
use crate::mac::click_diagnostics as diagnostics;
use crate::mac::click_diagnostics::{Click, Event as ClickEvent, Phase};
use crate::mac::viewer_input::GESTURE;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::app_turn::What;
use agent_screen_model::viewer_gesture::{GrabProgress, Post, global};
use agent_screen_model::viewer_keys::Secrecy;
use agent_screen_model::viewer_press::Phase as Step;
use futures::channel::oneshot;
use objc2_core_graphics::CGEventFlags;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

/// One display's input queue. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Forwarder {
    jobs: mpsc::Sender<Job>,
    display: Option<crate::model::DisplayId>,
    /// Set while the user has taken the display over: an agent's typing or
    /// drag still running stops at its next step.
    pub(super) stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The display's Takeover epoch, which the Viewer stamps on the
    /// user's input it forwards here.
    takeover_epoch: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// What has the keyboard in the target, for the Viewer's input
    /// method, looked up on a thread of its own.
    pub(super) probe: std::sync::Arc<(parking_lot::Mutex<Probe>, parking_lot::Condvar)>,
    /// Why the last job sent nothing, when an App Turn refused it.
    busy: std::sync::Arc<parking_lot::Mutex<Option<crate::mac::app_turn::Busy>>>,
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
        let stopped = std::sync::Arc::<std::sync::atomic::AtomicBool>::default();
        let worker_stopped = stopped.clone();
        let busy =
            std::sync::Arc::<parking_lot::Mutex<Option<crate::mac::app_turn::Busy>>>::default();
        thread::Builder::new()
            .name("agent-screen-input".into())
            .spawn(move || {
                if let Some(display) = display {
                    crate::mac::app_turn::bind(display);
                }
                let mut worker = Worker::new();
                loop {
                    // A hand-back that failed runs again on its own, unless
                    // other input comes first.
                    let job = match worker.retry_at {
                        Some(at) => {
                            match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                                Ok(job) => job,
                                Err(mpsc::RecvTimeoutError::Timeout) => {
                                    worker.restore_focus(&worker_stopped);
                                    crate::mac::app_turn::job_done();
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
            })
            .expect("input thread");
        let probe = std::sync::Arc::<(parking_lot::Mutex<Probe>, parking_lot::Condvar)>::default();
        let weak = std::sync::Arc::downgrade(&probe);
        thread::Builder::new()
            .name("agent-screen-focus".into())
            .spawn(move || inspect_loop(&weak))
            .expect("focus thread");
        Self {
            jobs,
            display,
            stopped,
            takeover_epoch: std::sync::Arc::default(),
            probe,
            busy,
        }
    }
}

/// The window keys would go to now: the one focused while it is on the
/// display, else the display's topmost.
pub(super) fn keys_target_now(focused: Option<WindowTarget>, within: Rect) -> Option<WindowTarget> {
    let list = hits();
    focused
        .filter(|t| {
            list.iter()
                .any(|h| (h.host == *t || h.target == *t) && within.intersects(&h.bounds))
        })
        .or_else(|| {
            list.iter()
                .filter(|h| within.contains(h.bounds.mid()))
                .find(|h| h.layer == 0)
                .map(|h| h.target)
        })
}

impl Worker {
    /// Cancellation owes a posted up and escape recovery, never a queued move.
    fn finish_viewer_press(
        &mut self,
        post: Post,
        at: (f64, f64),
        button: Button,
        clicks: i64,
        flags: CGEventFlags,
        cancelled: bool,
    ) {
        self.drag_guard = None;
        let grab = self.grab.take();
        let progress = std::mem::take(&mut self.grab_progress);
        let press = self.pressed.take();
        match grab {
            Some(grab) if cancelled => {
                if let Some(applied) = progress.recovery_point() {
                    keep_on_display(grab, applied, true);
                }
            }
            Some(grab) if post.moved => {
                if matches!(progress, GrabProgress::Escaped(_)) {
                    grab.restore_to(at);
                    keep_on_display(grab, at, true);
                } else {
                    grab.drag_to(at);
                }
            }
            Some(grab) => {
                // A stationary title-bar press becomes a click on release.
                self.mouse_down(
                    grab.from(),
                    button,
                    clicks,
                    flags,
                    PointerSource::Release(post.token),
                );
                if self.posted_for(post.token) {
                    self.mouse_up(grab.from(), button, clicks, flags);
                }
            }
            None => {
                if self.posted_for(post.token) {
                    self.finish_up(at, button, clicks, flags, (!cancelled).then_some(post));
                }
                if let Some(press) = press {
                    keep_on_display(press, at, post.moved);
                }
            }
        }
    }
}

impl Forwarder {
    /// Whether the user is in control and the agent's input stops.
    pub(crate) fn agent_stopped(&self) -> bool {
        self.stopped.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The display's Takeover started or ended: the agent's input stops
    /// or goes on, and the user's input after it is stamped with it.
    pub(crate) fn takeover(&self, takeover: agent_screen_model::takeover_end::Takeover) {
        self.takeover_epoch
            .store(takeover.epoch, std::sync::atomic::Ordering::Relaxed);
        self.set_stopped(takeover.on, Worker::release_for_takeover);
    }

    pub(crate) fn takeover_epoch(&self) -> u64 {
        self.takeover_epoch
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Stop the agent's long input at its next step, while the user is in
    /// control.
    pub(crate) fn stop_agent(&self, stop: bool) {
        self.set_stopped(stop, Worker::release_agent_button);
    }

    fn set_stopped(&self, stop: bool, cleanup: fn(&mut Worker)) {
        self.stopped
            .store(stop, std::sync::atomic::Ordering::Relaxed);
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
    pub(crate) fn after(&self, job: impl FnOnce() + Send + 'static) {
        self.send(move |_| job());
    }

    // MARK: Live input from the Viewer, one event at a time. Flags are the
    // NSEvent's own modifier flags, whose bits match CGEventFlags, so Caps
    // Lock and the left/right device bits survive.

    pub(crate) fn viewer_post(
        &self,
        post: Post,
        clicks: i64,
        flags: CGEventFlags,
        trace: Option<Click>,
    ) {
        if post.phase == Step::Down
            && let Some(at) = global(post.at, cg::display_bounds(post.display))
        {
            self.probe.0.lock().press(at);
        }
        self.send(move |w| {
            let locate = |point| global(point, cg::display_bounds(post.display));
            let point = if post.phase == Step::Down {
                if !GESTURE.lock().live(post.token) {
                    return;
                }
                w.viewer_hit_point(post.at, ViewerHit::Press, || {
                    cg::display_bounds(post.display)
                })
            } else {
                locate(post.at)
            };
            if point.is_none() && post.phase != Step::Up {
                return;
            }
            let cancelled = {
                let mut g = GESTURE.lock();
                let cancelled = !g.live(post.token);
                if !g.dispatch(post) {
                    return;
                }
                cancelled
            };
            let button = match post.button {
                0 => Button::Left,
                1 => Button::Right,
                _ => Button::Middle,
            };
            // An offline display has no origin. Only finish an existing
            // delivery, at its last known point, never at the main origin.
            let Some(at) = point
                .or_else(|| w.posted.as_ref().map(|p| p.at))
                .or_else(|| w.grab.as_ref().map(crate::mac::windows::Grab::from))
            else {
                w.drag_guard = None;
                w.pressed = None;
                return;
            };
            let source = PointerSource::Press(post.token);
            match post.phase {
                Step::Down => diagnostics::within(trace, Phase::Down, || {
                    w.drag_guard = None;
                    w.pressed = None;
                    w.last_escape_check = None;
                    let grabbed = w.grab(at, button, source);
                    if grabbed && let Some(grab) = w.grab {
                        w.drag_guard = Some(ViewerDragGuard::new(grab.target.window_id));
                    }
                    diagnostics::emit(|| ClickEvent::Grab { held: grabbed });
                    if !grabbed && source.allowed() {
                        let target = w.mouse_down(at, button, clicks, flags, source);
                        w.pressed = target.and_then(|t| held(t, at));
                    }
                }),
                Step::Drag => {
                    if let Some(grab) = &w.grab {
                        if post.moved && source.allowed() && grab.drag_to(at) {
                            w.grab_progress.moved_to(at);
                        }
                        return;
                    }
                    if !w.posted_for(post.token) {
                        return;
                    }
                    if post.moved
                        && let Some(press) = w.pressed
                        && w.drag_guard.is_none()
                    {
                        w.drag_guard = Some(ViewerDragGuard::new(press.target.window_id));
                    }
                    w.drag_steps(
                        (post.from, post.at),
                        Some(post),
                        button,
                        flags,
                        || source.allowed(),
                        locate,
                    );
                    if post.moved
                        && let Some(press) = w.pressed
                        && w.last_escape_check
                            .is_none_or(|t| t.elapsed() >= Duration::from_millis(50))
                    {
                        w.last_escape_check = Some(Instant::now());
                        if press.left_display()
                            && source.allowed()
                            && let Some(at) = locate(post.at)
                        {
                            crate::mac::real_input::stop_tracking(post.token);
                            w.mouse_up(at, button, 1, flags);
                            press.restore_to(at);
                            w.pressed = None;
                            w.grab = Some(press);
                            w.grab_progress = GrabProgress::Escaped(at);
                        }
                    }
                }
                Step::Up => diagnostics::within(trace, Phase::Up, || {
                    w.finish_viewer_press(
                        post,
                        at,
                        button,
                        clicks,
                        flags,
                        cancelled || point.is_none(),
                    );
                }),
            }
        });
    }

    pub(crate) fn mouse_moved(&self, to: (f64, f64), flags: CGEventFlags) {
        let Some(display) = self.display else { return };
        self.mouse_moved_in(to, flags, move || cg::display_bounds(display));
    }

    pub(super) fn mouse_moved_in(
        &self,
        to: (f64, f64),
        flags: CGEventFlags,
        bounds: impl Fn() -> Rect + Send + 'static,
    ) {
        // Unlike a Viewer press, hover arrives in global coordinates.
        // Keep its display-local position across the queue and release wait.
        let original = bounds();
        if !original.contains(to) {
            return;
        }
        let local = (to.0 - original.x, to.1 - original.y);
        self.send(move |w| {
            w.drag_guard = None;
            if let Some(at) = w.viewer_hit_point(local, ViewerHit::Hover, bounds) {
                w.mouse_moved(at, flags, PointerSource::Viewer);
            }
        });
    }

    pub(crate) fn scroll(
        &self,
        at: (f64, f64),
        delta: (f64, f64),
        continuous: bool,
        phase: i64,
        momentum: i64,
        flags: CGEventFlags,
    ) {
        self.send(move |w| {
            w.scroll(
                at,
                delta,
                continuous,
                (phase, momentum),
                flags,
                PointerSource::Viewer,
            );
        });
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
            p.waiting = Some((w.focused, within, ticket));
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
