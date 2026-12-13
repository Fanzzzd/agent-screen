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
use std::cell::RefCell;
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

static TURNS: Mutex<Turns> = Mutex::new(Turns::new());
static FREED: Condvar = Condvar::new();

fn turns() -> MutexGuard<'static, Turns> {
    TURNS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn now_ms() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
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
/// mouse or keyboard, or stops the grant.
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
                log::info!(
                    "app turn: display {display} refused at pid {pid}: display {} has held it {secs} s for {:?}",
                    holder.display,
                    holder.what
                );
                return Err(Stop::Busy(Busy::Turn { pid, holder, secs }));
            }
            Enter::Wait { .. } => {
                let left = Duration::from_millis(WAIT_MS.saturating_sub(waited).max(1));
                held = FREED
                    .wait_timeout(held, left.min(LOOK))
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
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
            log::info!("app turn: a loan still holds pid {pid}; nothing sent");
            let secs = now_ms().saturating_sub(holder.since_ms) / 1000;
            if HERE.with(|here| here.borrow().display.is_some()) {
                note(Busy::Turn { pid, holder, secs });
            }
            return false;
        }
        held = FREED
            .wait_timeout(held, left.min(LOOK))
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0;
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
    match hold_while(pid, display, what, Instant::now(), go) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
