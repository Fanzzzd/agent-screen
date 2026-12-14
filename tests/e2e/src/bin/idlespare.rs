//! The idle tidy waits for the user: while their input keeps coming, no
//! spare is made, and once they stop, the next spare comes after the idle
//! threshold (#505). `warmspare` and `sparewindow` count the user as idle
//! at once (`AGENTSCREEN_IDLE_SECS=0`); this script uses 4 s and tidies every
//! second (`AGENTSCREEN_TIDY_SECS=1`). The user's input is an untagged mouse
//! move posted at the HID level to where the pointer already is, so the
//! pointer stays put while the input observer sees an event of the user's.
//!
//! It also counts the tidy's live checks of the input observer's tap
//! (`debugInputObserver`'s `tapChecks`): one per tidy while the user is
//! busy, where the old health thread made four a second.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e idlespare
//!
//! Makes up to 3 displays: one in use, and the spares the app makes. Posts
//! HID events for about 12 s: keep your hands off while the sign says so.
//! Skips with `E2E_ABORT_ON_INPUT=1`, since its own posts hide yours.

use std::io::Write;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use agent_screen_tests::{
    Control, budget, check, countdown, env_is, instance, json, own_input_now, run, skip, sleep_ms,
    start_test_app, stop_if_you_acted, stop_test_app,
};
use anyhow::{Context, Result};

/// The test build's idle threshold, s.
const IDLE_SECS: u32 = 4;
/// How often the user's input comes, ms: under half of `IDLE_SECS`, and
/// beyond the 1.5 s the watch for your input leaves out after each post.
const TOUCH_EVERY_MS: u64 = 2000;
/// How long the user stays busy after the display is made, s.
const BUSY_SECS: u64 = 10;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Point {
    x: f64,
    y: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreate(source: *const std::ffi::c_void) -> *mut std::ffi::c_void;
    fn CGEventGetLocation(event: *mut std::ffi::c_void) -> Point;
    fn CGEventCreateMouseEvent(
        source: *const std::ffi::c_void,
        kind: u32,
        at: Point,
        button: u32,
    ) -> *mut std::ffi::c_void;
    fn CGEventPost(tap: u32, event: *mut std::ffi::c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *mut std::ffi::c_void);
}

/// An untagged pointer move to where the pointer is, as the user's mouse
/// makes: the observer counts it, and the pointer doesn't move.
fn touch() -> Result<()> {
    // SAFETY: each event is checked for null before use and released once;
    // the calls take no pointers of ours.
    unsafe {
        let here = CGEventCreate(std::ptr::null());
        anyhow::ensure!(!here.is_null(), "no event for the pointer's location");
        let at = CGEventGetLocation(here);
        CFRelease(here);
        let event = CGEventCreateMouseEvent(
            std::ptr::null(),
            5, // kCGEventMouseMoved
            at,
            0,
        );
        anyhow::ensure!(!event.is_null(), "no mouse event");
        CGEventPost(0, event); // kCGHIDEventTap
        CFRelease(event);
    }
    Ok(())
}

fn main() -> ExitCode {
    // `debugInputObserver` answers only there, and no other instance restarts.
    if instance().as_deref() != Some("e2e") {
        writeln!(std::io::stderr(), "run with AGENTSCREEN_INSTANCE=e2e").ok();
        return ExitCode::FAILURE;
    }
    run(|| {
        // Its own posts would hide yours from the watch that stops a run.
        if env_is("E2E_ABORT_ON_INPUT", "1") {
            skip("it posts HID events, so it can't tell yours apart to stop on them");
        }
        start_test_app(&[
            ("AGENTSCREEN_LANG", "en"),
            ("AGENTSCREEN_IDLE_SECS", &IDLE_SECS.to_string()),
            ("AGENTSCREEN_TIDY_SECS", "1"),
        ])?;
        let result = test();
        stop_test_app();
        result
    })
}

fn read_log(extension: &str) -> String {
    std::fs::read_to_string(
        std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
            .join("Library/Logs/Agent Screen/displays-e2e")
            .with_extension(extension),
    )
    .unwrap_or_default()
}

/// The display log's length now, to read what comes after it.
fn log_len() -> usize {
    read_log("log").len()
}

/// What the display log gained since it was `from` long. The app renames a
/// log past 1 MiB to `.old` and starts a new one, so a shorter log means
/// the lines since `from` begin in `.old`.
fn log_since(from: usize) -> String {
    let now = read_log("log");
    match now.get(from..) {
        Some(since) => since.to_string(),
        None => format!("{}{now}", read_log("old").get(from..).unwrap_or_default()),
    }
}

fn spares_made(from: usize) -> usize {
    log_since(from)
        .lines()
        .filter(|l| l.contains("spare made while idle"))
        .count()
}

/// A log line's local time in ms, read as if it were UTC, which is all a
/// difference of two needs (`budget::stamp`).
fn stamp_ms(line: &str) -> Option<i64> {
    let ms = line.get(19..23)?.strip_prefix('.')?.parse::<i64>().ok()?;
    Some(budget::stamp(line)? * 1000 + ms)
}

/// `at` as `stamp_ms` reads a log line written then.
fn local_ms(at: SystemTime) -> Option<i64> {
    let since = at.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    let seconds = libc::time_t::try_from(since.as_secs()).ok()?;
    // SAFETY: `tm` is plain data, for which all zeros is a valid value.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are to live locals for the call's length.
    unsafe { libc::localtime_r(&raw const seconds, &raw mut tm) };
    stamp_ms(&format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        since.subsec_millis()
    ))
}

/// When the tidy decided to make the first spare since `from`: the app
/// logs it before the display is made and parked, in ms (`stamp_ms`).
fn spare_decided(from: usize) -> Option<i64> {
    log_since(from)
        .lines()
        .find(|l| l.contains("making a spare while idle"))
        .and_then(stamp_ms)
}

/// The tap checks so far, and whether the observer watches through an
/// enabled tap.
fn tap_checks(control: &Control) -> Result<(u64, bool)> {
    let health = control.call("debugInputObserver", json!({}))?;
    Ok((
        health["tapChecks"].as_u64().context("tapChecks")?,
        health["watching"].as_bool().unwrap_or(false)
            && health["enabled"].as_bool().unwrap_or(false),
    ))
}

/// Posts `touch` every `TOUCH_EVERY_MS` until stopped, dropped or past
/// `deadline`, so no early return or stalled reply leaves it running.
struct Toucher {
    busy: Arc<AtomicBool>,
    /// When the latest touch was posted.
    last: Arc<Mutex<SystemTime>>,
    thread: Option<thread::JoinHandle<Result<()>>>,
}

impl Toucher {
    fn start(deadline: Duration) -> Self {
        // The sign counts down before the first post.
        countdown();
        let busy = Arc::new(AtomicBool::new(true));
        let last = Arc::new(Mutex::new(SystemTime::now()));
        let thread = {
            let busy = busy.clone();
            let last = last.clone();
            let started = Instant::now();
            thread::spawn(move || {
                while busy.load(Ordering::SeqCst) && started.elapsed() < deadline {
                    stop_if_you_acted("hid")?;
                    // The sign doesn't count the script's own input as yours.
                    own_input_now();
                    touch()?;
                    *last
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = SystemTime::now();
                    sleep_ms(TOUCH_EVERY_MS);
                }
                Ok(())
            })
        };
        Self {
            busy,
            last,
            thread: Some(thread),
        }
    }

    fn stop(&mut self) -> Result<()> {
        self.busy.store(false, Ordering::SeqCst);
        match self.thread.take() {
            Some(thread) => thread
                .join()
                .map_err(|_| anyhow::anyhow!("the input thread panicked"))?,
            None => Ok(()),
        }
    }
}

impl Drop for Toucher {
    fn drop(&mut self) {
        self.stop().ok();
    }
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    let from = log_len();
    // Busy before the display comes, so no tidy finds the user idle.
    let mut toucher = Toucher::start(Duration::from_secs(BUSY_SECS + 60));
    sleep_ms(1000);
    control.call(
        "createDisplay",
        json!({ "sessionKey": "idlespare", "title": "Idle spare", "width": 1280, "height": 800 }),
    )?;
    let (checks_before, watching_before) = tap_checks(&control)?;
    let started = Instant::now();
    sleep_ms(BUSY_SECS * 1000);
    let (checks_after, watching_after) = tap_checks(&control)?;
    let busy_ms = started.elapsed().as_millis();
    let made_while_busy = spares_made(from);
    toucher.stop()?;
    let stopped = *toucher
        .last
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // A tap that went down would leave the tidy on the system's idle timer,
    // which the posts reset too: only a watching observer makes this a test
    // of it.
    let watching = watching_before && watching_after;
    check(
        "no spare is made while the user's input keeps coming",
        watching && made_while_busy == 0,
        format!(
            "{made_while_busy} made in {BUSY_SECS} s of input; observer watching through an \
             enabled tap at the start and the end: {watching}"
        ),
    );
    // One check per 1 s tidy, and some slack; the old thread made 4 a second.
    let checks = checks_after.saturating_sub(checks_before);
    check(
        "the tap is checked once per tidy, not four times a second",
        u128::from(checks) * 2000 >= busy_ms && u128::from(checks) * 2000 <= busy_ms * 3 + 4000,
        format!("{checks} checks in {busy_ms} ms"),
    );
    // Once the user stops, the next tidy past the threshold makes a spare.
    let mut made = false;
    while stopped.elapsed().unwrap_or_default() < Duration::from_secs(90) {
        sleep_ms(250);
        if spares_made(from) > 0 {
            made = true;
            break;
        }
    }
    // From the last post to the tidy's decision, not to the finished spare:
    // making and parking it takes time that could hide an early decision.
    let decided_after = spare_decided(from)
        .zip(local_ms(stopped))
        .map(|(decided, last)| decided - last);
    check(
        "once the user is idle, the tidy makes a spare, and not before the threshold",
        made && decided_after.is_some_and(|ms| ms >= i64::from(IDLE_SECS) * 1000),
        format!(
            "spare made: {made}; decided {decided_after:?} ms after the last post, threshold \
             {IDLE_SECS} s (your own input delays it)"
        ),
    );
    Ok(())
}
