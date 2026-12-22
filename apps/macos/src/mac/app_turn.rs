//! The App Turn (`agent_screen_model::app_turn`, ADR 0030): one Agent
//! Display at a time delivers input to a process, for one call. A call
//! that finds another display's turn waits up to `WAIT_MS`, then sends
//! nothing.
//!
//! A display's input thread is bound to its display: input it sends takes
//! the process's turn for the rest of the job that sends it. A launch and
//! a real-input loan hold the turn themselves ([`hold`]). Input from a
//! thread bound to no display, as an accessibility action, takes no turn
//! but waits out a loan, which moves the user's own pointer.

use crate::model::DisplayId;
use agent_screen_model::app_turn::{Enter, Turn, Turns, WAIT_MS, What};
use parking_lot::{Condvar, Mutex, MutexGuard};
use std::cell::RefCell;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

static TURNS: Mutex<Turns> = Mutex::new(Turns::new());
static FREED: Condvar = Condvar::new();

fn turns() -> MutexGuard<'static, Turns> {
    TURNS.lock()
}

fn now_ms() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    crate::num::elapsed_ms(*START)
}

/// Why a call sent nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Busy {
    /// Another display's turn at `pid` outlasted the wait.
    Turn { pid: i32, holder: Turn, secs: u64 },
    /// `pid`'s key window stayed on display `holder`, another session's,
    /// after the target was made main.
    KeyWindow { pid: i32, holder: DisplayId },
}

impl Busy {
    pub(crate) fn pid(self) -> i32 {
        match self {
            Self::Turn { pid, .. } | Self::KeyWindow { pid, .. } => pid,
        }
    }
}

/// A display's turn at a process, until dropped.
#[derive(Debug)]
pub(crate) struct Held {
    pid: i32,
    display: DisplayId,
}

impl Drop for Held {
    fn drop(&mut self) {
        turns().leave(self.pid, self.display);
        FREED.notify_all();
    }
}

/// Take `pid`'s turn for `display`, waiting up to `WAIT_MS` for another
/// display's.
pub(crate) fn hold(pid: i32, display: DisplayId, what: What) -> Result<Held, Busy> {
    match hold_while(pid, display, what, Instant::now(), || true) {
        Ok(held) => Ok(held),
        Err(Stop::Busy(busy)) => Err(busy),
        Err(Stop::Cancelled) => unreachable!("a wait with no stop never cancels"),
    }
}

/// Take every one of `pids`' turns for `display`, or none, within one
/// `WAIT_MS`: a hosted panel's service and its host app. Once `go` turns
/// false the wait ends and the turns already taken are let go. As in
/// [`hold_while`], `go` must only check a local flag.
pub(crate) fn hold_all_while(
    pids: &[i32],
    display: DisplayId,
    what: What,
    go: impl Fn() -> bool,
) -> Result<Vec<Held>, Stop> {
    let since = Instant::now();
    in_order(pids)
        .into_iter()
        .map(|pid| hold_while(pid, display, what, since, &go))
        .collect()
}

/// The one order in which turns at several processes are taken, so two
/// displays that want the same two never each wait for the other's.
fn in_order(pids: &[i32]) -> Vec<i32> {
    let mut pids = pids.to_vec();
    pids.sort_unstable();
    pids.dedup();
    pids
}

/// Why [`hold_while`] took no turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    Busy(Busy),
    /// `go` turned false during the wait.
    Cancelled,
}

/// How often a wait for a turn looks at its `go`.
const LOOK: Duration = Duration::from_millis(50);

/// [`hold`], counting the wait from `since` and giving up as soon as `go`
/// turns false: a loan's wait ends at once when the user touches their
/// mouse or keyboard, or stops the grant. `go` runs with every display's
/// turns locked: it must never ask WindowServer or an app.
pub(crate) fn hold_while(
    pid: i32,
    display: DisplayId,
    what: What,
    since: Instant,
    go: impl Fn() -> bool,
) -> Result<Held, Stop> {
    let mut held = turns();
    loop {
        // Before every entry, a free pid's too: a touch or a held press
        // that came while the turn freed still stops the loan.
        if !go() {
            return Err(Stop::Cancelled);
        }
        let waited = since.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
        match held.enter(pid, display, what, now_ms(), waited) {
            Enter::Go => return Ok(Held { pid, display }),
            Enter::Refuse { holder } => {
                let secs = now_ms().saturating_sub(holder.since_ms) / 1000;
                let display_id = display;
                tracing::info!(
                    "app turn: display {display_id} refused at pid {pid}: display {} has held it {secs} s for {:?}",
                    holder.display,
                    holder.what
                );
                return Err(Stop::Busy(Busy::Turn { pid, holder, secs }));
            }
            Enter::Wait { .. } => {
                let left = Duration::from_millis(WAIT_MS.saturating_sub(waited).max(1));
                FREED.wait_for(&mut held, left.min(LOOK));
            }
        }
    }
}

/// Wait while a loan holds `pid`, up to `WAIT_MS`. False when it still
/// does; on a display's input thread the job's [`job_done`] then says so.
fn wait_out_loan(pid: i32, go: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    let mut held = turns();
    loop {
        if !go() {
            return false;
        }
        let Some(holder) = held.holder(pid).filter(|t| t.what == What::Loan) else {
            return true;
        };
        let left = Duration::from_millis(WAIT_MS).saturating_sub(start.elapsed());
        if left.is_zero() {
            tracing::info!("app turn: a loan still holds pid {pid}; nothing sent");
            let secs = now_ms().saturating_sub(holder.since_ms) / 1000;
            if HERE.with(|here| here.borrow().display.is_some()) {
                note(Busy::Turn { pid, holder, secs });
            }
            return false;
        }
        FREED.wait_for(&mut held, left.min(LOOK));
    }
}

/// Before input to `pid` that moves no key focus, as a hover: wait out a
/// loan only, from any thread. A process refused once in a job is refused
/// again at once.
pub(crate) fn pass(pid: i32, go: impl Fn() -> bool) -> bool {
    if HERE.with(|here| here.borrow().busy.is_some_and(|b| b.pid() == pid)) {
        return false;
    }
    wait_out_loan(pid, go)
}

#[derive(Default)]
struct Here {
    display: Option<DisplayId>,
    held: Vec<Held>,
    busy: Option<Busy>,
}

thread_local! {
    static HERE: RefCell<Here> = RefCell::default();
}

/// Bind this thread to `display`'s input.
pub(crate) fn bind(display: DisplayId) {
    HERE.with(|here| here.borrow_mut().display = Some(display));
}

/// Before input to `pid` goes out from this thread: on a display's input
/// thread, take the process's turn for the rest of the job; elsewhere, wait
/// out a loan. False when nothing may go out; the job's [`job_done`] says
/// why. A process refused once in a job is refused again at once.
pub(crate) fn take(pid: i32, what: What) -> bool {
    take_while(pid, what, || true)
}

/// A queued agent press must give way to Takeover, even when another
/// display keeps the process busy. As in `hold_while`, `go` runs with
/// the turns locked and must only check a local flag.
pub(crate) fn take_while(pid: i32, what: What, go: impl Fn() -> bool) -> bool {
    take_since(pid, what, Instant::now(), &go)
}

/// [`take_while`] for all of `pids`, as a hosted panel's service and its host
/// app, within one `WAIT_MS`. For the start of a job, before anything goes
/// out: turns the job took for another pick are let go first, so the wait
/// never holds one turn while asking for a lower one ([`in_order`]).
pub(crate) fn take_all_while(pids: &[i32], what: What, go: impl Fn() -> bool) -> bool {
    let pids = in_order(pids);
    let stale = HERE.with(|here| {
        let mut here = here.borrow_mut();
        let holds = |pid: &i32| here.held.iter().any(|h| h.pid == *pid);
        if pids.iter().all(holds) {
            Vec::new()
        } else {
            std::mem::take(&mut here.held)
        }
    });
    drop(stale);
    let since = Instant::now();
    pids.into_iter()
        .all(|pid| take_since(pid, what, since, &go))
}

/// Take this job's turns at `pids` out of the job, to outlast it: a key held
/// down keeps them until its release has gone out.
pub(crate) fn keep(pids: &[i32]) -> Vec<Held> {
    HERE.with(|here| {
        here.borrow_mut()
            .held
            .extract_if(.., |h| pids.contains(&h.pid))
            .collect()
    })
}

fn take_since(pid: i32, what: What, since: Instant, go: &impl Fn() -> bool) -> bool {
    let (display, holding, refused) = HERE.with(|here| {
        let here = here.borrow();
        (
            here.display,
            here.held.iter().any(|h| h.pid == pid),
            here.busy.is_some_and(|b| b.pid() == pid),
        )
    });
    let Some(display) = display else {
        return wait_out_loan(pid, go);
    };
    if holding {
        return go();
    }
    if refused {
        return false;
    }
    match hold_while(pid, display, what, since, go) {
        Ok(held) => {
            HERE.with(|here| here.borrow_mut().held.push(held));
            true
        }
        Err(Stop::Cancelled) => false,
        Err(Stop::Busy(busy)) => {
            note(busy);
            false
        }
    }
}

/// Note why the job sends nothing.
pub(crate) fn note(busy: Busy) {
    HERE.with(|here| here.borrow_mut().busy = Some(busy));
}

/// The job on this thread is done: its turns end. Why it was refused, if
/// it was.
pub(crate) fn job_done() -> Option<Busy> {
    let (held, busy) = HERE.with(|here| {
        let mut here = here.borrow_mut();
        (std::mem::take(&mut here.held), here.busy.take())
    });
    drop(held);
    busy
}

/// The display that has `pid`'s turn now.
#[cfg(test)]
pub(crate) fn holder(pid: i32) -> Option<DisplayId> {
    turns().holder(pid).map(|t| t.display)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_displays_taking_the_same_two_turns_never_wait_for_each_other() {
        let (low, high) = (101_030, 101_031);
        let start = Instant::now();
        let went = std::thread::scope(|scope| {
            [(61, [low, high]), (62, [high, low])]
                .map(|(display, pids)| {
                    scope.spawn(move || {
                        bind(display);
                        (0..200).all(|_| {
                            let went = take_all_while(&pids, What::Keys, || true);
                            std::thread::yield_now();
                            job_done().is_none() && went
                        })
                    })
                })
                .map(|thread| thread.join().unwrap())
        });
        assert_eq!(went, [true, true]);
        assert!(start.elapsed() < Duration::from_millis(WAIT_MS));
        assert_eq!((holder(low), holder(high)), (None, None));
    }

    #[test]
    fn a_new_pick_lets_go_of_a_higher_turn_before_it_waits_for_a_lower_one() -> Result<(), Busy> {
        let (low, high) = (101_032, 101_033);
        let other = hold(low, 63, What::Keys)?;
        bind(64);
        assert!(take(high, What::Keys));
        // While this display waits for the low turn, the high one is free.
        let free = std::cell::Cell::new(false);
        let looks = std::cell::Cell::new(0);
        let went = take_all_while(&[high, low], What::Keys, || {
            looks.set(looks.get() + 1);
            free.set(HERE.with(|here| here.borrow().held.is_empty()));
            looks.get() < 2
        });
        assert!(!went && free.get());
        drop(other);
        assert!(take_all_while(&[high, low], What::Keys, || true));
        assert_eq!((holder(low), holder(high)), (Some(64), Some(64)));
        assert_eq!(job_done(), None);
        assert_eq!((holder(low), holder(high)), (None, None));
        Ok(())
    }

    #[test]
    fn a_display_thread_holds_the_turn_for_its_job() {
        let pid = 101_001;
        bind(7);
        assert!(take(pid, What::Keys));
        assert_eq!(turns().holder(pid).map(|t| t.display), Some(7));
        // Another display waits; with the turn freed it goes.
        let other = std::thread::spawn(move || {
            bind(8);
            let went = take(pid, What::Pointer);
            let held_by = turns().holder(pid).map(|t| t.display);
            job_done();
            (went, held_by)
        });
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(job_done(), None);
        assert_eq!(other.join().unwrap(), (true, Some(8)));
        assert_eq!(turns().holder(pid), None);
    }

    #[test]
    fn takeover_aborts_a_queued_press_without_marking_the_app_busy() -> Result<(), Busy> {
        let pid = 101_017;
        let other = hold(pid, 41, What::Keys)?;
        bind(42);
        // The first check passes. Takeover starts while this display
        // waits for the other display to finish typing.
        let allowed = std::cell::Cell::new(true);
        assert!(!take_while(pid, What::Pointer, || allowed.replace(false)));
        assert_eq!(job_done(), None);
        assert_eq!(turns().holder(pid).map(|t| t.display), Some(41));
        drop(other);
        // The user's Viewer press can still take the turn. An agent
        // cannot reuse that turn after it has been stopped.
        assert!(take(pid, What::Pointer));
        assert!(!take_while(pid, What::Pointer, || false));
        assert_eq!(job_done(), None);
        Ok(())
    }

    #[test]
    fn a_queued_hover_or_scroll_stops_during_a_loan() -> Result<(), Busy> {
        let pid = 101_018;
        let loan = hold(pid, 51, What::Loan)?;
        bind(52);
        let allowed = std::cell::Cell::new(true);
        assert!(!pass(pid, || allowed.replace(false)));
        assert_eq!(job_done(), None);
        drop(loan);
        assert!(!pass(pid, || false));
        assert!(pass(pid, || true));
        Ok(())
    }

    #[test]
    fn a_wait_for_a_turn_ends_when_its_go_turns_false() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let pid = 101_003;
        let other = hold(pid, 10, What::Keys).unwrap();
        let go = std::sync::Arc::new(AtomicBool::new(true));
        let flag = go.clone();
        let waiter = std::thread::spawn(move || {
            let start = Instant::now();
            let got = hold_while(pid, 11, What::Loan, start, || flag.load(Ordering::SeqCst));
            (got.err(), start.elapsed())
        });
        std::thread::sleep(Duration::from_millis(80));
        go.store(false, Ordering::SeqCst);
        let (stop, waited) = waiter.join().unwrap();
        assert_eq!(stop, Some(Stop::Cancelled));
        assert!(waited < Duration::from_secs(1));
        assert_eq!(turns().holder(pid).map(|t| t.display), Some(10));
        drop(other);
    }

    #[test]
    fn takeover_during_the_wait_for_a_second_turn_lets_go_of_the_first() -> Result<(), Busy> {
        let (low, high) = (101_034, 101_035);
        let other = hold(high, 65, What::Keys)?;
        // The first look takes the free low turn and the second starts the
        // wait for the high one. The Takeover comes at the third.
        let looks = std::cell::Cell::new(0);
        let start = Instant::now();
        let got = hold_all_while(&[high, low], 66, What::Keys, || {
            looks.set(looks.get() + 1);
            looks.get() < 3
        });
        assert_eq!(got.err(), Some(Stop::Cancelled));
        assert_eq!(looks.get(), 3);
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!((holder(low), holder(high)), (None, Some(65)));
        drop(other);
        let both = hold_all_while(&[high, low], 66, What::Keys, || true);
        assert_eq!(both.map(|held| held.len()), Ok(2));
        assert_eq!((holder(low), holder(high)), (None, None));
        Ok(())
    }

    #[test]
    fn a_false_go_takes_no_free_turn() {
        let pid = 101_004;
        let got = hold_while(pid, 12, What::Loan, Instant::now(), || false);
        assert_eq!(got.err(), Some(Stop::Cancelled));
        assert_eq!(turns().holder(pid), None);
    }

    #[test]
    fn a_go_that_turns_false_as_the_turn_frees_takes_nothing() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let pid = 101_005;
        let other = hold(pid, 13, What::Keys).unwrap();
        let go = std::sync::Arc::new(AtomicBool::new(true));
        let flag = go.clone();
        let waiter = std::thread::spawn(move || {
            hold_while(pid, 14, What::Loan, Instant::now(), || {
                flag.load(Ordering::SeqCst)
            })
            .err()
        });
        std::thread::sleep(Duration::from_millis(30));
        go.store(false, Ordering::SeqCst);
        drop(other);
        assert_eq!(waiter.join().unwrap(), Some(Stop::Cancelled));
        assert_eq!(turns().holder(pid), None);
    }

    #[test]
    fn a_loan_holds_off_a_thread_with_no_display() {
        let pid = 101_002;
        let loan = hold(pid, 9, What::Loan).unwrap();
        let other = std::thread::spawn(move || {
            let start = Instant::now();
            (take(pid, What::Pointer), start.elapsed())
        });
        std::thread::sleep(Duration::from_millis(50));
        drop(loan);
        let (went, waited) = other.join().unwrap();
        assert!(went);
        assert!(waited >= Duration::from_millis(40));
    }
}
