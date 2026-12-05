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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::time::{Duration, Instant};

/// The file moves to `.old` past this size.
const LIMIT: u64 = 1 << 20;

/// The log target whose lines go to this file too, in every build. The app
/// logs only warnings otherwise in a release build, which dropped the
/// reason a display ended (#326). Keep it to one line per event.
pub const TARGET: &str = "AgentScreen::displays";

/// How many ends `get_diagnostics` lists.
pub const DIAGNOSED_ENDS: usize = 8;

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
pub fn note(event: &str, id: DisplayId, detail: &str) {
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
pub fn ended(
    id: DisplayId,
    kind: crate::model::DisplayKind,
    reason: EndReason,
    session_key: Option<&str>,
) {
    log::info!(target: TARGET, "ended display={id} kind={} {}", kind.as_str(), ended::log_detail(reason, session_key));
    let mut ends = ENDS.lock().unwrap_or_else(|e| e.into_inner());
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
pub fn recent_ends() -> serde_json::Value {
    let ends = ENDS.lock().unwrap_or_else(|e| e.into_inner());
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
pub fn lines_about(displays: &[DisplayId], max: usize) -> Vec<String> {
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
    file.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Some(match (start > 0, text.split_once('\n')) {
        (true, Some((_, rest))) => rest.to_string(),
        _ => text,
    })
}

/// The folder the log lives in.
pub fn folder() -> Option<PathBuf> {
    path()?.parent().map(PathBuf::from)
}

/// The time as log lines show it.
pub fn stamp() -> String {
    now()
}

/// One line that isn't about one display: local time and `text`.
pub fn line(text: &str) {
    append(&format!("{} {text}\n", now()));
}

/// Lines waiting for the writer thread. Past this the newest are dropped
/// and counted: a main-thread caller never waits on the disk.
const QUEUE: usize = 4096;

/// How long `flush` waits for the writer, so a stuck disk can't hang quit.
const FLUSH_WAIT: Duration = Duration::from_secs(2);

enum Cmd {
    Line(String),
    Flush(mpsc::Sender<()>),
}

/// Appends lines to one file on its own thread, in the order they arrive.
struct Writer {
    tx: Option<mpsc::SyncSender<Cmd>>,
    path: PathBuf,
    dropped: Arc<AtomicUsize>,
}

impl Writer {
    fn new(path: PathBuf) -> Writer {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let dropped = Arc::new(AtomicUsize::new(0));
        let thread_path = path.clone();
        let thread_dropped = dropped.clone();
        let spawned = std::thread::Builder::new()
            .name("displays-log".into())
            .spawn(move || run(rx, thread_path, thread_dropped));
        Writer {
            tx: spawned.ok().map(|_| tx),
            path,
            dropped,
        }
    }

    fn append(&self, line: String) {
        match &self.tx {
            Some(tx) => {
                if tx.try_send(Cmd::Line(line)).is_err() {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
            None => write_lines(&self.path, std::iter::once(line.as_str())),
        }
    }

    /// Returns once every line queued before the call is in the file, or
    /// after `FLUSH_WAIT`.
    fn flush(&self) {
        let Some(tx) = &self.tx else { return };
        let deadline = Instant::now() + FLUSH_WAIT;
        let (ack, done) = mpsc::channel();
        let mut cmd = Cmd::Flush(ack);
        loop {
            match tx.try_send(cmd) {
                Ok(()) => break,
                Err(mpsc::TrySendError::Full(back)) if Instant::now() < deadline => {
                    cmd = back;
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_) => return,
            }
        }
        let _ = done.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }
}

fn run(rx: mpsc::Receiver<Cmd>, path: PathBuf, dropped: Arc<AtomicUsize>) {
    while let Ok(first) = rx.recv() {
        let mut lines = Vec::new();
        let mut acks = Vec::new();
        let mut next = Some(first);
        while let Some(cmd) = next.take().or_else(|| rx.try_recv().ok()) {
            match cmd {
                Cmd::Line(line) => lines.push(line),
                Cmd::Flush(ack) => {
                    acks.push(ack);
                    break;
                }
            }
        }
        let lost = dropped.swap(0, Ordering::Relaxed);
        if lost > 0 {
            lines.push(format!("{} log queue full, dropped {lost} lines\n", now()));
        }
        write_lines(&path, lines.iter().map(String::as_str));
        for ack in acks {
            let _ = ack.send(());
        }
    }
}

fn write_lines<'a>(path: &std::path::Path, lines: impl Iterator<Item = &'a str>) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > LIMIT) {
        let _ = std::fs::rename(path, path.with_extension("old"));
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        for line in lines {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

static WRITER: LazyLock<Option<Writer>> = LazyLock::new(|| path().map(Writer::new));

/// Queues `line` for the writer thread. The time is already in it.
fn append(line: &str) {
    if let Some(writer) = &*WRITER {
        writer.append(line.to_string());
    }
}

/// Waits (at most 2 s) until every line logged so far is in the file. Call
/// it before the process ends and before reading the file.
pub fn flush() {
    if let Some(writer) = &*WRITER {
        writer.flush();
    }
}

/// Local date and time to the millisecond, as the unified log shows it.
fn now() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = now.as_secs() as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&seconds, &mut tm) };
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

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-screen-lifecycle-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("displays.log")
    }

    #[test]
    fn flush_waits_for_ordered_lines() {
        let path = temp("ordered");
        let writer = Writer::new(path.clone());
        for i in 0..500 {
            writer.append(format!("line {i}\n"));
        }
        writer.flush();
        let text = std::fs::read_to_string(&path).unwrap();
        let want: String = (0..500).map(|i| format!("line {i}\n")).collect();
        assert_eq!(text, want);
    }

    #[test]
    fn rotates_past_the_limit() {
        let path = temp("rotate");
        let writer = Writer::new(path.clone());
        writer.append("x".repeat(LIMIT as usize + 1) + "\n");
        writer.flush();
        writer.append("fresh\n".into());
        writer.flush();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "fresh\n");
        let old = std::fs::metadata(path.with_extension("old")).unwrap();
        assert!(old.len() > LIMIT);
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
