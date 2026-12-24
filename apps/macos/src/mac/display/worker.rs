use agent_screen_model::input_queue::DisplayGeometry;
use parking_lot::{Condvar, Mutex};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

type Job = Box<dyn FnOnce() + Send>;

/// Display configuration runs on a thread of its own. Each change waits
/// on WindowServer for 100 ms or more, which on the main thread stalls the
/// menu bar, Peek and the Viewer. One at a time, since each picks a free
/// spot from where the others are.
pub(crate) async fn configure<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, result) = futures::channel::oneshot::channel();
    let job: Job = Box::new(move || {
        // The caller dropped its receiver: nobody waits for the result.
        done.send(job()).ok();
    });
    if queue(job).is_err() {
        tracing::error!("display thread is gone; the job was dropped");
    }
    result.await.expect("display job panicked")
}

/// Queue `job` behind every display job queued before it, or give it back.
fn queue(job: Job) -> Result<(), Job> {
    static WORKER: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (send, receive) = channel::<Job>();
        std::thread::Builder::new()
            .name("agent-screen-displays".into())
            .spawn(move || {
                // A job that panics loses only its own answer: the jobs
                // after it still run (#288). Its caller hears the panic as
                // the job ending without one.
                for job in receive {
                    if catch_unwind(AssertUnwindSafe(job)).is_err() {
                        tracing::error!("display job panicked; the display thread goes on");
                    }
                }
            })
            .expect("display thread");
        Mutex::new(send)
    });
    worker.lock().send(job).map_err(|error| error.0)
}

static RELEASES: Releases = Releases::new();
static GEOMETRY: OnceLock<DisplayGeometry> = OnceLock::new();

/// The gate a display's removal holds from its release until it is done, so
/// no Loan of the user's pointer starts meanwhile.
pub(crate) fn set_geometry(geometry: DisplayGeometry) {
    GEOMETRY.get_or_init(|| geometry);
}

fn on_main() -> bool {
    objc2::MainThreadMarker::new().is_some()
}

/// Run `take_down` for display `id`: on the display worker when called on
/// the main thread, before any display job queued later; else here.
pub(super) fn release(id: u32, take_down: impl FnOnce() + Send + 'static) {
    let take_down = guarded(GEOMETRY.get(), take_down);
    RELEASES.run(id, on_main(), queue, move || {
        debug_assert!(
            !on_main() || RELEASES.quitting(),
            "display {id} was taken down on the main thread"
        );
        take_down();
    });
}

/// `take_down`, holding `geometry` from now until it is done. A Loan under
/// way doesn't stop it, since the display goes in any case.
fn guarded(
    geometry: Option<&DisplayGeometry>,
    take_down: impl FnOnce() + Send + 'static,
) -> impl FnOnce() + Send + 'static {
    let change = geometry.map(DisplayGeometry::begin_forced_change);
    move || {
        let _change = change;
        take_down();
    }
}

/// Displays released and not yet taken down. WindowServer may still list
/// them, but they go before any display made from now on.
pub(crate) fn releasing() -> Vec<u32> {
    RELEASES.state.lock().pending.clone()
}

/// As the app quits: wait at most `within` for the displays being released.
/// One released from here on goes at once. False when some still wait.
pub(crate) fn finish_releases(within: Duration) -> bool {
    RELEASES.finish(within)
}

struct Releases {
    state: Mutex<State>,
    done: Condvar,
}

struct State {
    pending: Vec<u32>,
    quitting: bool,
}

impl Releases {
    const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                pending: Vec::new(),
                quitting: false,
            }),
            done: Condvar::new(),
        }
    }

    fn quitting(&self) -> bool {
        self.state.lock().quitting
    }

    fn run(
        &'static self,
        id: u32,
        on_main: bool,
        queue: impl FnOnce(Job) -> Result<(), Job>,
        take_down: impl FnOnce() + Send + 'static,
    ) {
        let defer = {
            let mut state = self.state.lock();
            state.pending.push(id);
            on_main && !state.quitting
        };
        let job: Job = Box::new(move || {
            scopeguard::defer!(self.finished(id));
            take_down();
        });
        if !defer {
            job();
        } else if let Err(job) = queue(job) {
            tracing::error!("display thread is gone; display {id} goes here");
            job();
        }
    }

    fn finished(&self, id: u32) {
        let mut state = self.state.lock();
        if let Some(at) = state.pending.iter().position(|&p| p == id) {
            state.pending.remove(at);
        }
        self.done.notify_all();
    }

    fn finish(&self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        let mut state = self.state.lock();
        state.quitting = true;
        while !state.pending.is_empty() {
            if self.done.wait_until(&mut state, deadline).timed_out() {
                return state.pending.is_empty();
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::ThreadId;

    fn releases() -> &'static Releases {
        Box::leak(Box::new(Releases::new()))
    }

    fn here() -> ThreadId {
        std::thread::current().id()
    }

    #[test]
    fn a_release_on_the_main_thread_returns_before_the_display_goes() {
        let releases = releases();
        let (go, wait) = channel::<()>();
        let (send, ran_on) = channel();
        releases.run(7, true, queue, move || {
            wait.recv().unwrap();
            send.send(here()).unwrap();
        });
        assert_eq!(releases.state.lock().pending, [7]);
        go.send(()).unwrap();
        assert_ne!(ran_on.recv().unwrap(), here());
        assert!(releases.finish(Duration::from_secs(5)));
    }

    #[test]
    fn no_loan_starts_until_a_display_released_during_one_is_gone() {
        use crate::model::{Owner, Rect};
        use agent_screen_model::input_queue::{Direct, DirectAction, Gate, InputQueue, Plan};
        let mut input = InputQueue::new(Gate::ASK);
        let submit = |input: &mut InputQueue, display: u32| {
            let session = Owner {
                session_key: format!("s{display}"),
                client: "Claude".into(),
                title: "Work".into(),
                connection: u64::from(display),
            };
            input.register(display, &session);
            let owner = input.owner(display, u64::from(display)).unwrap();
            let plan = Plan::Direct(Direct {
                area: Rect::new(0.0, 0.0, 800.0, 600.0),
                display_name: "Studio Display".into(),
                target_pids: None,
                to_pids: None,
                action: DirectAction::Move {
                    at: (10.0, 10.0),
                    flags: 0,
                },
                needs_allow: false,
            });
            input
                .submit(owner, "click".into(), "Click".into(), Some(plan))
                .unwrap()
        };
        let first = submit(&mut input, 1);
        let second = submit(&mut input, 2);
        assert!(input.approve(input.queue.approval()));
        assert_eq!(input.start_loan().unwrap().0, first);

        let releases = releases();
        let (started, running) = channel();
        let (go, wait) = channel::<()>();
        let take_down = guarded(Some(&input.display_geometry()), move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
        });
        releases.run(7, true, queue, take_down);
        input.finish_loan(first, None, true);
        assert!(input.start_loan().is_none());
        running.recv().unwrap();
        assert!(input.start_loan().is_none());

        go.send(()).unwrap();
        assert!(releases.finish(Duration::from_secs(5)));
        assert_eq!(input.start_loan().unwrap().0, second);
    }

    #[test]
    fn a_display_goes_before_a_job_queued_after_its_release() {
        let releases = releases();
        let (send, order) = channel();
        let first = send.clone();
        releases.run(7, true, queue, move || first.send("released").unwrap());
        futures::executor::block_on(configure(move || send.send("made").unwrap()));
        assert_eq!(order.iter().collect::<Vec<_>>(), ["released", "made"]);
    }

    #[test]
    fn quitting_waits_for_a_release_in_flight_and_runs_later_ones_at_once() {
        let releases = releases();
        let (send, gone) = channel();
        releases.run(7, true, queue, move || {
            std::thread::sleep(Duration::from_millis(50));
            send.send(()).unwrap();
        });
        assert!(releases.finish(Duration::from_secs(5)));
        assert!(gone.try_recv().is_ok());

        let (send, ran_on) = channel();
        releases.run(8, true, queue, move || send.send(here()).unwrap());
        assert_eq!(ran_on.try_recv(), Ok(here()));
    }

    #[test]
    fn quitting_gives_up_on_a_release_that_hangs() {
        let releases = releases();
        let (go, wait) = channel::<()>();
        let stuck = |job| {
            std::thread::spawn(job);
            Ok(())
        };
        releases.run(7, true, stuck, move || {
            wait.recv().ok();
        });
        assert!(!releases.finish(Duration::from_millis(20)));
        drop(go);
        assert!(releases.finish(Duration::from_secs(5)));
    }

    #[test]
    fn a_release_that_panics_never_holds_up_the_quit() {
        let releases = releases();
        releases.run(7, true, queue, || panic!("a bad release"));
        assert!(releases.finish(Duration::from_secs(5)));
    }

    #[test]
    fn a_release_off_the_main_thread_or_without_a_worker_runs_here() {
        let releases = releases();
        let (send, ran_on) = channel();
        let again = send.clone();
        releases.run(
            7,
            false,
            |_| unreachable!(),
            move || {
                send.send(here()).unwrap();
            },
        );
        releases.run(8, true, Err, move || again.send(here()).unwrap());
        assert_eq!(ran_on.iter().collect::<Vec<_>>(), [here(), here()]);
        assert!(releases.state.lock().pending.is_empty());
    }
}
