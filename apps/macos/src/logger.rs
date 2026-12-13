use crate::{lifecycle, mac};
use std::collections::VecDeque;
use std::io::{BufWriter, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Upper bound on queued log lines so a permanently stalled stderr pipe cannot
/// grow process memory without limit.
const MAX_QUEUED_LINES: usize = 4096;
const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

struct QueueState {
    lines: VecDeque<String>,
    dropped: u64,
    enqueued_seq: u64,
    flushed_seq: u64,
    closed: bool,
}

struct AsyncQueue {
    state: Mutex<QueueState>,
    has_work: Condvar,
    flushed: Condvar,
    max_lines: usize,
}

/// Non-blocking FIFO log writer backed by a single writer thread so stderr
/// backpressure never stalls the main UI thread. Bounds queued lines to
/// `MAX_QUEUED_LINES`, dropping the oldest entries while stderr is stalled and
/// emitting a warning line with the drop count once writes resume; `flush()`
/// drains every queued line, and `enter_direct_mode()` flushes before switching
/// panicking/exiting calls to direct writes.
struct AsyncWriter {
    queue: Arc<AsyncQueue>,
    direct: AtomicBool,
}

impl AsyncWriter {
    fn spawn<W: Write + Send + 'static>(sink: W) -> Self {
        Self::spawn_with_capacity(sink, MAX_QUEUED_LINES)
    }

    fn spawn_with_capacity<W: Write + Send + 'static>(sink: W, max_lines: usize) -> Self {
        let queue = Arc::new(AsyncQueue {
            state: Mutex::new(QueueState {
                lines: VecDeque::new(),
                dropped: 0,
                enqueued_seq: 0,
                flushed_seq: 0,
                closed: false,
            }),
            has_work: Condvar::new(),
            flushed: Condvar::new(),
            max_lines: max_lines.max(1),
        });
        let worker_queue = Arc::clone(&queue);
        if std::thread::Builder::new()
            .name("agent-screen-log".into())
            .spawn(move || Self::run(&worker_queue, sink))
            .is_err()
        {
            queue
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .closed = true;
        }
        Self {
            queue,
            direct: AtomicBool::new(false),
        }
    }

    fn run<W: Write>(queue: &AsyncQueue, sink: W) {
        let mut out = BufWriter::new(sink);
        let mut batch = Vec::new();
        loop {
            let (dropped, batch_end_seq) = {
                let mut state = queue
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                while state.lines.is_empty() && state.dropped == 0 && !state.closed {
                    state = queue
                        .has_work
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                if state.lines.is_empty() && state.dropped == 0 && state.closed {
                    break;
                }
                let dropped = std::mem::take(&mut state.dropped);
                batch.extend(state.lines.drain(..));
                let end_seq = state.enqueued_seq;
                (dropped, end_seq)
            };
            if dropped > 0 {
                writeln!(
                    out,
                    "Agent Screen WARN: dropped {dropped} log lines while stderr was stalled"
                )
                .ok();
            }
            for line in batch.drain(..) {
                out.write_all(line.as_bytes()).ok();
            }
            out.flush().ok();
            let mut state = queue
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if batch_end_seq > state.flushed_seq {
                state.flushed_seq = batch_end_seq;
            }
            queue.flushed.notify_all();
        }
        out.flush().ok();
    }

    fn write_line(&self, line: String) {
        if self.direct.load(Ordering::Acquire) {
            write_direct(&line);
            return;
        }
        let mut state = self
            .queue
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed {
            drop(state);
            write_direct(&line);
            return;
        }
        while state.lines.len() >= self.queue.max_lines {
            state.lines.pop_front();
            state.dropped = state.dropped.saturating_add(1);
        }
        state.lines.push_back(line);
        state.enqueued_seq = state.enqueued_seq.saturating_add(1);
        drop(state);
        self.queue.has_work.notify_one();
    }

    fn flush(&self) {
        let deadline = Instant::now() + FLUSH_TIMEOUT;
        let mut state = self
            .queue
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target = state.enqueued_seq;
        while state.flushed_seq < target && !state.closed {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            let (next, timed_out) = self
                .queue
                .flushed
                .wait_timeout(state, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state = next;
            if timed_out.timed_out() {
                break;
            }
        }
    }

    /// Flush every queued line and route any subsequent log lines (for example
    /// during panic cleanup) straight to stderr synchronously.
    fn enter_direct_mode(&self) {
        self.flush();
        self.direct.store(true, Ordering::Release);
        self.flush();
    }
}

impl Drop for AsyncWriter {
    fn drop(&mut self) {
        let mut state = self
            .queue
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.closed = true;
        self.queue.has_work.notify_all();
        self.queue.flushed.notify_all();
    }
}

static LOG_WRITER: OnceLock<AsyncWriter> = OnceLock::new();

/// A line written on the calling thread, during a panic or at exit. It also
/// goes to the debug file: the last lines before a crash are the ones a
/// debug log is for.
fn write_direct(line: &str) {
    let mut stderr = std::io::stderr().lock();
    stderr.write_all(line.as_bytes()).ok();
    stderr.flush().ok();
    if debug_switch()
        && let Some(path) = debug_file_path()
    {
        DebugFile::new(path).write_once(line.as_bytes());
    }
}

pub(super) fn enter_direct_mode() {
    if let Some(writer) = LOG_WRITER.get() {
        writer.enter_direct_mode();
    }
}

fn log_writer() -> &'static AsyncWriter {
    LOG_WRITER.get_or_init(|| {
        extern "C" fn flush_at_exit() {
            enter_direct_mode();
        }
        // SAFETY: `flush_at_exit` is a plain `extern "C"` function with no
        // arguments, and it stays valid for the life of the process.
        unsafe {
            libc::atexit(flush_at_exit);
        }
        let file = debug_switch()
            .then(debug_file_path)
            .flatten()
            .map(DebugFile::new);
        AsyncWriter::spawn(Tee {
            out: std::io::stderr(),
            file,
        })
    })
}

/// `AGENTSCREEN_LOG_DEBUG=1` turns a release build's debug lines on, with
/// the time on each line, and copies them to `app.log` beside
/// `displays.log`: an app opened from Finder or `open` has no stderr to
/// read. Read once at startup.
pub(crate) const DEBUG_SWITCH: &str = "AGENTSCREEN_LOG_DEBUG";

/// The debug log moves to `.old` past this size.
const DEBUG_FILE_LIMIT: u64 = 32 << 20;

pub(crate) fn debug_switch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(DEBUG_SWITCH).as_deref() == Ok("1"))
}

/// `~/Library/Logs/Agent Screen/app.log`, `app-NAME.log` for a test
/// instance.
pub(crate) fn debug_file_path() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    let name = match agent_screen_mcp::endpoint::instance() {
        Some(instance) => format!("app-{instance}.log"),
        None => "app.log".into(),
    };
    Some(
        std::path::PathBuf::from(home)
            .join("Library/Logs/Agent Screen")
            .join(name),
    )
}

/// An append-only file that moves to `.old` past `limit`, checked between
/// batches so a line never splits across the two.
struct DebugFile {
    path: std::path::PathBuf,
    limit: u64,
    file: Option<std::fs::File>,
}

impl DebugFile {
    fn new(path: std::path::PathBuf) -> Self {
        Self::with_limit(path, DEBUG_FILE_LIMIT)
    }

    fn with_limit(path: std::path::PathBuf, limit: u64) -> Self {
        Self {
            path,
            limit,
            file: None,
        }
    }

    fn open(&mut self) -> Option<&mut std::fs::File> {
        if self.file.is_none() {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir).ok();
            }
            self.file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .ok();
        }
        self.file.as_mut()
    }

    /// Writes `buf`, a batch, to the file the path names now: a log
    /// deleted, or moved and replaced, since the last batch gets a new
    /// file before this batch, not after it went to the old one.
    fn write(&mut self, buf: &[u8]) {
        if !self.names_open_file() {
            self.file = None;
        }
        if let Some(file) = self.open() {
            file.write_all(buf).ok();
        }
    }

    /// Whether the path still names the open file, true with none open.
    fn names_open_file(&self) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Some(file) = &self.file else { return true };
        match (file.metadata(), std::fs::metadata(&self.path)) {
            (Ok(open), Ok(named)) => open.dev() == named.dev() && open.ino() == named.ino(),
            _ => false,
        }
    }

    /// One write on the calling thread, as during a panic or after one,
    /// rotated as a batch is: an app that lives on after a panic off the
    /// main thread writes every line this way.
    fn write_once(mut self, buf: &[u8]) {
        self.write(buf);
        self.rotate_if_full();
    }

    /// Sizes the open file, not the path: a log deleted or moved while the
    /// app runs would otherwise grow without a limit. A missing path reopens
    /// on the next write.
    fn rotate_if_full(&mut self) {
        let Some(file) = &self.file else { return };
        if !self.path.exists() {
            self.file = None;
        } else if file.metadata().is_ok_and(|m| m.len() > self.limit) {
            self.file = None;
            std::fs::rename(&self.path, self.path.with_extension("old")).ok();
        }
    }
}

/// stderr, and the debug file when the switch is on.
struct Tee<W> {
    out: W,
    file: Option<DebugFile>,
}

impl<W: Write> Write for Tee<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Some(file) = &mut self.file {
            file.write(buf);
        }
        // A closed stderr must not stop the file.
        self.out.write_all(buf).ok();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush().ok();
        if let Some(file) = &mut self.file {
            if let Some(f) = file.file.as_mut() {
                f.flush().ok();
            }
            file.rotate_if_full();
        }
        Ok(())
    }
}

/// Warnings always, debug lines in debug builds or under
/// `AGENTSCREEN_LOG_DEBUG=1`, to stderr off the calling thread.
pub(super) struct Logger;

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        Self::allows(
            metadata.level(),
            metadata.target(),
            cfg!(debug_assertions) || debug_switch(),
            mac::click_diagnostics::enabled(),
        )
    }

    fn log(&self, record: &log::Record) {
        // AGENTSCREEN_LOG_ALL=1 adds the libraries' lines, GPUI's errors
        // among them.
        static ALL: OnceLock<bool> = OnceLock::new();
        let all = *ALL.get_or_init(|| std::env::var_os("AGENTSCREEN_LOG_ALL").is_some());
        if self.enabled(record.metadata()) && (all || record.target().starts_with("AgentScreen")) {
            let line = if debug_switch() {
                format!(
                    "{} Agent Screen {}: {}\n",
                    lifecycle::now(),
                    record.level(),
                    record.args()
                )
            } else {
                format!("Agent Screen {}: {}\n", record.level(), record.args())
            };
            log_writer().write_line(line);
            if record.target() == lifecycle::TARGET {
                lifecycle::critical_line(&record.args().to_string());
            }
        }
    }

    fn flush(&self) {
        if let Some(writer) = LOG_WRITER.get() {
            writer.flush();
        }
    }
}

impl Logger {
    fn allows(level: log::Level, target: &str, debug: bool, diagnostics: bool) -> bool {
        if target == mac::click_diagnostics::TARGET {
            return diagnostics && level <= log::Level::Info;
        }
        // displays.log's events, such as why a display ended, in every
        // build.
        if target == lifecycle::TARGET {
            return level <= log::Level::Info;
        }
        level
            <= if debug {
                log::Level::Debug
            } else {
                log::Level::Warn
            }
    }
}

#[cfg(test)]
mod logger_tests {
    use super::*;

    #[test]
    fn viewer_diagnostics_are_explicit_and_do_not_enable_other_release_logs() {
        use log::Level::{Debug, Info, Warn};
        let target = mac::click_diagnostics::TARGET;
        assert!(!Logger::allows(Info, target, false, false));
        assert!(!Logger::allows(Info, target, true, false));
        assert!(Logger::allows(Info, target, false, true));
        assert!(!Logger::allows(
            Debug,
            "AgentScreen::mac::input",
            false,
            true
        ));
        assert!(!Logger::allows(
            Info,
            "AgentScreen::mac::input",
            false,
            true
        ));
        assert!(Logger::allows(
            Warn,
            "AgentScreen::mac::input",
            false,
            false
        ));
    }

    #[test]
    fn display_events_log_in_release_builds_without_debug_lines() {
        use log::Level::{Debug, Info};
        let target = lifecycle::TARGET;
        assert!(target.starts_with("AgentScreen"));
        assert!(Logger::allows(Info, target, false, false));
        assert!(!Logger::allows(Debug, target, false, false));
        assert!(!Logger::allows(Info, "AgentScreen::core", false, false));
    }

    #[test]
    fn debug_file_copies_lines_and_rotates_between_batches() {
        let dir = std::env::temp_dir().join(format!(
            "agent-screen-logger-{}-debug-file",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        let path = dir.join("app.log");
        let mut tee = Tee {
            out: Vec::new(),
            file: Some(DebugFile::with_limit(path.clone(), 16)),
        };
        tee.write_all(b"first line here\n").unwrap();
        tee.write_all(b"second\n").unwrap();
        tee.flush().unwrap();
        tee.write_all(b"third\n").unwrap();
        tee.flush().unwrap();
        assert_eq!(tee.out, b"first line here\nsecond\nthird\n");
        let old = std::fs::read_to_string(path.with_extension("old")).unwrap();
        assert_eq!(old, "first line here\nsecond\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "third\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn debug_file_reopens_after_the_log_is_deleted() {
        let dir = std::env::temp_dir().join(format!(
            "agent-screen-logger-{}-deleted-file",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        let path = dir.join("app.log");
        let mut tee = Tee {
            out: Vec::new(),
            file: Some(DebugFile::with_limit(path.clone(), 1024)),
        };
        tee.write_all(b"before\n").unwrap();
        tee.flush().unwrap();
        std::fs::remove_file(&path).unwrap();
        tee.write_all(b"after\n").unwrap();
        tee.flush().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn debug_file_follows_a_log_moved_and_replaced() {
        let dir = std::env::temp_dir().join(format!(
            "agent-screen-logger-{}-replaced-file",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        let path = dir.join("app.log");
        let mut tee = Tee {
            out: Vec::new(),
            file: Some(DebugFile::with_limit(path.clone(), 1024)),
        };
        tee.write_all(b"before\n").unwrap();
        tee.flush().unwrap();
        let moved = dir.join("moved.log");
        std::fs::rename(&path, &moved).unwrap();
        std::fs::write(&path, b"").unwrap();
        tee.write_all(b"after\n").unwrap();
        tee.flush().unwrap();
        assert_eq!(std::fs::read_to_string(&moved).unwrap(), "before\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn direct_writes_rotate_the_debug_file() {
        let dir = std::env::temp_dir().join(format!(
            "agent-screen-logger-{}-direct-file",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        let path = dir.join("app.log");
        for line in ["first line here\n", "second\n", "third\n"] {
            DebugFile::with_limit(path.clone(), 16).write_once(line.as_bytes());
        }
        let old = std::fs::read_to_string(path.with_extension("old")).unwrap();
        assert_eq!(old, "first line here\nsecond\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "third\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn async_writer_preserves_order_and_drops_no_lines_across_threads() {
        use std::sync::{Arc, Mutex};

        struct SharedBuf(Arc<Mutex<Vec<u8>>>);
        impl Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let buf = Arc::new(Mutex::new(Vec::new()));
        let writer = Arc::new(AsyncWriter::spawn(SharedBuf(Arc::clone(&buf))));
        let mut handles = Vec::new();
        for tid in 0..4 {
            let writer = Arc::clone(&writer);
            handles.push(std::thread::spawn(move || {
                for seq in 0..500 {
                    writer.write_line(format!("t{tid}:{seq}\n"));
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        writer.flush();

        let text = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2000);
        let mut next = [0usize; 4];
        for line in lines {
            let (t, s) = line.split_once(':').unwrap();
            let tid: usize = t[1..].parse().unwrap();
            let seq: usize = s.parse().unwrap();
            assert_eq!(seq, next[tid], "reordered line for thread {tid}");
            next[tid] += 1;
        }
        assert_eq!(next, [500; 4]);
    }

    #[test]
    fn async_writer_does_not_block_caller_on_slow_sink_and_flushes_all() {
        use std::sync::{Arc, Mutex};
        use std::time::Instant;

        struct SlowSink {
            out: Arc<Mutex<Vec<u8>>>,
            delay: Duration,
        }
        impl Write for SlowSink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                std::thread::sleep(self.delay);
                self.out.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let out = Arc::new(Mutex::new(Vec::new()));
        let writer = AsyncWriter::spawn(SlowSink {
            out: Arc::clone(&out),
            delay: Duration::from_millis(20),
        });
        let start = Instant::now();
        for i in 0..10 {
            writer.write_line(format!("line-{i}\n"));
        }
        let enqueue_elapsed = start.elapsed();
        assert!(
            enqueue_elapsed < Duration::from_millis(50),
            "enqueue should not block on slow sink; took {enqueue_elapsed:?}"
        );
        writer.flush();
        let text = String::from_utf8(out.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 10);
        for (i, line) in lines.iter().enumerate() {
            assert_eq!(*line, format!("line-{i}"));
        }
    }

    #[test]
    fn async_writer_direct_mode_drains_queued_lines_before_switching() {
        use std::sync::{Arc, Mutex};

        struct SharedBuf(Arc<Mutex<Vec<u8>>>);
        impl Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let buf = Arc::new(Mutex::new(Vec::new()));
        let writer = AsyncWriter::spawn(SharedBuf(Arc::clone(&buf)));
        for i in 0..50 {
            writer.write_line(format!("queued-{i}\n"));
        }
        writer.enter_direct_mode();
        assert!(writer.direct.load(Ordering::Acquire));
        let text = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 50);
        for (i, line) in lines.iter().enumerate() {
            assert_eq!(*line, format!("queued-{i}"));
        }
    }

    #[test]
    fn async_writer_bounds_queue_dropping_oldest_and_logs_drop_count() {
        struct Gate {
            state: Mutex<(bool, bool)>,
            cv: Condvar,
        }
        struct StalledSink {
            gate: Arc<Gate>,
            out: Arc<Mutex<Vec<u8>>>,
        }
        impl Write for StalledSink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                let mut st = self.gate.state.lock().unwrap();
                if !st.0 {
                    st.0 = true;
                    self.gate.cv.notify_all();
                    while !st.1 {
                        st = self.gate.cv.wait(st).unwrap();
                    }
                }
                drop(st);
                self.out.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let gate = Arc::new(Gate {
            state: Mutex::new((false, false)),
            cv: Condvar::new(),
        });
        let out = Arc::new(Mutex::new(Vec::new()));
        let writer = AsyncWriter::spawn_with_capacity(
            StalledSink {
                gate: Arc::clone(&gate),
                out: Arc::clone(&out),
            },
            4,
        );

        // First line enters `StalledSink::write` and blocks the writer thread.
        writer.write_line("first\n".to_string());
        {
            let mut st = gate.state.lock().unwrap();
            while !st.0 {
                st = gate.cv.wait(st).unwrap();
            }
        }

        // Queue 10 lines while stalled with capacity 4: oldest 6 are dropped.
        for i in 0..10 {
            writer.write_line(format!("msg-{i}\n"));
        }

        // Unblock the sink and flush.
        {
            let mut st = gate.state.lock().unwrap();
            st.1 = true;
            gate.cv.notify_all();
        }
        writer.flush();

        let text = String::from_utf8(out.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines,
            vec![
                "first",
                "Agent Screen WARN: dropped 6 log lines while stderr was stalled",
                "msg-6",
                "msg-7",
                "msg-8",
                "msg-9",
            ]
        );
    }
}
