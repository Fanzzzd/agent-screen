//! Which run-loop worker holds an app's window catches. One shared thread
//! once served every session's catch: with 10 agents, Finder's new window
//! waited there behind other apps' Accessibility reads and moves, each up
//! to the 1 s messaging timeout, and showed on the user's screen for 1.4 s
//! (the 10-agent benchmark, 2026-12-11). Each app now gets a worker of its
//! own, so one slow app can't hold up another's move. An app's catches
//! all go to one worker, which keeps their order. Past `MAX_WORKERS` a new
//! app shares the least-loaded worker. A worker ends with its last catch.

#[cfg(not(test))]
use crate::prelude::*;
/// The most workers at once: more apps share them.
pub const MAX_WORKERS: usize = 8;

/// Where a catch of an app goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Assigned {
    /// To this running worker.
    Existing(u64),
    /// To a worker to start now, with this id.
    New(u64),
}

impl Assigned {
    /// The worker's id.
    #[must_use]
    pub const fn worker(self) -> u64 {
        match self {
            Self::Existing(w) | Self::New(w) => w,
        }
    }
}

/// The live catches by app and worker.
#[derive(Clone, Debug, Default)]
pub struct Workers {
    /// (app, its worker, its live catches).
    apps: Vec<(i32, u64, usize)>,
    /// Running workers.
    running: Vec<u64>,
    next: u64,
}

impl Workers {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            apps: Vec::new(),
            running: Vec::new(),
            next: 0,
        }
    }

    /// A catch of `pid` begins: the worker it goes to.
    pub fn assign(&mut self, pid: i32) -> Assigned {
        if let Some(app) = self.apps.iter_mut().find(|(p, ..)| *p == pid) {
            app.2 += 1;
            return Assigned::Existing(app.1);
        }
        let least = if self.running.len() < MAX_WORKERS {
            None
        } else {
            self.running
                .iter()
                .copied()
                .min_by_key(|&w| (self.load(w), w))
        };
        let assigned = if let Some(least) = least {
            Assigned::Existing(least)
        } else {
            let id = self.next;
            self.next += 1;
            self.running.push(id);
            Assigned::New(id)
        };
        self.apps.push((pid, assigned.worker(), 1));
        assigned
    }

    /// A catch of `pid` ended, or never began: the worker to end, when that
    /// was its last catch.
    pub fn release(&mut self, pid: i32) -> Option<u64> {
        let i = self.apps.iter().position(|(p, ..)| *p == pid)?;
        let worker = self.apps[i].1;
        self.apps[i].2 -= 1;
        if self.apps[i].2 > 0 {
            return None;
        }
        self.apps.remove(i);
        if self.apps.iter().any(|(_, w, _)| *w == worker) {
            return None;
        }
        self.running.retain(|&w| w != worker);
        Some(worker)
    }

    /// The worker `pid`'s catches go to now.
    #[must_use]
    pub fn worker_of(&self, pid: i32) -> Option<u64> {
        self.apps
            .iter()
            .find(|(p, ..)| *p == pid)
            .map(|(_, w, _)| *w)
    }

    /// How many workers run.
    #[must_use]
    pub fn running(&self) -> usize {
        self.running.len()
    }

    fn load(&self, worker: u64) -> usize {
        self.apps
            .iter()
            .filter(|(_, w, _)| *w == worker)
            .map(|(.., n)| n)
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINDER: i32 = 300;
    const NOTES: i32 = 400;

    #[test]
    fn each_app_gets_a_worker_of_its_own() {
        let mut w = Workers::new();
        let finder = w.assign(FINDER);
        let notes = w.assign(NOTES);
        assert!(matches!(finder, Assigned::New(_)));
        assert!(matches!(notes, Assigned::New(_)));
        assert_ne!(finder.worker(), notes.worker());
    }

    #[test]
    fn an_apps_catches_share_its_worker_and_keep_their_order() {
        let mut w = Workers::new();
        let first = w.assign(FINDER).worker();
        assert_eq!(w.assign(FINDER), Assigned::Existing(first));
        assert_eq!(w.release(FINDER), None, "one catch of Finder lives");
        assert_eq!(w.worker_of(FINDER), Some(first));
        assert_eq!(w.release(FINDER), Some(first), "its last catch ended");
        assert_eq!(w.running(), 0);
        assert_eq!(w.worker_of(FINDER), None);
    }

    #[test]
    fn a_worker_ends_with_its_last_catch_and_a_new_one_starts_after() {
        let mut w = Workers::new();
        let first = w.assign(FINDER).worker();
        assert_eq!(w.release(FINDER), Some(first));
        let again = w.assign(FINDER);
        assert!(matches!(again, Assigned::New(id) if id != first));
    }

    #[test]
    fn past_the_cap_apps_share_the_least_loaded_worker() {
        let mut w = Workers::new();
        let workers: Vec<u64> = (1_000..)
            .take(MAX_WORKERS)
            .map(|pid| w.assign(pid).worker())
            .collect();
        // The first app has two catches; the rest one each.
        w.assign(1_000);
        let shared = w.assign(NOTES);
        assert_eq!(w.running(), MAX_WORKERS);
        assert_eq!(shared, Assigned::Existing(workers[1]));
        // The shared worker lives while either app has a catch.
        assert_eq!(w.release(1_001), None);
        assert_eq!(w.release(NOTES), Some(workers[1]));
    }

    #[test]
    fn releasing_an_app_with_no_catch_does_nothing() {
        let mut w = Workers::new();
        assert_eq!(w.release(FINDER), None);
        w.assign(NOTES);
        assert_eq!(w.release(FINDER), None);
        assert_eq!(w.running(), 1);
    }
}
