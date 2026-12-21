use super::{Extending, Serial};
use crate::mac::cg;
use parking_lot::{Condvar, Mutex};
use std::time::{Duration, Instant};

const INITIAL_POLL: Duration = Duration::from_millis(50);
const MAX_POLL: Duration = Duration::from_secs(5);
const EXTEND_TIMEOUT: Duration = Duration::from_secs(3);
const STUCK_WARN_AFTER: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug)]
struct Timing {
    initial_poll: Duration,
    max_poll: Duration,
    extend_timeout: Duration,
    stuck_warn_after: Duration,
}

const DEFAULT_TIMING: Timing = Timing {
    initial_poll: INITIAL_POLL,
    max_poll: MAX_POLL,
    extend_timeout: EXTEND_TIMEOUT,
    stuck_warn_after: STUCK_WARN_AFTER,
};

struct Retiring<E, S> {
    seq: u64,
    id: u32,
    started: Instant,
    next_poll: Instant,
    poll_interval: Duration,
    extend: Option<E>,
    serial: Option<S>,
    warned: bool,
}

impl<E, S> Retiring<E, S> {
    fn next_deadline(&self, timing: Timing) -> Instant {
        let mut deadline = self.next_poll;
        if self.extend.is_some() {
            deadline = deadline.min(self.started + timing.extend_timeout);
        }
        if !self.warned {
            deadline = deadline.min(self.started + timing.stuck_warn_after);
        }
        deadline
    }
}

struct StepOutcome<E, S> {
    dropped_extends: Vec<E>,
    dropped_serials: Vec<S>,
    stuck_warnings: Vec<(u32, Duration)>,
}

struct RetireQueue<E, S> {
    timing: Timing,
    next_seq: u64,
    entries: Vec<Retiring<E, S>>,
}

impl<E, S> RetireQueue<E, S> {
    const fn new(timing: Timing) -> Self {
        Self {
            timing,
            next_seq: 0,
            entries: Vec::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn push(&mut self, id: u32, started: Instant, extend: Option<E>, serial: Option<S>) -> bool {
        if extend.is_none() && serial.is_none() {
            return false;
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.entries.push(Retiring {
            seq,
            id,
            started,
            next_poll: started,
            poll_interval: self.timing.initial_poll,
            extend,
            serial,
            warned: false,
        });
        true
    }

    fn due_polls(&self, now: Instant) -> Vec<(u64, u32)> {
        self.entries
            .iter()
            .filter(|entry| entry.next_poll <= now)
            .map(|entry| (entry.seq, entry.id))
            .collect()
    }

    fn apply_poll(&mut self, now: Instant, checked: &[(u64, bool)]) -> StepOutcome<E, S> {
        let mut dropped_extends = Vec::new();
        let mut dropped_serials = Vec::new();
        let mut stuck_warnings = Vec::new();
        let mut kept = Vec::with_capacity(self.entries.len());

        for mut entry in self.entries.drain(..) {
            match checked
                .iter()
                .find(|&&(seq, _)| seq == entry.seq)
                .map(|&(_, online)| online)
            {
                Some(false) => {
                    if let Some(extend) = entry.extend.take() {
                        dropped_extends.push(extend);
                    }
                    if let Some(serial) = entry.serial.take() {
                        dropped_serials.push(serial);
                    }
                    continue;
                }
                Some(true) => {
                    entry.next_poll = now + entry.poll_interval;
                    entry.poll_interval = (entry.poll_interval * 2).min(self.timing.max_poll);
                }
                None => {}
            }

            let elapsed = now.saturating_duration_since(entry.started);
            if elapsed >= self.timing.extend_timeout
                && let Some(extend) = entry.extend.take()
            {
                dropped_extends.push(extend);
            }
            if entry.extend.is_none() && entry.serial.is_none() {
                continue;
            }
            if !entry.warned && elapsed >= self.timing.stuck_warn_after {
                entry.warned = true;
                stuck_warnings.push((entry.id, elapsed));
            }
            kept.push(entry);
        }

        self.entries = kept;
        StepOutcome {
            dropped_extends,
            dropped_serials,
            stuck_warnings,
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.entries
            .iter()
            .map(|entry| entry.next_deadline(self.timing))
            .min()
    }
}

struct State<E, S> {
    queue: RetireQueue<E, S>,
    worker_running: bool,
}

struct Tracker<E, S> {
    state: Mutex<State<E, S>>,
    wake: Condvar,
}

impl<E, S> Tracker<E, S> {
    const fn new(timing: Timing) -> Self {
        Self {
            state: Mutex::new(State {
                queue: RetireQueue::new(timing),
                worker_running: false,
            }),
            wake: Condvar::new(),
        }
    }

    fn push(&self, id: u32, started: Instant, extend: Option<E>, serial: Option<S>) -> bool {
        let mut state = self.state.lock();
        if !state.queue.push(id, started, extend, serial) {
            return false;
        }
        if state.worker_running {
            self.wake.notify_one();
            false
        } else {
            state.worker_running = true;
            true
        }
    }

    fn clear_worker_running_and_release_extends(&self) -> Vec<E> {
        let mut state = self.state.lock();
        state.worker_running = false;
        let mut extends = Vec::new();
        state.queue.entries.retain_mut(|entry| {
            if let Some(extend) = entry.extend.take() {
                extends.push(extend);
            }
            entry.serial.is_some()
        });
        extends
    }
}

struct RunningGuard<'a, E, S> {
    tracker: &'a Tracker<E, S>,
    active: bool,
}

impl<E, S> Drop for RunningGuard<'_, E, S> {
    fn drop(&mut self) {
        if self.active {
            drop(self.tracker.clear_worker_running_and_release_extends());
        }
    }
}

fn run_worker<E, S, C, O, W>(
    tracker: &Tracker<E, S>,
    mut clock: C,
    mut is_online: O,
    mut on_stuck: W,
) where
    C: FnMut() -> Instant,
    O: FnMut(&[u32]) -> Vec<bool>,
    W: FnMut(u32, Duration),
{
    let mut guard = RunningGuard {
        tracker,
        active: true,
    };
    loop {
        let now = clock();
        let due = {
            let mut state = tracker.state.lock();
            if state.queue.is_empty() {
                state.worker_running = false;
                guard.active = false;
                return;
            }
            state.queue.due_polls(now)
        };

        let checked: Vec<(u64, bool)> = if due.is_empty() {
            Vec::new()
        } else {
            let ids: Vec<u32> = due.iter().map(|&(_, id)| id).collect();
            let statuses = is_online(&ids);
            due.iter()
                .zip(statuses)
                .map(|(&(seq, _), online)| (seq, online))
                .collect()
        };

        let now_after = clock();
        let StepOutcome {
            dropped_extends,
            dropped_serials,
            stuck_warnings,
        } = tracker.state.lock().queue.apply_poll(now_after, &checked);

        for (id, elapsed) in stuck_warnings {
            on_stuck(id, elapsed);
        }
        drop(dropped_extends);
        drop(dropped_serials);

        let mut state = tracker.state.lock();
        let Some(deadline) = state.queue.next_deadline() else {
            state.worker_running = false;
            guard.active = false;
            return;
        };
        let wait = deadline.saturating_duration_since(clock());
        if !wait.is_zero() {
            tracker.wake.wait_for(&mut state, wait);
        }
    }
}

fn online_or_assume_still_online(ids: &[u32], online: Option<&[u32]>) -> Vec<bool> {
    match online {
        Some(online) => ids.iter().map(|id| online.contains(id)).collect(),
        None => vec![true; ids.len()],
    }
}

fn check_online_batch(ids: &[u32]) -> Vec<bool> {
    let online = cg::try_online();
    online_or_assume_still_online(ids, online.as_deref())
}

fn warn_stuck(id: u32, elapsed: Duration) {
    tracing::warn!(
        "display {id} still online {} s after release; keeping serial reserved",
        elapsed.as_secs()
    );
}

static TRACKER: Tracker<Extending, Serial> = Tracker::new(DEFAULT_TIMING);

pub(super) fn enqueue(id: u32, extend: Option<Extending>, serial: Option<Serial>) {
    if !TRACKER.push(id, Instant::now(), extend, serial) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("display-retire".into())
        .spawn(|| {
            run_worker(&TRACKER, Instant::now, check_online_batch, warn_stuck);
        });
    if let Err(error) = spawned {
        drop(TRACKER.clear_worker_running_and_release_extends());
        tracing::warn!("display-retire: could not spawn worker thread: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct DropFlag(Arc<AtomicBool>);

    impl DropFlag {
        fn pair() -> (Self, Arc<AtomicBool>) {
            let dropped = Arc::new(AtomicBool::new(false));
            (Self(Arc::clone(&dropped)), dropped)
        }
    }

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn step_queue(
        queue: &mut RetireQueue<DropFlag, DropFlag>,
        now: Instant,
        mut is_online: impl FnMut(u32) -> bool,
    ) -> (Vec<(u32, Duration)>, Option<Instant>) {
        let due = queue.due_polls(now);
        let checked: Vec<(u64, bool)> = due.iter().map(|&(seq, id)| (seq, is_online(id))).collect();
        let outcome = queue.apply_poll(now, &checked);
        drop(outcome.dropped_extends);
        drop(outcome.dropped_serials);
        (outcome.stuck_warnings, queue.next_deadline())
    }

    #[test]
    fn normal_removal_drops_both_extend_and_serial() {
        let t0 = Instant::now();
        let mut queue = RetireQueue::new(DEFAULT_TIMING);
        let (extend, extend_dropped) = DropFlag::pair();
        let (serial, serial_dropped) = DropFlag::pair();
        assert!(queue.push(10, t0, Some(extend), Some(serial)));

        let (warns, next) = step_queue(&mut queue, t0, |_| true);
        assert!(warns.is_empty());
        assert_eq!(next, Some(t0 + INITIAL_POLL));
        assert!(!extend_dropped.load(Ordering::SeqCst));
        assert!(!serial_dropped.load(Ordering::SeqCst));

        let (warns, next) = step_queue(&mut queue, t0 + INITIAL_POLL, |_| false);
        assert!(warns.is_empty());
        assert_eq!(next, None);
        assert!(queue.is_empty());
        assert!(extend_dropped.load(Ordering::SeqCst));
        assert!(serial_dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn slow_removal_drops_extend_at_timeout_while_holding_serial() {
        let t0 = Instant::now();
        let mut queue = RetireQueue::new(DEFAULT_TIMING);
        let (extend, extend_dropped) = DropFlag::pair();
        let (serial, serial_dropped) = DropFlag::pair();
        assert!(queue.push(11, t0, Some(extend), Some(serial)));

        let mut now = t0;
        loop {
            let (warns, next) = step_queue(&mut queue, now, |_| true);
            assert!(warns.is_empty());
            if now.saturating_duration_since(t0) >= EXTEND_TIMEOUT {
                break;
            }
            assert!(!extend_dropped.load(Ordering::SeqCst));
            assert!(!serial_dropped.load(Ordering::SeqCst));
            now = next.expect("still retiring");
        }

        assert_eq!(now.saturating_duration_since(t0), EXTEND_TIMEOUT);
        assert!(extend_dropped.load(Ordering::SeqCst));
        assert!(!serial_dropped.load(Ordering::SeqCst));

        let next = queue.next_deadline().expect("still holding serial");
        let (warns, after) = step_queue(&mut queue, next, |_| false);
        assert!(warns.is_empty());
        assert_eq!(after, None);
        assert!(serial_dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn stuck_display_warns_once_and_backs_off_to_max_poll() {
        let t0 = Instant::now();
        let mut queue = RetireQueue::new(DEFAULT_TIMING);
        let (extend, extend_dropped) = DropFlag::pair();
        let (serial, serial_dropped) = DropFlag::pair();
        assert!(queue.push(12, t0, Some(extend), Some(serial)));

        let mut now = t0;
        let mut warns = Vec::new();
        let mut max_gap = Duration::ZERO;
        while now.saturating_duration_since(t0) <= Duration::from_secs(180) {
            let (step_warns, next) = step_queue(&mut queue, now, |_| true);
            warns.extend(step_warns);
            let next = next.expect("stuck display stays tracked");
            let gap = next.saturating_duration_since(now);
            max_gap = max_gap.max(gap);
            assert!(gap <= MAX_POLL, "poll gap {gap:?} exceeded {MAX_POLL:?}");
            now = next;
        }

        assert!(extend_dropped.load(Ordering::SeqCst));
        assert!(
            !serial_dropped.load(Ordering::SeqCst),
            "serial must stay reserved while online"
        );
        assert_eq!(warns.len(), 1, "stuck warning must fire exactly once");
        assert_eq!(warns[0].0, 12);
        assert!(warns[0].1 >= STUCK_WARN_AFTER);
        assert_eq!(max_gap, MAX_POLL);
    }

    #[test]
    fn extend_only_entry_retires_at_extend_timeout_without_warning() {
        let t0 = Instant::now();
        let mut queue = RetireQueue::new(DEFAULT_TIMING);
        let (extend, extend_dropped) = DropFlag::pair();
        assert!(queue.push(13, t0, Some(extend), None));

        let (_, _) = step_queue(&mut queue, t0, |_| true);
        let (warns, next) = step_queue(&mut queue, t0 + EXTEND_TIMEOUT, |_| true);
        assert!(warns.is_empty());
        assert_eq!(next, None);
        assert!(queue.is_empty());
        assert!(extend_dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn fresh_display_retires_promptly_while_stuck_displays_stay_backed_off() {
        let t0 = Instant::now();
        let mut queue = RetireQueue::new(DEFAULT_TIMING);
        let mut stuck_serials = Vec::new();
        for id in 1u32..=20 {
            let (e, _) = DropFlag::pair();
            let (s, sf) = DropFlag::pair();
            stuck_serials.push(sf);
            assert!(queue.push(id, t0, Some(e), Some(s)));
        }

        let mut last_polled = t0;
        let mut now = t0;
        let mut warn_count = 0usize;
        while now.saturating_duration_since(t0) <= Duration::from_secs(90) {
            let (warns, next) = step_queue(&mut queue, now, |_| true);
            warn_count += warns.len();
            last_polled = now;
            now = next.expect("stuck displays stay tracked");
        }
        assert_eq!(warn_count, 20);
        assert_eq!(now.saturating_duration_since(last_polled), MAX_POLL);
        assert!(stuck_serials.iter().all(|f| !f.load(Ordering::SeqCst)));

        let t_fresh = last_polled + Duration::from_secs(1);
        let (fresh_e, fresh_ef) = DropFlag::pair();
        let (fresh_s, fresh_sf) = DropFlag::pair();
        assert!(queue.push(99, t_fresh, Some(fresh_e), Some(fresh_s)));
        assert_eq!(queue.next_deadline(), Some(t_fresh));

        let (warns, next) = step_queue(&mut queue, t_fresh, |_| true);
        assert!(warns.is_empty());
        assert_eq!(next, Some(t_fresh + INITIAL_POLL));

        let (warns, next_after) = step_queue(&mut queue, t_fresh + INITIAL_POLL, |id| id != 99);
        assert!(warns.is_empty());
        assert_eq!(next_after, Some(now));
        assert!(fresh_ef.load(Ordering::SeqCst));
        assert!(fresh_sf.load(Ordering::SeqCst));
        assert!(stuck_serials.iter().all(|f| !f.load(Ordering::SeqCst)));
    }

    #[test]
    fn multiple_stuck_displays_share_one_worker_thread_and_respawn_after_drain() {
        let timing = Timing {
            initial_poll: Duration::from_millis(2),
            max_poll: Duration::from_millis(10),
            extend_timeout: Duration::from_millis(8),
            stuck_warn_after: Duration::from_millis(20),
        };
        let tracker = Arc::new(Tracker::<DropFlag, DropFlag>::new(timing));
        let online = Arc::new(Mutex::new((1u32..=20).collect::<HashSet<u32>>()));
        let spawn_count = Arc::new(AtomicUsize::new(0));
        let warn_ids = Arc::new(Mutex::new(Vec::<u32>::new()));

        let spawn_if_needed = |id: u32, extend: DropFlag, serial: DropFlag| {
            if tracker.push(id, Instant::now(), Some(extend), Some(serial)) {
                spawn_count.fetch_add(1, Ordering::SeqCst);
                let tracker = Arc::clone(&tracker);
                let online = Arc::clone(&online);
                let warn_ids = Arc::clone(&warn_ids);
                std::thread::spawn(move || {
                    run_worker(
                        &tracker,
                        Instant::now,
                        |ids| {
                            let set = online.lock();
                            ids.iter().map(|id| set.contains(id)).collect()
                        },
                        |stuck_id, _| {
                            warn_ids.lock().push(stuck_id);
                        },
                    );
                });
            }
        };

        let mut extend_flags = Vec::new();
        let mut serial_flags = Vec::new();
        for id in 1u32..=20 {
            let (e, ef) = DropFlag::pair();
            let (s, sf) = DropFlag::pair();
            extend_flags.push(ef);
            serial_flags.push(sf);
            spawn_if_needed(id, e, s);
        }

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if warn_ids.lock().len() == 20 && extend_flags.iter().all(|f| f.load(Ordering::SeqCst))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        assert_eq!(spawn_count.load(Ordering::SeqCst), 1);
        assert_eq!(warn_ids.lock().len(), 20);
        assert!(extend_flags.iter().all(|f| f.load(Ordering::SeqCst)));
        assert!(serial_flags.iter().all(|f| !f.load(Ordering::SeqCst)));

        online.lock().clear();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let exited = !tracker.state.lock().worker_running;
            if exited && serial_flags.iter().all(|f| f.load(Ordering::SeqCst)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(serial_flags.iter().all(|f| f.load(Ordering::SeqCst)));
        assert!(!tracker.state.lock().worker_running);

        let (e, ef) = DropFlag::pair();
        let (s, sf) = DropFlag::pair();
        spawn_if_needed(21, e, s);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !tracker.state.lock().worker_running
                && ef.load(Ordering::SeqCst)
                && sf.load(Ordering::SeqCst)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(spawn_count.load(Ordering::SeqCst), 2);
        assert!(ef.load(Ordering::SeqCst));
        assert!(sf.load(Ordering::SeqCst));
        assert!(!tracker.state.lock().worker_running);
    }

    #[test]
    fn failed_online_enumeration_keeps_serial_reserved_and_spawn_failure_releases_extend() {
        assert_eq!(
            online_or_assume_still_online(&[10, 20], None),
            vec![true, true]
        );
        assert_eq!(
            online_or_assume_still_online(&[10, 20], Some(&[20])),
            vec![false, true]
        );

        let tracker: Tracker<DropFlag, DropFlag> = Tracker::new(DEFAULT_TIMING);
        let (e1, ef1) = DropFlag::pair();
        let (s1, sf1) = DropFlag::pair();
        assert!(tracker.push(1, Instant::now(), Some(e1), Some(s1)));
        let (e2, ef2) = DropFlag::pair();
        assert!(!tracker.push(2, Instant::now(), Some(e2), None));

        let released = tracker.clear_worker_running_and_release_extends();
        drop(released);
        assert!(ef1.load(Ordering::SeqCst));
        assert!(ef2.load(Ordering::SeqCst));
        assert!(!sf1.load(Ordering::SeqCst));
        assert_eq!(tracker.state.lock().queue.entries.len(), 1);
    }
}
