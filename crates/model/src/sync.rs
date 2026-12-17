//! Locking that survives a poisoned mutex.

use crate::host::{Mutex, MutexGuard, PoisonError};

/// A lock that keeps working after a thread panicked while holding it.
///
/// Every mutex here guards a plain map, slot or counter that each holder
/// leaves consistent between statements, so the data under a poisoned lock
/// is still good. Taking it beats panicking every later caller.
pub(crate) trait LockExt<T> {
    fn locked(&self) -> MutexGuard<'_, T>;
}

impl<T> LockExt<T> for Mutex<T> {
    fn locked(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
