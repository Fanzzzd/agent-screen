use super::Button;
use super::ViewerDragGuard;
use super::drag::{held, keep_on_display};
use super::mouse::PointerSource;
use super::probe::{Probe, inspect_loop};
use super::routing::hits;
use super::worker::Worker;
use crate::mac::click_diagnostics as diagnostics;
use crate::mac::click_diagnostics::{Click, Event as ClickEvent, Phase};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::app_turn::What;
use agent_screen_model::viewer_keys::Secrecy;
use futures::channel::oneshot;
use objc2_core_graphics::CGEventFlags;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

/// The HID tap can get ahead of Core, even before the first input queue
/// for this display exists. Registering a queue and marking a display
/// pending share this lock. The tap never waits for the worker or Core.
#[derive(Default)]
struct Stops {
    pending: std::collections::HashSet<crate::model::DisplayId>,
    flags: Vec<(
        crate::model::DisplayId,
        std::sync::Weak<std::sync::atomic::AtomicBool>,
    )>,
}

static STOPS: std::sync::LazyLock<parking_lot::Mutex<Stops>> =
    std::sync::LazyLock::new(Default::default);

pub(crate) fn user_takes(display: crate::model::DisplayId) {
    let mut stops = STOPS.lock();
    stops.pending.insert(display);
    for (_, flag) in stops.flags.iter().filter(|(d, _)| *d == display) {
        if let Some(flag) = flag.upgrade() {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// Core has applied its normal Takeover effects. Only undo a provisional
/// stop when the display is still live and Core declined the Takeover.
pub(crate) fn acknowledged(display: crate::model::DisplayId) -> bool {
    STOPS.lock().pending.remove(&display)
}

/// One display's input queue. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Forwarder {
    jobs: mpsc::Sender<Job>,
    /// Set while the user has taken the display over: an agent's typing or
    /// drag still running stops at its next step.
    pub(super) stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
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
        if let Some(display) = display {
            let mut stops = STOPS.lock();
            if stops.pending.contains(&display) {
                stopped.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            stops.flags.retain(|(_, stop)| stop.strong_count() > 0);
            stops
                .flags
                .push((display, std::sync::Arc::downgrade(&stopped)));
        }
        let probe = std::sync::Arc::<(parking_lot::Mutex<Probe>, parking_lot::Condvar)>::default();
        let weak = std::sync::Arc::downgrade(&probe);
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

impl Forwarder {
    /// Whether the user is in control and the agent's input stops.
    pub(crate) fn agent_stopped(&self) -> bool {
        self.stopped.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Stop the agent's long input at its next step, while the user is in
    /// control.
    pub(crate) fn stop_agent(&self, stop: bool) {
        self.stopped
            .store(stop, std::sync::atomic::Ordering::Relaxed);
        // A takeover lets go of the agent's held button at once, so the
        // user's pointer reaches apps again.
        if stop {
            self.send(Worker::release_agent_button);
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
        let (tx, rx) = oneshot::channel();
        let busy = self.busy.clone();
        self.send(move |worker| {
            *busy.lock() = None;
            let out = job(worker);
            if let Some(refused) = crate::mac::app_turn::job_done() {
                *busy.lock() = Some(refused);
            }
            // The caller may have stopped waiting; the result is then unwanted.
            tx.send(out).ok();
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

    pub(crate) fn mouse_down(
        &self,
        at: (f64, f64),
        button: Button,
        clicks: i64,
        flags: CGEventFlags,
        trace: Option<Click>,
    ) {
        self.probe.0.lock().press(at);
        self.send(move |w| {
            diagnostics::within(trace, Phase::Down, || {
                w.drag_guard = None;
                let grabbed = w.grab(at, button);
                if grabbed && let Some(grab) = w.grab {
                    w.drag_guard = Some(ViewerDragGuard::new(grab.target.window_id));
                }
                diagnostics::emit(|| ClickEvent::Grab { held: grabbed });
                if !grabbed {
                    let target = w.mouse_down(at, button, clicks, flags, PointerSource::Viewer);
                    w.pressed_moved = false;
                    w.last_escape_check = None;
                    w.pressed = target.and_then(|t| held(t, at));
                }
            });
        });
    }

    pub(crate) fn mouse_dragged(&self, to: (f64, f64), button: Button, flags: CGEventFlags) {
        self.send(move |w| {
            if let Some(grab) = &w.grab {
                if grab.moved(to) || w.grab_moved {
                    w.grab_moved = true;
                    grab.drag_to(to);
                }
            } else {
                if let Some(press) = w.pressed {
                    w.pressed_moved |= press.moved(to);
                    if w.pressed_moved && w.drag_guard.is_none() {
                        w.drag_guard = Some(ViewerDragGuard::new(press.target.window_id));
                    }
                }
                w.mouse_dragged(to, button, flags);
                if w.pressed_moved
                    && let Some(press) = w.pressed
                    && w.last_escape_check
                        .is_none_or(|t| t.elapsed() >= Duration::from_millis(50))
                {
                    w.last_escape_check = Some(Instant::now());
                    if press.left_display() {
                        w.mouse_up(to, button, 1, flags);
                        press.restore_to(to);
                        w.pressed = None;
                        w.pressed_moved = false;
                        w.last_escape_check = None;
                        w.grab = Some(press);
                        w.grab_moved = true;
                        w.grab_watch = true;
                    }
                }
            }
        });
    }

    pub(crate) fn mouse_up(
        &self,
        at: (f64, f64),
        button: Button,
        clicks: i64,
        flags: CGEventFlags,
        trace: Option<Click>,
    ) {
        self.send(move |w| {
            diagnostics::within(trace, Phase::Up, || {
                w.drag_guard = None;
                match w.grab.take() {
                    Some(grab) if std::mem::take(&mut w.grab_moved) => {
                        if std::mem::take(&mut w.grab_watch) {
                            grab.restore_to(at);
                            keep_on_display(grab, at, true);
                        } else {
                            grab.drag_to(at);
                        }
                    }
                    // Pressed and released in place: a click on the title bar,
                    // such as a double click that zooms the window.
                    Some(grab) => {
                        w.grab_watch = false;
                        w.mouse_down(grab.from(), button, clicks, flags, PointerSource::Viewer);
                        w.mouse_up(grab.from(), button, clicks, flags);
                    }
                    None => {
                        w.mouse_up(at, button, clicks, flags);
                        let drag_moved = std::mem::take(&mut w.pressed_moved);
                        if let Some(press) = w.pressed.take() {
                            keep_on_display(press, at, drag_moved);
                        }
                    }
                }
            });
        });
    }

    pub(crate) fn mouse_moved(&self, to: (f64, f64), flags: CGEventFlags) {
        self.send(move |w| {
            w.drag_guard = None;
            w.mouse_moved(to, flags, PointerSource::Viewer);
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
