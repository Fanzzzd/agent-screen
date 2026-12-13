//! A record of every virtual display Agent Screen adds, keeps, reuses and
//! removes, in `~/Library/Logs/Agent Screen/displays.log` (`displays-NAME.log`
//! for a test instance). Each of these is a display reconfiguration every
//! app on the Mac handles, and while a virtual display is connected each one
//! leaves ColorSync answering more requests for minutes. The file survives
//! restarts, so a slow or frozen Mac can be checked against it.

use crate::model::{DisplayId, EndReason};
use agent_screen_model::ended::{self, Ending};
use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// The file moves to `.old` past this size.
const LIMIT: u64 = 1 << 20;

/// The log target whose lines go to this file too, in every build. The app
/// logs only warnings otherwise in a release build, which dropped the
/// reason a display ended (#326). Keep it to one line per event.
pub(crate) const TARGET: &str = "AgentScreen::displays";

/// How many ends `get_diagnostics` lists.
pub(crate) const DIAGNOSED_ENDS: usize = 8;

/// The last ends, oldest first, for `get_diagnostics`, with session tags
/// in place of the keys. Every end counts, also a spare's under its old id.
/// Read off the main thread, as diagnostics must answer while the app
/// hangs.
static ENDS: Mutex<VecDeque<Ending>> = Mutex::new(VecDeque::new());

fn path() -> Option<PathBuf> {
    // Unit tests never write the user's log: the orphan sweep's test once
    // left 32 fake "ended orphaned MCP process" lines in it.
    if cfg!(test) {
        return Some(
            std::env::temp_dir()
                .join(format!("agent-screen-tests-{}", std::process::id()))
                .join("displays.log"),
        );
    }
    let home = std::env::var_os("HOME")?;
    let name = match agent_screen_mcp::endpoint::instance() {
        Some(instance) => format!("displays-{instance}.log"),
        None => "displays.log".into(),
    };
    Some(
        PathBuf::from(home)
            .join("Library/Logs/Agent Screen")
            .join(name),
    )
}

/// One line: local time, the event, the display, its unit number, size and
/// position, and `detail`.
pub(crate) fn note(event: &str, id: DisplayId, detail: &str) {
    let bounds = crate::mac::cg::display_bounds(id);
    let line = format!(
        "{} {event} display={id} unit={} at={},{} size={}x{} {detail}\n",
        now(),
        crate::mac::cg::unit_number(id),
        bounds.x,
        bounds.y,
        bounds.width,
        bounds.height,
    );
    append(&line);
}

/// Display `id` ended: one line, in this file and the app's log, with the
/// reason and the owner's session tag (#326).
pub(crate) fn ended(
    id: DisplayId,
    kind: crate::model::DisplayKind,
    reason: EndReason,
    session_key: Option<&str>,
) {
    log::info!(target: TARGET, "ended display={id} kind={} {}", kind.as_str(), ended::log_detail(reason, session_key));
    let mut ends = ENDS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if ends.len() >= DIAGNOSED_ENDS {
        ends.pop_front();
    }
    ends.push_back(Ending {
        id,
        kind,
        reason,
        session_key: Some(ended::session_tag(session_key)),
    });
}

/// The last ends, newest first: display ids, reasons and session tags only.
pub(crate) fn recent_ends() -> serde_json::Value {
    let ends = ENDS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ends.iter()
        .rev()
        .map(|e| {
            serde_json::json!({
                "display": e.id,
                "displayKind": e.kind.as_str(),
                "reason": e.reason.tag(),
                "session": e.session_key,
            })
        })
        .collect()
}

/// The last `max` lines about any of `displays`, oldest first, for a bug
/// report, which redacts them (ADR 0024).
pub(crate) fn lines_about(displays: &[DisplayId], max: usize) -> Vec<String> {
    if displays.is_empty() {
        return Vec::new();
    }
    flush();
    // The last 256 KB: the log grows for as long as the app runs.
    let Some(text) = path().and_then(|p| tail(&p, 256 * 1024)) else {
        return Vec::new();
    };
    let marks: Vec<String> = displays.iter().map(|id| format!("display={id} ")).collect();
    let mut lines: Vec<String> = text
        .lines()
        .rev()
        .filter(|line| marks.iter().any(|m| line.contains(m.as_str())))
        .take(max)
        .map(String::from)
        .collect();
    lines.reverse();
    lines
}

/// The last `max` bytes of a file, from the first whole line in them.
fn tail(path: &std::path::Path, max: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(max);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    #[expect(
        clippy::verbose_file_reads,
        reason = "seeks to a tail offset before reading the remainder of the log"
    )]
    file.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Some(match (start > 0, text.split_once('\n')) {
        (true, Some((_, rest))) => rest.to_string(),
        _ => text,
    })
}

/// The folder the log lives in.
pub(crate) fn folder() -> Option<PathBuf> {
    path()?.parent().map(PathBuf::from)
}

/// The time as log lines show it.
pub(crate) fn stamp() -> String {
    now()
}

/// One line that isn't about one display: local time and `text`.
pub(crate) fn line(text: &str) {
    append(&format!("{} {text}\n", now()));
}

/// Like [`line`], for lifecycle events that must not be dropped even if the
/// log queue is saturated (`ended`, `app quit`, `panic`).
pub(crate) fn critical_line(text: &str) {
    append_critical(&format!("{} {text}\n", now()));
}

/// Like [`note`], guaranteed not to be dropped if the queue is saturated.
pub(crate) fn critical_note(event: &str, id: DisplayId, detail: &str) {
    let bounds = crate::mac::cg::display_bounds(id);
    let line = format!(
        "{} {event} display={id} unit={} at={},{} size={}x{} {detail}\n",
        now(),
        crate::mac::cg::unit_number(id),
        bounds.x,
        bounds.y,
        bounds.width,
        bounds.height,
    );
    append_critical(&line);
}

/// Normal lines waiting for the writer thread. Past this, non-critical lines
/// are dropped and counted so a main-thread caller never waits on the disk;
/// critical lifecycle lines (`ended`, `app quit`, `panic`) still enqueue.
const QUEUE: usize = 4096;

/// Maximum lines written in one batch so continuous producers cannot starve
/// disk writes or overshoot rotation bounds indefinitely.
const MAX_BATCH: usize = 512;

/// How long `flush` waits for the writer, so a stuck disk can't hang quit.
const FLUSH_WAIT: Duration = Duration::from_secs(2);

thread_local! {
    static IN_WRITER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static IN_WRITER_FAILED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct QueueState {
    pending: VecDeque<String>,
    dropped: usize,
    next_seq: u64,
    processed_seq: u64,
    /// Earliest sequence number whose write failed, so each flush barrier
    /// succeeds iff `processed_seq >= target` and no sequence `<= target`
    /// ever failed.
    first_failed_seq: Option<u64>,
    alive: bool,
    shutdown: bool,
}

impl QueueState {
    fn barrier_ok(&self, target: u64) -> bool {
        self.processed_seq >= target && self.first_failed_seq.is_none_or(|f| f > target)
    }
}

/// Appends lines to one file on its own thread, in the order they arrive.
struct Writer {
    state: Arc<(Mutex<QueueState>, Condvar, Condvar)>,
    /// Serializes direct fallback writes when the writer thread is not alive
    /// so sequence numbers complete strictly in order.
    fallback_lock: Mutex<()>,
    path: PathBuf,
}

impl Drop for Writer {
    fn drop(&mut self) {
        let (lock, work_cv, _) = &*self.state;
        let mut s = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.shutdown = true;
        work_cv.notify_one();
    }
}

impl Writer {
    fn new(path: PathBuf) -> Self {
        let state = Arc::new((
            Mutex::new(QueueState {
                pending: VecDeque::new(),
                dropped: 0,
                next_seq: 0,
                processed_seq: 0,
                first_failed_seq: None,
                alive: true,
                shutdown: false,
            }),
            Condvar::new(),
            Condvar::new(),
        ));
        let thread_state = state.clone();
        let thread_path = path.clone();
        let spawned = std::thread::Builder::new()
            .name("displays-log".into())
            .spawn(move || {
                IN_WRITER.with(|f| f.set(true));
                run(&thread_state, &thread_path);
            });
        if spawned.is_err() {
            let mut s = state
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            s.alive = false;
        }
        Self {
            state,
            fallback_lock: Mutex::new(()),
            path,
        }
    }

    fn append(&self, line: String) {
        self.enqueue(line, false);
    }

    fn append_critical(&self, line: String) {
        self.enqueue(line, true);
    }

    fn enqueue(&self, line: String, critical: bool) {
        if IN_WRITER.with(std::cell::Cell::get) {
            if !write_lines(&self.path, &[line]) {
                IN_WRITER_FAILED.with(|f| f.set(true));
            }
            return;
        }
        let (lock, work_cv, _) = &*self.state;
        let alive = {
            let mut s = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if s.alive {
                if !critical && s.pending.len() >= QUEUE {
                    s.dropped += 1;
                    return;
                }
                s.pending.push_back(line);
                s.next_seq += 1;
                work_cv.notify_one();
                return;
            }
            false
        };
        debug_assert!(!alive);
        let _fallback = self
            .fallback_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let seq = {
            let mut s = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let seq = s.next_seq + 1;
            s.next_seq = seq;
            seq
        };
        let ok = write_lines(&self.path, &[line]);
        let mut s = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.processed_seq = seq;
        if !ok {
            s.first_failed_seq = Some(s.first_failed_seq.map_or(seq, |f| f.min(seq)));
        }
    }

    /// Waits (at most `FLUSH_WAIT`) until every line queued before the call is
    /// written to the file. Returns `true` only when all lines up to the
    /// barrier were written without I/O error; an empty flush returns `true`
    /// immediately without touching or rotating the file.
    fn flush(&self) -> bool {
        if IN_WRITER.with(std::cell::Cell::get) {
            return !IN_WRITER_FAILED.with(|f| f.replace(false));
        }
        let (lock, work_cv, done_cv) = &*self.state;
        let deadline = Instant::now() + FLUSH_WAIT;
        let mut s = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target = s.next_seq;
        if target == 0 {
            return true;
        }
        if s.processed_seq >= target {
            return s.barrier_ok(target);
        }
        if !s.alive {
            return false;
        }
        work_cv.notify_one();
        while s.alive && s.processed_seq < target {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (guard, timeout) = done_cv
                .wait_timeout(s, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            s = guard;
            if timeout.timed_out() && s.processed_seq < target {
                return false;
            }
        }
        s.barrier_ok(target)
    }
}

struct AliveGuard(Arc<(Mutex<QueueState>, Condvar, Condvar)>);

impl Drop for AliveGuard {
    fn drop(&mut self) {
        let (lock, _, done_cv) = &*self.0;
        let mut s = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.alive = false;
        if s.processed_seq < s.next_seq {
            let abandoned = s.processed_seq + 1;
            s.first_failed_seq = Some(s.first_failed_seq.map_or(abandoned, |f| f.min(abandoned)));
        }
        done_cv.notify_all();
    }
}

fn run(state: &Arc<(Mutex<QueueState>, Condvar, Condvar)>, path: &std::path::Path) {
    let _guard = AliveGuard(state.clone());
    let (lock, work_cv, done_cv) = &**state;
    loop {
        let (mut batch, batch_start_seq, batch_end_seq, lost) = {
            let mut s = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while s.pending.is_empty() && s.dropped == 0 {
                if s.shutdown {
                    return;
                }
                s = work_cv
                    .wait(s)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            let mut batch = Vec::with_capacity(s.pending.len().min(MAX_BATCH));
            while batch.len() < MAX_BATCH {
                let Some(line) = s.pending.pop_front() else {
                    break;
                };
                batch.push(line);
            }
            let batch_start_seq = s.processed_seq + 1;
            let batch_end_seq = s.processed_seq + batch.len() as u64;
            let lost = std::mem::take(&mut s.dropped);
            (batch, batch_start_seq, batch_end_seq, lost)
        };
        if lost > 0 {
            batch.push(format!("{} log queue full, dropped {lost} lines\n", now()));
        }
        let ok = write_lines(path, &batch);
        let mut s = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.processed_seq = batch_end_seq;
        if !ok {
            s.first_failed_seq.get_or_insert(batch_start_seq);
        }
        done_cv.notify_all();
    }
}

fn write_lines(path: &std::path::Path, lines: &[String]) -> bool {
    if lines.is_empty() {
        return true;
    }
    if let Some(dir) = path.parent()
        && std::fs::create_dir_all(dir).is_err()
    {
        return false;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > LIMIT) {
        std::fs::rename(path, path.with_extension("old")).ok();
    }
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return false;
    };
    for line in lines {
        if file.write_all(line.as_bytes()).is_err() {
            return false;
        }
    }
    file.flush().is_ok()
}

static WRITER: LazyLock<Option<Writer>> = LazyLock::new(|| path().map(Writer::new));

/// Queues `line` for the writer thread. The time is already in it.
fn append(line: &str) {
    if let Some(writer) = &*WRITER {
        writer.append(line.to_string());
    }
}

fn append_critical(line: &str) {
    if let Some(writer) = &*WRITER {
        writer.append_critical(line.to_string());
    }
}

/// Waits (at most 2 s) until every line logged so far is in the file. Call
/// it before the process ends and before reading the file. Returns `true`
/// when all queued lines were written without I/O error.
pub(crate) fn flush() -> bool {
    WRITER.as_ref().is_none_or(Writer::flush)
}

/// Local date and time to the millisecond, as the unified log shows it.
pub(crate) fn now() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = libc::time_t::try_from(now.as_secs()).unwrap_or(libc::time_t::MAX);
    // SAFETY: `libc::tm` is plain integers (and a pointer), valid when zeroed.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers come from live locals of the right types, and
    // localtime_r writes only through `tm`.
    unsafe { libc::localtime_r(&raw const seconds, &raw mut tm) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        now.subsec_millis()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-screen-lifecycle-{}-{name}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        dir.join("displays.log")
    }

    #[test]
    fn flush_waits_for_ordered_lines() {
        let path = temp("ordered");
        let writer = Writer::new(path.clone());
        for i in 0..500 {
            writer.append(format!("line {i}\n"));
        }
        assert!(writer.flush());
        let text = std::fs::read_to_string(&path).unwrap();
        let mut want = String::new();
        for i in 0..500 {
            writeln!(want, "line {i}").ok();
        }
        assert_eq!(text, want);
    }

    #[test]
    fn rotates_past_the_limit() {
        let path = temp("rotate");
        let writer = Writer::new(path.clone());
        writer
            .append("x".repeat(usize::try_from(LIMIT).expect("the limit fits memory") + 1) + "\n");
        assert!(writer.flush());
        // An empty flush must NOT rotate the file before a reader inspects it.
        assert!(writer.flush());
        assert!(
            std::fs::metadata(path.with_extension("old")).is_err(),
            "empty flush rotated active log"
        );
        writer.append("fresh\n".into());
        assert!(writer.flush());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "fresh\n");
        let old = std::fs::metadata(path.with_extension("old")).unwrap();
        assert!(old.len() > LIMIT);
    }

    #[test]
    fn critical_lines_are_not_dropped_under_queue_saturation() {
        let path = temp("critical");
        let writer = Writer::new(path.clone());
        // Fill pending directly past QUEUE while holding the lock so we
        // deterministically saturate without racing the writer thread.
        {
            let mut s = writer.state.0.lock().unwrap();
            for i in 0..QUEUE {
                s.pending.push_back(format!("fill {i}\n"));
                s.next_seq += 1;
            }
        }
        // Normal append drops while full; critical append still enqueues.
        writer.append("dropped-normal\n".into());
        writer.append_critical("panic: keep me\n".into());
        assert!(writer.flush());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("dropped-normal\n"));
        assert!(text.contains("panic: keep me\n"));
        assert!(text.contains("dropped 1 lines"));
    }

    #[test]
    fn flush_reports_false_when_log_cannot_be_opened() {
        let dir = std::env::temp_dir().join(format!(
            "agent-screen-lifecycle-{}-unwritable",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        // Passing a directory as the log file makes OpenOptions::open fail.
        let writer = Writer::new(dir.clone());
        writer.append("cannot write\n".into());
        assert!(!writer.flush());
        // Even if the path later becomes writable and a second batch succeeds,
        // flush still reports false because an earlier queued write failed.
        std::fs::remove_dir_all(&dir).ok();
        writer.append("later succeeds\n".into());
        assert!(!writer.flush());
        assert_eq!(std::fs::read_to_string(&dir).unwrap(), "later succeeds\n");
    }

    #[test]
    fn barrier_ok_uses_earliest_failed_sequence() {
        let state = QueueState {
            pending: VecDeque::new(),
            dropped: 0,
            next_seq: 10,
            processed_seq: 10,
            first_failed_seq: Some(6),
            alive: true,
            shutdown: false,
        };
        assert!(state.barrier_ok(5), "batch 1 succeeded before seq 6 failed");
        assert!(!state.barrier_ok(6), "batch 2 failed at seq 6");
        assert!(!state.barrier_ok(10), "later flush sees earlier failure");
    }

    #[test]
    fn writer_thread_direct_write_failure_surfaces_in_flush() {
        let dir = std::env::temp_dir().join(format!(
            "agent-screen-lifecycle-{}-in-writer-fail",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let writer = Writer::new(dir);
        IN_WRITER.with(|f| f.set(true));
        IN_WRITER_FAILED.with(|f| f.set(false));
        writer.append_critical("panic on writer thread\n".into());
        let ok = writer.flush();
        IN_WRITER.with(|f| f.set(false));
        assert!(!ok);
    }

    #[test]
    fn concurrent_appends_all_arrive() {
        let path = temp("threads");
        let writer = Arc::new(Writer::new(path.clone()));
        let handles: Vec<_> = (0..4)
            .map(|t| {
                let w = writer.clone();
                std::thread::spawn(move || {
                    for i in 0..200 {
                        w.append(format!("t{t} {i}\n"));
                    }
                    w.flush();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        writer.flush();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 800);
        for t in 0..4 {
            let seen: Vec<usize> = text
                .lines()
                .filter_map(|l| l.strip_prefix(&format!("t{t} ")))
                .map(|n| n.parse().unwrap())
                .collect();
            assert_eq!(seen, (0..200).collect::<Vec<_>>());
        }
    }
}
