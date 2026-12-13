//! A resource made once it can be (#342): an event tap that macOS refused
//! is tried again by the next caller, where a `OnceLock<Option<T>>` kept
//! the refusal for the life of the process. A made one is kept, and two
//! attempts never run at once.

use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

pub(crate) struct TryOnce<T> {
    made: OnceLock<T>,
    making: Mutex<()>,
}

impl<T> TryOnce<T> {
    pub(crate) const fn new() -> Self {
        Self {
            made: OnceLock::new(),
            making: Mutex::new(()),
        }
    }

    /// The made value, if one is.
    pub(crate) fn get(&self) -> Option<&T> {
        self.made.get()
    }

    /// The made value, making it with `make` if none is yet. A `make` that
    /// gives nothing leaves nothing kept.
    pub(crate) fn get_or_try(&self, make: impl FnOnce() -> Option<T>) -> Option<&T> {
        if let Some(made) = self.made.get() {
            return Some(made);
        }
        let _making = self
            .making
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(made) = self.made.get() {
            return Some(made);
        }
        let made = make()?;
        self.made.set(made).ok();
        self.made.get()
    }
}

/// One attempt at a time that runs on its own thread, as installing an
/// event tap, which then serves its run loop there (#342). A caller waits
/// up to its timeout; an attempt still running then stays in flight, and
/// what it makes waits for the next caller instead of a second attempt
/// starting beside it. A failed attempt lets the next caller start one.
pub(crate) struct InFlight<T> {
    slot: Mutex<Slot<T>>,
    done: Condvar,
}

enum Slot<T> {
    Idle,
    Running,
    Made(T),
}

/// The running attempt's way to hand back what it made.
pub(crate) struct Report<T: 'static>(&'static InFlight<T>);

impl<T> Report<T> {
    /// The attempt is over: `made` waits for a caller, or nothing did.
    pub(crate) fn made(self, made: Option<T>) {
        let mut slot = self
            .0
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = match made {
            Some(made) => Slot::Made(made),
            None => Slot::Idle,
        };
        self.0.done.notify_all();
    }
}

impl<T> InFlight<T> {
    pub(crate) const fn new() -> Self {
        Self {
            slot: Mutex::new(Slot::Idle),
            done: Condvar::new(),
        }
    }

    /// What an attempt made, starting one with `start` if none runs.
    /// `start` hands the `Report` to the attempt's thread, and is false if
    /// it couldn't start it. Waits up to `timeout` for the attempt.
    pub(crate) fn get(
        &'static self,
        timeout: Duration,
        start: impl FnOnce(Report<T>) -> bool,
    ) -> Option<T> {
        let mut slot = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*slot, Slot::Idle) {
            *slot = Slot::Running;
            drop(slot);
            if !start(Report(self)) {
                let mut slot = self
                    .slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if matches!(*slot, Slot::Running) {
                    *slot = Slot::Idle;
                }
                return None;
            }
            slot = self
                .slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        let (mut slot, _) = self
            .done
            .wait_timeout_while(slot, timeout, |s| matches!(s, Slot::Running))
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match std::mem::replace(&mut *slot, Slot::Idle) {
            Slot::Made(made) => Some(made),
            Slot::Running => {
                *slot = Slot::Running;
                None
            }
            Slot::Idle => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// An installer that takes `ms`, then makes `made`, counting its runs.
    fn installer(
        runs: &'static AtomicUsize,
        ms: u64,
        made: Option<u32>,
    ) -> impl FnOnce(Report<u32>) -> bool {
        move |report| {
            runs.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(ms));
                report.made(made);
            });
            true
        }
    }

    #[test]
    fn a_slow_attempt_stays_the_only_one_and_its_result_serves_the_next_caller() {
        let flight: &'static InFlight<u32> = Box::leak(Box::new(InFlight::new()));
        let runs: &'static AtomicUsize = Box::leak(Box::new(AtomicUsize::new(0)));
        let short = Duration::from_millis(20);
        // An install that answers only when the test lets it, so a slow
        // machine can't make it answer before the callers give up.
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let slow = move |report: Report<u32>| {
            runs.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                gate.recv().ok();
                report.made(Some(7));
            });
            true
        };
        // The caller gives up before the install answers.
        assert_eq!(flight.get(short, slow), None);
        // A caller meanwhile starts no second install.
        assert_eq!(flight.get(short, installer(runs, 0, Some(8))), None);
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        release.send(()).unwrap();
        // The late tap goes to the next caller, made once.
        let long = Duration::from_secs(2);
        assert_eq!(flight.get(long, installer(runs, 0, Some(9))), Some(7));
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_failed_attempt_lets_the_next_caller_try_again() {
        let flight: &'static InFlight<u32> = Box::leak(Box::new(InFlight::new()));
        let runs: &'static AtomicUsize = Box::leak(Box::new(AtomicUsize::new(0)));
        let long = Duration::from_secs(2);
        assert_eq!(flight.get(long, installer(runs, 0, None)), None);
        assert_eq!(flight.get(long, installer(runs, 0, Some(3))), Some(3));
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        // An attempt that couldn't start leaves none in flight.
        assert_eq!(flight.get(long, |_| false), None);
        assert_eq!(flight.get(long, installer(runs, 0, Some(4))), Some(4));
    }

    #[test]
    fn a_failed_make_is_tried_again_and_a_made_one_is_kept() {
        let once = TryOnce::new();
        let tries = AtomicUsize::new(0);
        let make = |ok: bool| {
            tries.fetch_add(1, Ordering::SeqCst);
            ok.then_some(7)
        };
        assert_eq!(once.get_or_try(|| make(false)), None);
        assert_eq!(once.get_or_try(|| make(true)), Some(&7));
        // Kept: not made again.
        assert_eq!(once.get_or_try(|| make(false)), Some(&7));
        assert_eq!(tries.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn attempts_from_several_threads_make_it_once() {
        let once = TryOnce::new();
        let tries = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    once.get_or_try(|| {
                        tries.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(5));
                        Some(1)
                    })
                });
            }
        });
        assert_eq!(tries.load(Ordering::SeqCst), 1);
    }
}
