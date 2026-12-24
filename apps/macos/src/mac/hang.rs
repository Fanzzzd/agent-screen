//! Notes when the main thread stops answering: the menu bar icon, Peek and
//! the Viewer all wait on it. A watcher thread posts a block to the main
//! queue every 100 ms. A wait of 150 ms or more goes into the displays log,
//! beside the display changes that often cause it, with where the main
//! thread was: while it is late, the watcher stops it every 10 ms, reads
//! its stack through the frame pointers, and lets it go, so the line names
//! the functions the time went to. `/usr/bin/sample` starts too slowly to
//! catch most stalls; this sees each one from its 30th millisecond.

use parking_lot::{Condvar, Mutex};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Menus and alerts the user has open. AppKit runs a loop of its own while
/// one tracks, so the watcher's block waits until it closes. That is the
/// user reading a menu, not a stall, and it goes unlogged.
static MODALS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// How many menus and alerts have opened, so one that opened and closed
/// within a wait is noticed too.
static OPENED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Held while a menu or alert tracks on the main thread.
pub(crate) struct Modal(());

impl Modal {
    pub(crate) fn open() -> Self {
        use std::sync::atomic::Ordering::SeqCst;
        OPENED.fetch_add(1, SeqCst);
        MODALS.fetch_add(1, SeqCst);
        Self(())
    }
}

impl Drop for Modal {
    fn drop(&mut self) {
        MODALS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Whether a wait spanned a menu or alert: one was open when it began or
/// ended, or one opened in between.
fn modal_during(opened_before: u64, open_before: bool) -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    open_before || MODALS.load(SeqCst) != 0 || OPENED.load(SeqCst) != opened_before
}

const EVERY: Duration = Duration::from_millis(100);
const NOTE: Duration = Duration::from_millis(150);
/// The main thread is taken as stuck from here, and sampled.
const LATE: Duration = Duration::from_millis(30);
const TICK: Duration = Duration::from_millis(10);
const DEPTH: usize = 48;
/// Two seconds of ticks; a longer stall keeps its first two seconds.
const MAX_SAMPLES: usize = 200;
const SAMPLES_KEPT: usize = 20;

pub(crate) fn watch() {
    let Some(main) = Main::here() else { return };
    let spawned = std::thread::Builder::new()
        .name("agent-screen-hang-watch".into())
        .spawn(move || {
            let mut samples: Vec<[usize; DEPTH]> = Vec::with_capacity(MAX_SAMPLES);
            let ack = Arc::new(Ack::new());
            let mut seq = 0u64;
            loop {
                std::thread::sleep(EVERY);
                seq = seq.wrapping_add(1);
                let opened = OPENED.load(std::sync::atomic::Ordering::SeqCst);
                let open = MODALS.load(std::sync::atomic::Ordering::SeqCst) != 0;
                let posted = Instant::now();
                let target = seq;
                let ack_main = Arc::clone(&ack);
                dispatch2::DispatchQueue::main().exec_async(move || ack_main.answer(target));
                samples.clear();
                let answered = ack.wait(target, || {
                    if samples.len() < MAX_SAMPLES {
                        let mut stack = [0usize; DEPTH];
                        if main.stack(&mut stack) {
                            samples.push(stack);
                        }
                    }
                });
                let waited = answered.saturating_duration_since(posted);
                if waited >= NOTE && !modal_during(opened, open) {
                    let (summary, full) = profile(&samples);
                    crate::lifecycle::line(&format!(
                        "main thread busy {} ms, {} displays online, in {summary}",
                        waited.as_millis(),
                        super::cg::online().len()
                    ));
                    keep(waited, &full);
                }
            }
        });
    if let Err(error) = spawned {
        tracing::warn!("hang watcher did not start: {error}");
    }
}

/// The main thread's answer to the watcher's last block: its number and
/// when the main thread ran it. The watcher itself may wake much later on a
/// Mac short of CPU, and its own clock would count that as a stall.
struct Ack {
    answered: Mutex<(u64, Instant)>,
    cv: Condvar,
}

impl Ack {
    fn new() -> Self {
        Self {
            answered: Mutex::new((0, Instant::now())),
            cv: Condvar::new(),
        }
    }

    fn answer(&self, seq: u64) {
        *self.answered.lock() = (seq, Instant::now());
        self.cv.notify_one();
    }

    /// When block `seq` ran, calling `late` every `TICK` it is late. `late`
    /// stops the main thread, which may be in `answer`, so it runs unlocked.
    fn wait(&self, seq: u64, mut late: impl FnMut()) -> Instant {
        let mut answered = self.answered.lock();
        self.cv.wait_while_for(&mut answered, |a| a.0 != seq, LATE);
        while answered.0 != seq {
            self.cv.wait_while_for(&mut answered, |a| a.0 != seq, TICK);
            if answered.0 != seq {
                parking_lot::MutexGuard::unlocked(&mut answered, &mut late);
            }
        }
        answered.1
    }
}

/// The main thread, as the watcher stops and reads it.
#[derive(Clone, Copy)]
struct Main {
    port: u32,
    low: usize,
    high: usize,
}

unsafe extern "C" {
    fn pthread_main_thread_np() -> libc::pthread_t;
    fn pthread_mach_thread_np(thread: libc::pthread_t) -> u32;
    fn pthread_get_stackaddr_np(thread: libc::pthread_t) -> *mut libc::c_void;
    fn pthread_get_stacksize_np(thread: libc::pthread_t) -> usize;
    fn thread_suspend(thread: u32) -> i32;
    fn thread_resume(thread: u32) -> i32;
    fn thread_get_state(thread: u32, flavor: i32, state: *mut u32, count: *mut u32) -> i32;
}

#[cfg(target_arch = "aarch64")]
#[repr(C)]
#[derive(Default)]
struct State {
    x: [u64; 29],
    fp: u64,
    lr: u64,
    sp: u64,
    pc: u64,
    cpsr: u32,
    pad: u32,
}

/// Return addresses carry no pointer-auth bits in an arm64 process, but the
/// top bits are cleared all the same.
const ADDRESS: usize = (1 << 47) - 1;

impl Main {
    fn here() -> Option<Self> {
        // SAFETY: `pthread_main_thread_np` takes no arguments and returns the process's main pthread, which lives for the whole process.
        let thread = unsafe { pthread_main_thread_np() };
        // SAFETY: `thread` is the live main pthread returned just above.
        let port = unsafe { pthread_mach_thread_np(thread) };
        // The stack grows down from its address.
        // SAFETY: `thread` is the live main pthread; the call only reads its recorded stack base.
        let high = unsafe { pthread_get_stackaddr_np(thread) } as usize;
        // SAFETY: `thread` is the live main pthread; the call only reads its recorded stack size.
        let stack_size = unsafe { pthread_get_stacksize_np(thread) };
        let low = high.checked_sub(stack_size)?;
        (port != 0).then_some(Self { port, low, high })
    }

    /// The main thread's return addresses, innermost first, into `out`.
    /// Nothing allocates or locks while it is stopped: it may hold the
    /// malloc or dyld lock itself.
    #[cfg(target_arch = "aarch64")]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "arm64 registers are 64 bits wide, the same as usize"
    )]
    fn stack(&self, out: &mut [usize; DEPTH]) -> bool {
        const FLAVOR: i32 = 6;
        let mut state = State::default();
        let mut count =
            u32::try_from(size_of::<State>() / 4).expect("the thread state is a few dozen words");
        // SAFETY: `self.port` is the Mach port of the live main thread; the thread is resumed below on every path after this call succeeds.
        if unsafe { thread_suspend(self.port) } != 0 {
            return false;
        }
        // SAFETY: the main thread is suspended, `state` is a `repr(C)` buffer of exactly `count` 32-bit words for
        // flavor ARM_THREAD_STATE64, and `count` is a valid in/out pointer.
        let got =
            unsafe { thread_get_state(self.port, FLAVOR, (&raw mut state).cast(), &raw mut count) }
                == 0;
        if got {
            out[0] = state.pc as usize & ADDRESS;
            out[1] = state.lr as usize & ADDRESS;
            let mut fp = state.fp as usize;
            let mut n = 2;
            while n < DEPTH && fp.is_multiple_of(16) && fp >= self.low && fp + 16 <= self.high {
                // A frame record: the caller's fp, then the return address.
                // SAFETY: fp is 16-byte aligned and [fp, fp + 16) lies inside the main thread's stack bounds, checked
                // by the loop condition; the thread is suspended, so the frame is not being written.
                let (next, ret) = unsafe { (*(fp as *const usize), *((fp + 8) as *const usize)) };
                if ret == 0 {
                    break;
                }
                out[n] = ret & ADDRESS;
                n += 1;
                if next <= fp {
                    break;
                }
                fp = next;
            }
        }
        // SAFETY: undoes the successful `thread_suspend` above on the same port.
        unsafe { thread_resume(self.port) };
        got
    }

    #[cfg(not(target_arch = "aarch64"))]
    fn stack(&self, _: &mut [usize; DEPTH]) -> bool {
        false
    }
}

/// The few frames that best say where the time went, for the log line, and
/// a full report: each sampled stack's frames, counted.
fn profile(samples: &[[usize; DEPTH]]) -> (String, String) {
    use std::collections::HashMap;
    use std::fmt::Write as _;
    if samples.is_empty() {
        return ("no samples".into(), String::new());
    }
    let mut names: HashMap<usize, String> = HashMap::new();
    let mut name = |address: usize| {
        names
            .entry(address)
            .or_insert_with(|| symbol(address))
            .clone()
    };
    // How many samples each function shows up in, once per sample.
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut stacks: HashMap<Vec<String>, usize> = HashMap::new();
    for sample in samples {
        let frames: Vec<String> = sample
            .iter()
            .take_while(|&&a| a != 0)
            .map(|&a| name(a))
            .collect();
        let mut once: Vec<&String> = frames.iter().collect();
        once.sort();
        once.dedup();
        for f in once {
            *seen.entry(f.clone()).or_default() += 1;
        }
        *stacks.entry(frames).or_default() += 1;
    }
    // The innermost frames of the commonest stack, and the deepest frame
    // of ours in it.
    let (top, hits) = stacks
        .iter()
        .max_by_key(|(_, n)| **n)
        .map(|(s, n)| (s.clone(), *n))
        .unwrap_or_default();
    // The waiting itself is always mach_msg: name what waits.
    let inner: Vec<&str> = top
        .iter()
        .map(String::as_str)
        .skip_while(|f| f.starts_with("mach_msg"))
        .take(3)
        .collect();
    let ours = top
        .iter()
        .find(|f| f.starts_with("AgentScreen::") || f.starts_with("<AgentScreen::"))
        .map_or("", String::as_str);
    let summary = format!(
        "{} of {} samples: {} | ours: {}",
        hits,
        samples.len(),
        inner.join(" < "),
        ours
    );
    let mut lines: Vec<(usize, String)> = seen.into_iter().map(|(f, n)| (n, f)).collect();
    lines.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut full = format!(
        "{} samples, 10 ms apart\n\nfunctions by samples:\n",
        samples.len()
    );
    for (n, f) in lines.iter().take(80) {
        // Writing to a String cannot fail.
        writeln!(full, "{n:5} {f}").ok();
    }
    let mut common: Vec<(&Vec<String>, &usize)> = stacks.iter().collect();
    common.sort_by(|a, b| b.1.cmp(a.1));
    for (stack, n) in common.iter().take(5) {
        writeln!(full, "\nstack seen {n} times:").ok();
        for f in *stack {
            writeln!(full, "    {f}").ok();
        }
    }
    (summary, full)
}

fn symbol(address: usize) -> String {
    // SAFETY: `Dl_info` is a plain C struct of integers and pointers, for which all-zero bytes are a valid value.
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    // A return address points past its call; one back is inside it.
    // SAFETY: `dladdr` only looks the address up and never dereferences it; `info` is a valid out-pointer.
    if unsafe { libc::dladdr((address - 1) as *const libc::c_void, &raw mut info) } == 0
        || info.dli_sname.is_null()
    {
        return format!("{address:#x}");
    }
    // SAFETY: `dli_sname` is non-null (checked above) and points at a NUL-terminated symbol name that dyld keeps for the image's lifetime.
    let raw = unsafe { std::ffi::CStr::from_ptr(info.dli_sname) }.to_string_lossy();
    format!("{:#}", rustc_demangle::demangle(&raw))
}

/// Whose hang report a file is: every instance keeps its own newest few in
/// one folder. No instance name has a space (`endpoint::instance`), so the
/// installed app's can't be taken by another.
const INSTALLED: &str = "Agent Screen";

fn report_name(stamp: &str, instance: &str, pid: u32) -> String {
    format!("hang {stamp} {instance} {pid}.txt")
}

/// The instance in a report's name. One with only a stamp, as versions up to
/// 0.1.63 wrote, is the installed app's. None for a name no version writes:
/// `prune` must leave that file alone.
fn reporter(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("hang ")?.strip_suffix(".txt")?;
    let Some((stamp, rest)) = rest.split_once(' ') else {
        return is_stamp(rest).then_some(INSTALLED);
    };
    let (instance, pid) = rest.rsplit_once(' ')?;
    let pid: u32 = pid.parse().ok()?;
    (is_stamp(stamp) && report_name(stamp, instance, pid) == name).then_some(instance)
}

/// When a report was written, in its name: `lifecycle::now` with dashes.
fn stamp() -> String {
    crate::lifecycle::now().replace([' ', ':'], "-")
}

fn is_stamp(text: &str) -> bool {
    const SHAPE: &[u8] = b"0000-00-00-00-00-00.000";
    text.len() == SHAPE.len()
        && text.bytes().zip(SHAPE).all(|(byte, &shape)| match shape {
            b'0' => byte.is_ascii_digit(),
            _ => byte == shape,
        })
        && jiff::civil::DateTime::strptime("%Y-%m-%d-%H-%M-%S%.f", text).is_ok()
}

/// The full report of a stall, beside the log, keeping the newest few.
fn keep(waited: Duration, report: &str) {
    if report.is_empty() {
        return;
    }
    let Some(folder) = crate::lifecycle::folder() else {
        return;
    };
    let instance = agent_screen_mcp::endpoint::instance();
    let instance = instance.as_deref().unwrap_or(INSTALLED);
    let file = folder.join(report_name(&stamp(), instance, std::process::id()));
    if let Err(error) = fs_err::write(
        &file,
        format!("main thread busy {} ms\n{report}", waited.as_millis()),
    ) {
        tracing::warn!("hang: writing {} failed: {error}", file.display());
    }
    prune(&folder, instance);
}

/// Remove all but `instance`'s newest `SAMPLES_KEPT` reports, by the stamp
/// that starts their names. Only plain files count as reports.
fn prune(folder: &std::path::Path, instance: &str) {
    let mut old: Vec<_> = fs_err::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        // The entry's own type: a symlink isn't followed.
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| reporter(n) == Some(instance))
        })
        .map(|e| e.path())
        .collect();
    old.sort();
    for stale in old.iter().rev().skip(SAMPLES_KEPT) {
        if let Err(error) = fs_err::remove_file(stale) {
            tracing::warn!("hang: removing {} failed: {error}", stale.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The main thread answers while the watcher is busy, and the watcher
    /// comes back long after.
    #[test]
    fn a_watcher_that_wakes_late_adds_nothing_to_the_wait() {
        let ack = Ack::new();
        let posted = Instant::now();
        let mut ran = posted;
        let answered = ack.wait(1, || {
            ack.answer(1);
            ran = Instant::now();
            std::thread::sleep(LATE);
        });
        assert!(answered >= posted + LATE + TICK);
        assert!(answered <= ran);
        assert!(Instant::now() >= answered + LATE);
    }

    #[test]
    fn a_real_stall_is_measured_whole_and_sampled() {
        const SAMPLES: u32 = 5;
        let ack = Ack::new();
        let posted = Instant::now();
        let mut samples = 0;
        let answered = ack.wait(1, || {
            samples += 1;
            if samples == SAMPLES {
                ack.answer(1);
            }
        });
        assert_eq!(samples, SAMPLES);
        assert!(answered >= posted + LATE + TICK * SAMPLES);
    }

    #[test]
    fn a_report_names_its_instance_and_process() {
        let name = report_name("2026-12-24-10-00-00.000", INSTALLED, 42);
        assert_eq!(name, "hang 2026-12-24-10-00-00.000 Agent Screen 42.txt");
        assert_eq!(reporter(&name), Some(INSTALLED));
        assert_eq!(reporter(&report_name(&stamp(), "e2e", 7)), Some("e2e"));
        assert_eq!(
            reporter("hang 2026-12-24-10-00-00.000.txt"),
            Some(INSTALLED)
        );
    }

    #[test]
    fn a_name_no_version_writes_is_no_report() {
        for name in [
            "displays.log",
            "hang .txt",
            "hang notes.txt",
            "hang 0000.txt",
            "hang 2026-12-24.txt",
            "hang 2026-12-24 10:00:00.000.txt",
            "hang 2026-13-24-10-00-00.000.txt",
            "hang 2026-12-24-25-00-00.000.txt",
            "hang 2026-12-24-10-00-00.0000.txt",
            "hang +026-12-24-10-00-00.000.txt",
            "hang 2026-12-24-10-00-00.000 e2e.txt",
            "hang 2026-12-24-10-00-00.000 e2e x.txt",
            "hang 2026-12-24-10-00-00.000 e2e +7.txt",
            "hang 2026-12-24-10-00-00.000 e2e 07.txt",
            "hang 2026-12-24-10-00-00.000 e2e 99999999999.txt",
            "hang notes e2e 7.txt",
            "hang 2026-12-24-10-00-00.000 e2e 7.txt.bak",
        ] {
            assert_eq!(reporter(name), None, "{name}");
        }
    }

    fn at(n: usize) -> String {
        format!("2026-12-24-10-00-00.{n:03}")
    }

    #[test]
    fn an_instance_prunes_only_its_own_reports_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str| fs_err::write(dir.path().join(name), "").unwrap();
        let legacy = format!("hang {}.txt", at(0));
        write("displays.log");
        write(&legacy);
        for n in 1..=SAMPLES_KEPT {
            write(&report_name(&at(n), INSTALLED, 9));
        }
        let e2e = |n| report_name(&at(n), "e2e", 1000 - u32::try_from(n).unwrap());
        for n in 1..=SAMPLES_KEPT + 5 {
            write(&e2e(n));
        }
        let count = |instance| {
            fs_err::read_dir(dir.path())
                .unwrap()
                .flatten()
                .filter(|e| reporter(&e.file_name().to_string_lossy()) == Some(instance))
                .count()
        };

        prune(dir.path(), "e2e");
        assert_eq!(count("e2e"), SAMPLES_KEPT);
        assert_eq!(count(INSTALLED), SAMPLES_KEPT + 1);
        assert!(!dir.path().join(e2e(5)).exists());
        assert!(dir.path().join(e2e(6)).exists());

        prune(dir.path(), INSTALLED);
        assert_eq!(count(INSTALLED), SAMPLES_KEPT);
        assert!(!dir.path().join(legacy).exists());
        assert!(dir.path().join("displays.log").exists());
    }

    #[test]
    fn pruning_leaves_anything_that_is_no_report_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        fs_err::write(path("target"), "").unwrap();
        let (link, folder) = (report_name(&at(0), "e2e", 1), report_name(&at(1), "e2e", 1));
        fs_err::os::unix::fs::symlink(path("target"), path(&link)).unwrap();
        fs_err::create_dir(path(&folder)).unwrap();
        let mine = "hang 0 e2e notes.txt";
        fs_err::write(path(mine), "").unwrap();
        for n in 2..=SAMPLES_KEPT + 2 {
            fs_err::write(path(&report_name(&at(n), "e2e", 1)), "").unwrap();
        }

        prune(dir.path(), "e2e");
        for kept in [&link, &folder, mine, "target"] {
            assert!(path(kept).exists(), "{kept}");
        }
        assert!(!path(&report_name(&at(2), "e2e", 1)).exists());
        assert!(path(&report_name(&at(3), "e2e", 1)).exists());
    }
}

#[cfg(test)]
mod modal_tests {
    use super::*;
    use std::sync::atomic::Ordering::SeqCst;

    #[test]
    fn a_wait_spanning_an_open_menu_is_not_a_stall() {
        let opened = OPENED.load(SeqCst);
        // Nothing opened: a real stall is still logged.
        assert!(!modal_during(opened, false));
        // A menu opened and closed during the wait.
        drop(Modal::open());
        assert!(modal_during(opened, false));
        // A menu still open when the wait ends, or open when it began.
        let opened = OPENED.load(SeqCst);
        let menu = Modal::open();
        assert!(modal_during(opened, false));
        drop(menu);
        assert!(modal_during(OPENED.load(SeqCst), true));
        assert_eq!(MODALS.load(SeqCst), 0);
        assert!(!modal_during(OPENED.load(SeqCst), false));
    }
}
