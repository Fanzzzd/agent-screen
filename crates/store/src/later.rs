//! Writes the caller doesn't wait for (`Store::update_later`): one thread
//! per store runs them in the order they came. A write may wait seconds
//! for another process's lock, or for a disk that stalls; a caller on the
//! main thread must never wait with it.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

type Job = Box<dyn FnOnce() + Send>;

#[derive(Default)]
pub(super) struct Later {
    /// The writer's queue, made with the thread on first use.
    queue: Mutex<Option<Sender<Job>>>,
    /// Jobs queued and not yet done.
    pending: Arc<(Mutex<usize>, Condvar)>,
}

impl Later {
    /// Queue `job` behind every job queued before it.
    pub(super) fn push(&self, job: Job) {
        *self
            .pending
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner) += 1;
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let job = match queue.as_ref() {
            Some(sender) => match sender.send(job) {
                Ok(()) => return,
                // The thread is gone; a new one takes the job.
                Err(error) => error.0,
            },
            None => job,
        };
        let (sender, receiver) = channel::<Job>();
        let pending = self.pending.clone();
        let spawned = std::thread::Builder::new()
            .name("store-writer".into())
            .spawn(move || {
                for job in receiver {
                    if catch_unwind(AssertUnwindSafe(job)).is_err() {
                        log::warn!("store: a queued write panicked");
                    }
                    let (count, done) = &*pending;
                    let mut count = count.lock().unwrap_or_else(PoisonError::into_inner);
                    *count = count.saturating_sub(1);
                    done.notify_all();
                }
            });
        match spawned {
            Ok(_) => match sender.send(job) {
                Ok(()) => *queue = Some(sender),
                // The thread is gone already: write here.
                Err(error) => {
                    drop(queue);
                    (error.0)();
                    self.done_one();
                }
            },
            Err(error) => {
                // No thread: run it here rather than lose it.
                log::warn!("store: no writer thread ({error}); writing now");
                drop(queue);
                job();
                self.done_one();
            }
        }
    }

    fn done_one(&self) {
        let (count, done) = &*self.pending;
        let mut count = count.lock().unwrap_or_else(PoisonError::into_inner);
        *count = count.saturating_sub(1);
        done.notify_all();
    }

    /// Wait until every job queued so far is done, at most `within`.
    /// False when some still wait.
    pub(super) fn settle(&self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        let (count, done) = &*self.pending;
        let mut count = count.lock().unwrap_or_else(PoisonError::into_inner);
        while *count > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            count = done
                .wait_timeout(count, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }
}
