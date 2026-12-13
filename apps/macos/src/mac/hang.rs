//! Notes when the main thread stops answering: the menu bar icon, Peek and
//! the Viewer all wait on it. A watcher thread posts a block to the main
//! queue every 100 ms. A wait of 150 ms or more goes into the displays log,
//! beside the display changes that often cause it, with where the main
//! thread was: while it is late, the watcher stops it every 10 ms, reads
//! its stack through the frame pointers, and lets it go, so the line names
//! the functions the time went to. `/usr/bin/sample` starts too slowly to
//! catch most stalls; this sees each one from its 30th millisecond.

use std::sync::{Arc, Condvar, Mutex};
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
            // Reuse one Condvar + generation pair instead of allocating a new
            // channel every 100 ms.
            let ack = Arc::new((Mutex::new(0u64), Condvar::new()));
            let mut seq = 0u64;
            loop {
                std::thread::sleep(EVERY);
                seq = seq.wrapping_add(1);
                let opened = OPENED.load(std::sync::atomic::Ordering::SeqCst);
                let open = MODALS.load(std::sync::atomic::Ordering::SeqCst) != 0;
                let posted = Instant::now();
                let target = seq;
                let ack_main = Arc::clone(&ack);
                dispatch2::DispatchQueue::main().exec_async(move || {
                    let (lock, cv) = &*ack_main;
                    *lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = target;
                    cv.notify_one();
                });
                samples.clear();
                let (lock, cv) = &*ack;
                let mut seen = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let (mut guard, _) = cv
                    .wait_timeout_while(seen, LATE, |s| *s != target)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *guard != target {
                    while *guard != target {
                        let (next, _) = cv
                            .wait_timeout_while(guard, TICK, |s| *s != target)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard = next;
                        if *guard == target {
                            break;
                        }
                        if samples.len() < MAX_SAMPLES {
                            // Release the lock before suspending the main thread.
                            drop(guard);
                            let mut stack = [0usize; DEPTH];
                            if main.stack(&mut stack) {
                                samples.push(stack);
                            }
                            guard = lock
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                    }
                }
                seen = guard;
                drop(seen);
                let waited = posted.elapsed();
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
        log::warn!("hang watcher did not start: {error}");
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

/// `ARM_THREAD_STATE64`: x0 to x28, fp, lr, sp, pc, cpsr and padding.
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
        // SAFETY: `pthread_main_thread_np` takes no arguments and returns the
        // process's main pthread, which lives for the whole process.
        let thread = unsafe { pthread_main_thread_np() };
        // SAFETY: `thread` is the live main pthread returned just above.
        let port = unsafe { pthread_mach_thread_np(thread) };
        // The stack grows down from its address.
        // SAFETY: `thread` is the live main pthread; the call only reads its
        // recorded stack base.
        let high = unsafe { pthread_get_stackaddr_np(thread) } as usize;
        // SAFETY: `thread` is the live main pthread; the call only reads its
        // recorded stack size.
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
        // SAFETY: `self.port` is the Mach port of the live main thread; the
        // thread is resumed below on every path after this call succeeds.
        if unsafe { thread_suspend(self.port) } != 0 {
            return false;
        }
        // SAFETY: the main thread is suspended, `state` is a `repr(C)` buffer
        // of exactly `count` 32-bit words for flavor ARM_THREAD_STATE64, and
        // `count` is a valid in/out pointer.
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
                // SAFETY: fp is 16-byte aligned and [fp, fp + 16) lies inside
                // the main thread's stack bounds, checked by the loop
                // condition; the thread is suspended, so the frame is not
                // being written.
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
        // SAFETY: undoes the successful `thread_suspend` above on the same
        // port.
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
    // SAFETY: `Dl_info` is a plain C struct of integers and pointers, for
    // which all-zero bytes are a valid value.
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    // A return address points past its call; one back is inside it.
    // SAFETY: `dladdr` only looks the address up and never dereferences it;
    // `info` is a valid out-pointer.
    if unsafe { libc::dladdr((address - 1) as *const libc::c_void, &raw mut info) } == 0
        || info.dli_sname.is_null()
    {
        return format!("{address:#x}");
    }
    // SAFETY: `dli_sname` is non-null (checked above) and points at a
    // NUL-terminated symbol name that dyld keeps for the image's lifetime.
    let raw = unsafe { std::ffi::CStr::from_ptr(info.dli_sname) }.to_string_lossy();
    format!("{:#}", rustc_demangle::demangle(&raw))
}

/// The full report of a stall, beside the log, keeping the newest few.
fn keep(waited: Duration, report: &str) {
    if report.is_empty() {
        return;
    }
    let Some(folder) = crate::lifecycle::folder() else {
        return;
    };
    let stamp = crate::lifecycle::stamp().replace([' ', ':'], "-");
    let file = folder.join(format!("hang {stamp}.txt"));
    if let Err(error) = std::fs::write(
        &file,
        format!("main thread busy {} ms\n{report}", waited.as_millis()),
    ) {
        log::warn!("hang: writing {} failed: {error}", file.display());
    }
    let mut old: Vec<_> = std::fs::read_dir(&folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("hang "))
        })
        .collect();
    old.sort();
    while old.len() > SAMPLES_KEPT {
        let stale = old.remove(0);
        if let Err(error) = std::fs::remove_file(&stale) {
            log::warn!("hang: removing {} failed: {error}", stale.display());
        }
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
