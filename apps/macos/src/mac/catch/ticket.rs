//! A new window's place among those a launch asked for
//! (`new_window::asked`), kept while the catch decides the window, on
//! whichever thread.

use agent_screen_model::new_window::asked::{Asked, Turn};
use parking_lot::Mutex;
use std::sync::Arc;

/// Dropped, it counts as taken if it was its turn: whoever has the window
/// now, the launch asked for no other.
pub(super) struct Ticket {
    asked: Arc<Mutex<Asked>>,
    number: u64,
}

impl Ticket {
    pub(super) fn new(asked: &Arc<Mutex<Asked>>) -> Self {
        Self {
            number: asked.lock().enter(),
            asked: Arc::clone(asked),
        }
    }

    pub(super) fn turn(&self) -> Turn {
        self.asked.lock().turn(self.number)
    }

    /// Wait until the windows before this one are decided, for as long as
    /// `wait` says to go on. Returns whether it still did.
    pub(super) fn wait(&self, mut wait: impl FnMut() -> bool) -> bool {
        while self.turn() == Turn::Later {
            if !wait() {
                return false;
            }
        }
        true
    }

    /// Take the window. Returns whether it was its turn.
    pub(super) fn take(self) -> bool {
        self.asked.lock().take(self.number)
    }

    /// The window isn't one asked for.
    pub(super) fn pass(self) {
        self.asked.lock().pass(self.number);
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.asked.lock().take(self.number);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn asked(limit: usize) -> Arc<Mutex<Asked>> {
        Arc::new(Mutex::new(Asked::new(Some(limit))))
    }

    /// The first window is decided by `decide` on a thread of its own, as
    /// one looked at again is, while the second waits. Returns whether the
    /// second was taken.
    fn second_taken(decide: impl FnOnce(Ticket) + Send + 'static) -> bool {
        let asked = asked(1);
        let (first, second) = (Ticket::new(&asked), Ticket::new(&asked));
        let (waits, waiting) = std::sync::mpsc::channel();
        let looks = std::thread::spawn(move || {
            waiting
                .recv_timeout(Duration::from_secs(10))
                .expect("the second window waits");
            decide(first);
        });
        assert!(second.wait(|| {
            waits.send(()).ok();
            std::thread::sleep(Duration::from_millis(1));
            true
        }));
        looks.join().expect("the first window is decided");
        second.take()
    }

    #[test]
    fn a_later_window_never_takes_the_place_of_one_being_looked_at() {
        assert!(!second_taken(|first| assert!(first.take())));
        assert!(!second_taken(drop), "changed hands meanwhile");
        assert!(second_taken(Ticket::pass), "a pop-up that stayed");
    }

    #[test]
    fn a_wait_ends_with_the_catch() {
        let asked = asked(1);
        let (first, second) = (Ticket::new(&asked), Ticket::new(&asked));
        assert!(!second.wait(|| false));
        drop(second);
        assert!(first.take(), "one that waited took nothing");
    }
}
