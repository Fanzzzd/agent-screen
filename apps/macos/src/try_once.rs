//! A resource made once it can be (#342): an event tap that macOS refused
//! is tried again by the next caller, where a `OnceLock<Option<T>>` kept
//! the refusal for the life of the process. A made one is kept, and two
//! attempts never run at once.

use std::sync::{Mutex, OnceLock};

pub struct TryOnce<T> {
    made: OnceLock<T>,
    making: Mutex<()>,
}

impl<T> TryOnce<T> {
    pub const fn new() -> Self {
        Self {
            made: OnceLock::new(),
            making: Mutex::new(()),
        }
    }

    /// The made value, if one is.
    pub fn get(&self) -> Option<&T> {
        self.made.get()
    }

    /// The made value, making it with `make` if none is yet. A `make` that
    /// gives nothing leaves nothing kept.
    pub fn get_or_try(&self, make: impl FnOnce() -> Option<T>) -> Option<&T> {
        if let Some(made) = self.made.get() {
            return Some(made);
        }
        let _making = self.making.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(made) = self.made.get() {
            return Some(made);
        }
        let made = make()?;
        let _ = self.made.set(made);
        self.made.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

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
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        Some(1)
                    })
                });
            }
        });
        assert_eq!(tries.load(Ordering::SeqCst), 1);
    }
}
