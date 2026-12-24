//! The moves of each window, which run one after the other: a busy app may hold one up for long.

use super::{Placement, WindowError};
use crate::win::delivery::Began;
use parking_lot::Mutex;
use std::collections::{BTreeMap, VecDeque};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Weak};
use std::time::Duration;

type Move = Box<dyn FnOnce() + Send>;

/// The moves each window still has to make, oldest first. A window is here until the
/// thread that runs its moves is done.
static MOVES: Mutex<BTreeMap<u64, VecDeque<Move>>> = Mutex::new(BTreeMap::new());

pub(in crate::win) fn is_moving(raw_hwnd: u64) -> bool {
    MOVES.lock().contains_key(&raw_hwnd)
}

/// Run `step` after the window's earlier moves. A move runs the app's handlers, which may
/// never return, so it gets a thread. `SetWindowPlacement` has no usable alternative: a
/// minimized window ignores `WPF_ASYNCWINDOWPLACEMENT`.
fn queue(
    raw_hwnd: u64,
    step: impl FnOnce() -> Result<(), WindowError> + Send + 'static,
) -> Receiver<Result<(), WindowError>> {
    let (done, result) = channel();
    let step: Move = Box::new(move || {
        done.send(step()).ok();
    });
    let mut moves = MOVES.lock();
    if let Some(waiting) = moves.get_mut(&raw_hwnd) {
        waiting.push_back(step);
    } else {
        moves.insert(raw_hwnd, VecDeque::from([step]));
        std::thread::spawn(move || run_moves(raw_hwnd));
    }
    result
}

/// Run `step` after the window's earlier moves, and wait up to `patience` for it. It still
/// runs after that.
pub(in crate::win) fn move_in_order(
    raw_hwnd: u64,
    patience: Duration,
    step: impl FnOnce() -> Result<(), WindowError> + Send + 'static,
) -> Result<Placement, WindowError> {
    match queue(raw_hwnd, step).recv_timeout(patience) {
        Ok(moved) => moved.map(|()| Placement::Done),
        Err(_) => Ok(Placement::Queued),
    }
}

/// Whether a move that waits may still start. Whoever stops it and the thread that runs it
/// decide under one lock, so it has either started before that or never does.
#[derive(Default)]
struct Permit(Mutex<Stage>);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Waits,
    Started,
    Stopped,
}

/// The permits of the moves under way, by the window that their input goes to.
static PERMITS: Mutex<Vec<(u64, Weak<Permit>)>> = Mutex::new(Vec::new());

/// Tells that the move starts now. Whatever ends its permission must wait for this to return.
pub(in crate::win) type Begin<'a> = &'a mut dyn FnMut() -> Result<(), WindowError>;

impl Permit {
    fn of(input_to: u64) -> Arc<Self> {
        let permit = Arc::new(Self::default());
        let mut permits = PERMITS.lock();
        permits.retain(|(_, permit)| permit.strong_count() > 0);
        permits.push((input_to, Arc::downgrade(&permit)));
        permit
    }

    fn stop(&self) {
        let mut stage = self.0.lock();
        if *stage == Stage::Waits {
            *stage = Stage::Stopped;
        }
    }

    fn started(&self) -> bool {
        *self.0.lock() == Stage::Started
    }

    /// Start the move of `raw_hwnd` for good, if `while_allowed` lets it.
    fn start(
        &self,
        began: &Began,
        raw_hwnd: u64,
        while_allowed: impl FnOnce(Begin<'_>) -> Result<(), WindowError>,
    ) -> Result<(), WindowError> {
        let mut stage = self.0.lock();
        if *stage == Stage::Waits {
            while_allowed(&mut || {
                began.post(raw_hwnd, || Ok(()))?;
                *stage = Stage::Started;
                Ok(())
            })?;
        }
        (*stage == Stage::Started)
            .then_some(())
            .ok_or(WindowError::MovedAway(raw_hwnd))
    }
}

/// Stop the moves for input to `raw_hwnd` that have yet to start. Once this returns, the others
/// count as begun.
pub(crate) fn stop_moves(raw_hwnd: u64) {
    let permits: Vec<_> = PERMITS
        .lock()
        .iter()
        .filter(|(window, _)| *window == raw_hwnd)
        .filter_map(|(_, permit)| permit.upgrade())
        .collect();
    for permit in permits {
        permit.stop();
    }
}

/// As [`move_in_order`], for a move that has to be allowed until it starts. It is part of the
/// input to the window `input_to`, and `raw_hwnd` is what it moves.
///
/// The caller runs `may_start` when the turn of the move has come. The thread that moves the
/// window may get to run much later, so it runs `while_allowed` right before `step`. The move
/// never starts when either refuses, after [`stop_moves`], or when the caller stopped waiting.
/// `began` tells whether it started, after which it may end late. A `step` that refuses before it
/// touches the window says so with [`WindowError::NotSent`], and then the move never began.
pub(in crate::win) fn move_if_allowed(
    began: &Began,
    (input_to, raw_hwnd): (u64, u64),
    patience: Duration,
    may_start: impl Fn() -> Result<(), WindowError>,
    while_allowed: impl FnOnce(Begin<'_>) -> Result<(), WindowError> + Send + 'static,
    step: impl FnOnce() -> Result<(), WindowError> + Send + 'static,
) -> Result<(), WindowError> {
    // There before `may_start` runs, so what ends the permission later finds it.
    let permit = Permit::of(input_to);
    let (turn, comes) = channel();
    // Dropped when this returns, which takes the permission from a move that has yet to start.
    let (start, starts) = channel();
    let (runs, begins) = (Arc::clone(&permit), began.clone());
    let done = queue(raw_hwnd, move || {
        if turn.send(()).is_err() || starts.recv().is_err() {
            return Err(WindowError::MovedAway(raw_hwnd));
        }
        #[cfg(test)]
        tests::wait_while_paused(raw_hwnd);
        runs.start(&begins, raw_hwnd, while_allowed)?;
        step().map_err(|why| match why {
            WindowError::NotSent(why) => {
                begins.take_back();
                *why
            }
            why => why,
        })
    });
    let late = |_| WindowError::Unresponsive(raw_hwnd);
    comes.recv_timeout(patience).map_err(late)?;
    may_start()?;
    start
        .send(())
        .map_err(|_| WindowError::MovedAway(raw_hwnd))?;
    let moved = done.recv_timeout(patience).map_err(late);
    permit.stop();
    let moved = moved.flatten();
    if moved.is_err() && !permit.started() {
        // Whoever stopped it says why.
        may_start()?;
    }
    moved
}

fn run_moves(raw_hwnd: u64) {
    loop {
        let step = {
            let mut moves = MOVES.lock();
            let Some(step) = moves.get_mut(&raw_hwnd).and_then(VecDeque::pop_front) else {
                moves.remove(&raw_hwnd);
                return;
            };
            step
        };
        step();
    }
}

#[cfg(test)]
pub(in crate::win) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::Sender;

    const LONG: Duration = Duration::from_secs(10);
    const SHORT: Duration = Duration::from_millis(20);

    /// The moves that wait between the word of their caller and their start, by window.
    static PAUSED: Mutex<BTreeMap<u64, Pause>> = Mutex::new(BTreeMap::new());

    /// Tells that the move waits, and when it goes on.
    type Pause = (Sender<()>, Receiver<()>);

    pub(super) fn wait_while_paused(window: u64) {
        let paused = PAUSED.lock().remove(&window);
        if let Some((there, goes_on)) = paused {
            there.send(()).unwrap();
            goes_on.recv().ok();
        }
    }

    /// A move that Windows does not let run after its caller allowed it, until this drops.
    pub(in crate::win) struct Paused {
        there: Receiver<()>,
        _go: Sender<()>,
    }

    impl Paused {
        /// Wait until the caller of the move has allowed it.
        pub(in crate::win) fn wait(&self) {
            self.there.recv_timeout(LONG).unwrap();
        }
    }

    /// Pause the next move of `window` that is allowed to start.
    pub(in crate::win) fn pause_next(window: u64) -> Paused {
        let ((at_it, there), (go, goes_on)) = (channel(), channel());
        PAUSED.lock().insert(window, (at_it, goes_on));
        Paused { there, _go: go }
    }

    fn anyway(begin: Begin<'_>) -> Result<(), WindowError> {
        begin()
    }

    /// A move that keeps the queue of `window` busy until the sender drops.
    fn occupy(window: u64) -> Sender<()> {
        let (go, until) = channel::<()>();
        let (at_it, busy) = channel();
        let queued = move_in_order(window, Duration::ZERO, move || {
            at_it.send(()).unwrap();
            until.recv().ok();
            Ok(())
        });
        assert_eq!(queued.unwrap(), Placement::Queued);
        busy.recv_timeout(LONG).unwrap();
        go
    }

    /// Wait until every move that was asked for has had its turn.
    fn all_done(window: u64) {
        assert_eq!(
            move_in_order(window, LONG, || Ok(())).unwrap(),
            Placement::Done
        );
    }

    fn flag() -> (Arc<AtomicBool>, impl FnOnce() -> Result<(), WindowError>) {
        let moved = Arc::new(AtomicBool::new(false));
        let sets = Arc::clone(&moved);
        (moved, move || {
            sets.store(true, Ordering::SeqCst);
            Ok(())
        })
    }

    #[test]
    fn a_move_whose_turn_comes_after_its_caller_gave_up_never_starts() {
        let window = 0xA1;
        let busy = occupy(window);
        let (began, (moved, step)) = (Began::default(), flag());
        let asks = || panic!("nobody waits for the turn any more");
        let late = move_if_allowed(&began, (window, window), SHORT, asks, anyway, step);
        assert!(matches!(late, Err(WindowError::Unresponsive(_))));
        assert!(!began.get(), "it never started");
        drop(busy);
        all_done(window);
        assert!(!moved.load(Ordering::SeqCst));
    }

    #[test]
    fn a_takeover_while_a_move_waits_for_its_turn_stops_it() {
        let window = 0xA2;
        let busy = occupy(window);
        let (began, (moved, step)) = (Began::default(), flag());
        let taken_over = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let waits = scope.spawn(|| {
                let may_start = || {
                    if taken_over.load(Ordering::SeqCst) {
                        return Err(WindowError::Refused("taken over".into()));
                    }
                    Ok(())
                };
                move_if_allowed(&began, (window, window), LONG, may_start, anyway, step)
            });
            while MOVES.lock()[&window].is_empty() {
                std::thread::yield_now();
            }
            taken_over.store(true, Ordering::SeqCst);
            drop(busy);
            let stopped = waits.join().unwrap();
            assert!(matches!(stopped, Err(WindowError::Refused(_))));
        });
        all_done(window);
        assert!(!began.get());
        assert!(!moved.load(Ordering::SeqCst));
    }

    #[test]
    fn a_move_under_way_has_begun_though_its_caller_gives_up() {
        let window = 0xA3;
        let began = Began::default();
        let (go, until) = channel::<()>();
        let (ended, ends) = channel();
        let late = move_if_allowed(
            &began,
            (window, window),
            Duration::from_millis(500),
            || Ok(()),
            anyway,
            move || {
                until.recv().ok();
                ended.send(()).unwrap();
                Ok(())
            },
        );
        assert!(matches!(late, Err(WindowError::Unresponsive(_))));
        assert!(began.get());
        drop(go);
        ends.recv_timeout(LONG).unwrap();
    }

    #[test]
    fn an_allowed_move_runs_after_the_ones_before_it() {
        let window = 0xA4;
        let (began, (moved, step)) = (Began::default(), flag());
        assert!(!is_moving(window));
        move_if_allowed(&began, (window, window), LONG, || Ok(()), anyway, step).unwrap();
        assert!(began.get() && moved.load(Ordering::SeqCst));
    }

    /// Allow a move, run `meanwhile` before its thread gets to run again, and tell what came of
    /// it: what its caller got, whether it began and whether anything moved.
    fn paused(
        window: u64,
        patience: Duration,
        may_start: impl Fn() -> Result<(), WindowError> + Sync,
        while_allowed: impl FnOnce(Begin<'_>) -> Result<(), WindowError> + Send + 'static,
        meanwhile: impl FnOnce(),
    ) -> (Result<(), WindowError>, bool, bool) {
        let (began, (moved, step)) = (Began::default(), flag());
        let (input_to, pause) = (window + 0x100, pause_next(window));
        let result = std::thread::scope(|scope| {
            let moves = scope.spawn(|| {
                let windows = (input_to, window);
                move_if_allowed(&began, windows, patience, &may_start, while_allowed, step)
            });
            pause.wait();
            assert!(!began.get(), "it was only allowed to start");
            meanwhile();
            if patience == SHORT {
                while !moves.is_finished() {
                    std::thread::yield_now();
                }
            }
            drop(pause);
            moves.join().unwrap()
        });
        all_done(window);
        (result, began.get(), moved.load(Ordering::SeqCst))
    }

    #[test]
    fn a_takeover_stops_a_move_that_was_allowed_but_has_yet_to_start() {
        let window = 0xA5;
        let taken_over = AtomicBool::new(false);
        let may_start = || {
            if taken_over.load(Ordering::SeqCst) {
                return Err(WindowError::Refused("taken over".into()));
            }
            Ok(())
        };
        let takes_over = || {
            taken_over.store(true, Ordering::SeqCst);
            stop_moves(window + 0x100);
        };
        let (stopped, began, moved) = paused(window, LONG, may_start, anyway, takes_over);
        assert!(matches!(stopped, Err(WindowError::Refused(_))));
        assert!(!began && !moved);
        // The user handed back at once, so the caller would allow it again.
        let stops = || stop_moves(window + 0x100);
        let (stopped, began, moved) = paused(window, LONG, || Ok(()), anyway, stops);
        assert!(matches!(stopped, Err(WindowError::MovedAway(_))));
        assert!(!began && !moved);
        // Input to another window goes on.
        let other = || stop_moves(window);
        let (done, began, moved) = paused(window, LONG, || Ok(()), anyway, other);
        assert!(done.is_ok() && began && moved);
    }

    #[test]
    fn an_allowed_move_never_starts_once_its_caller_gave_up() {
        let (late, began, moved) = paused(0xA6, SHORT, || Ok(()), anyway, || ());
        assert!(matches!(late, Err(WindowError::Unresponsive(_))));
        assert!(!began && !moved);
    }

    #[test]
    fn what_ends_after_a_move_was_allowed_stops_it_right_before_its_start() {
        let ended = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&ended);
        let while_held = move |begin: Begin<'_>| {
            if seen.load(Ordering::SeqCst) {
                return Err(WindowError::MovedAway(1));
            }
            begin()
        };
        let ends = || ended.store(true, Ordering::SeqCst);
        let (stopped, began, moved) = paused(0xA7, LONG, || Ok(()), while_held, ends);
        assert!(matches!(stopped, Err(WindowError::MovedAway(1))));
        assert!(!began && !moved);
    }

    #[test]
    fn a_takeover_after_the_start_finds_the_move_begun() {
        let window = 0xA8;
        let began = Began::default();
        let starts = began.clone();
        let step = move || {
            stop_moves(window);
            assert!(starts.get());
            Ok(())
        };
        move_if_allowed(&began, (window, window), LONG, || Ok(()), anyway, step).unwrap();
        assert!(began.get());
    }

    #[test]
    fn a_move_that_refuses_before_it_touches_the_window_never_began() {
        let window = 0xA9;
        let refuse = |began: &Began, why: fn() -> WindowError| {
            let step = move || Err(why());
            move_if_allowed(began, (window, window), LONG, || Ok(()), anyway, step).unwrap_err()
        };
        let unsent = || WindowError::NotSent(Box::new(WindowError::MovedAway(1)));
        let began = Began::default();
        assert!(matches!(refuse(&began, unsent), WindowError::MovedAway(1)));
        assert!(!began.get());
        // It failed after it moved the window.
        refuse(&began, || WindowError::MovedAway(1));
        assert!(began.get());
        // What the action sent before still counts.
        refuse(&began, unsent);
        assert!(began.get());
    }
}
