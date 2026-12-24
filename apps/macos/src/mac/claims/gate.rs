//! How claim writes end at quit. A write can take as long as the disk does,
//! so the quit waits only for its last step, the rename that puts the claim
//! file in place, and no rename leaves a file behind once the gate closed.

use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// A claim file written after the quit began.
pub(crate) const CLOSED: &str = "Agent Screen is quitting";

pub(crate) struct Gate {
    closed: AtomicBool,
    renaming: Mutex<()>,
}

impl Gate {
    pub(crate) const fn new() -> Self {
        Self {
            closed: AtomicBool::new(false),
            renaming: Mutex::new(()),
        }
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Put a written claim file in place with `rename`. None, with nothing
    /// renamed, once the gate closed. `close` may give up waiting for this
    /// rename and remove the file before it lands: `remove` then removes it.
    pub(crate) fn put<T>(&self, rename: impl FnOnce() -> T, remove: impl FnOnce()) -> Option<T> {
        let _renaming = self.renaming.lock();
        if self.is_closed() {
            return None;
        }
        let renamed = rename();
        if self.is_closed() {
            remove();
            return None;
        }
        Some(renamed)
    }

    /// Let no rename start from now on, and wait until `deadline` for one
    /// under way. False when it still runs, and will remove its own file.
    /// The caller then removes the claim files.
    pub(crate) fn close(&self, deadline: Instant) -> bool {
        self.closed.store(true, Ordering::SeqCst);
        self.renaming.try_lock_until(deadline).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn a_rename_the_quit_stopped_waiting_for_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("claims.json");
        let gate = Gate::new();
        let (started, renaming) = channel();
        let (go, stuck) = channel::<()>();
        std::thread::scope(|scope| {
            let (gate, path) = (&gate, &path);
            let writer = scope.spawn(move || {
                gate.put(
                    || {
                        started.send(()).unwrap();
                        stuck.recv().unwrap();
                        fs_err::write(path, "late").unwrap();
                    },
                    || fs_err::remove_file(path).unwrap(),
                )
            });
            renaming.recv().unwrap();
            assert!(!gate.close(Instant::now() + Duration::from_millis(20)));
            assert!(!path.exists());
            go.send(()).unwrap();
            assert_eq!(writer.join().unwrap(), None);
        });
        assert!(!path.exists());
        assert!(gate.close(Instant::now()));
    }

    #[test]
    fn no_rename_starts_once_closed() {
        let gate = Gate::new();
        assert_eq!(gate.put(|| 1, || unreachable!()), Some(1));
        assert!(gate.close(Instant::now()));
        assert_eq!(gate.put(|| unreachable!(), || unreachable!()), None::<()>);
    }
}
