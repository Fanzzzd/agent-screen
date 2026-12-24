//! The moves of each window, which run one after the other: a busy app may hold one up for long.

use super::{Placement, WindowError};
use crate::win::delivery::Began;
use parking_lot::Mutex;
use std::collections::{BTreeMap, VecDeque};
use std::sync::mpsc::{Receiver, channel};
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

/// As [`move_in_order`], for a move that only its caller may let start. The caller runs
/// `may_start` when the turn of the move has come, right before `step`. The move never starts
/// when that refuses, or when the caller stopped waiting before the turn came. `began` tells
/// whether it started, after which it may end late.
pub(in crate::win) fn move_if_allowed(
    began: &Began,
    raw_hwnd: u64,
    patience: Duration,
    may_start: impl FnOnce() -> Result<(), WindowError>,
    step: impl FnOnce() -> Result<(), WindowError> + Send + 'static,
) -> Result<(), WindowError> {
    let (turn, comes) = channel();
    // Dropped when this returns, which takes the permission from a move that has yet to start.
    let (start, starts) = channel();
    let done = queue(raw_hwnd, move || {
        if turn.send(()).is_err() || starts.recv().is_err() {
            return Err(WindowError::MovedAway(raw_hwnd));
        }
        step()
    });
    let late = |_| WindowError::Unresponsive(raw_hwnd);
    comes.recv_timeout(patience).map_err(late)?;
    may_start()?;
    began.post(raw_hwnd, || {
        start.send(()).map_err(|_| WindowError::MovedAway(raw_hwnd))
    })?;
    done.recv_timeout(patience).map_err(late)?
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
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::Sender;

    const LONG: Duration = Duration::from_secs(10);
    const SHORT: Duration = Duration::from_millis(20);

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
        let late = move_if_allowed(&began, window, SHORT, asks, step);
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
                move_if_allowed(&began, window, LONG, may_start, step)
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
            window,
            Duration::from_millis(500),
            || Ok(()),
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
        move_if_allowed(&began, window, LONG, || Ok(()), step).unwrap();
        assert!(began.get() && moved.load(Ordering::SeqCst));
    }
}
