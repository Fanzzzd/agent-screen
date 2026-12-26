use crate::input::{
    ASKED_AT, Outcome, RUNNING, YOU_ACTED, ask_to_start, asked, close_sign, counts_down,
    finish_sign, open_sign, script_name,
};
use crate::screen::{finish_sighting, start_sighting};
use crate::{
    bundle_debug, instance, manifest, now_ms, out, prebuild_tools, sign_step, start_test_app,
    stop_test_app,
};
use anyhow::{Context, Result};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicIsize, Ordering};

/// Write one formatted line to stdout for E2E harness output without tripping
/// workspace-wide `clippy::print_stdout`.
pub fn write_stdout_line(args: std::fmt::Arguments<'_>) {
    writeln!(std::io::stdout(), "{args}").ok();
}

/// Write formatted text (no trailing newline) to stdout for E2E harness output.
pub fn write_stdout(args: std::fmt::Arguments<'_>) {
    let mut out = std::io::stdout();
    out.write_fmt(args).ok();
    out.flush().ok();
}

/// Write one formatted line to stderr for E2E harness output without tripping
/// workspace-wide `clippy::print_stderr`.
pub fn write_stderr_line(args: std::fmt::Arguments<'_>) {
    writeln!(std::io::stderr(), "{args}").ok();
}

/// Print a line to stdout from an E2E harness binary.
#[macro_export]
macro_rules! e2e_println {
    () => {
        $crate::write_stdout_line(format_args!(""))
    };
    ($($arg:tt)*) => {
        $crate::write_stdout_line(format_args!($($arg)*))
    };
}

/// Print to stdout without a trailing newline from an E2E harness binary.
#[macro_export]
macro_rules! e2e_print {
    ($($arg:tt)*) => {
        $crate::write_stdout(format_args!($($arg)*))
    };
}

/// Print a line to stderr from an E2E harness binary.
#[macro_export]
macro_rules! e2e_eprintln {
    () => {
        $crate::write_stderr_line(format_args!(""))
    };
    ($($arg:tt)*) => {
        $crate::write_stderr_line(format_args!($($arg)*))
    };
}

static FAILURES: AtomicIsize = AtomicIsize::new(0);
pub(super) static PASSES: AtomicIsize = AtomicIsize::new(0);
pub(super) static FIRST_FAILURE: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);

fn note_failure(label: &str) {
    FIRST_FAILURE
        .lock()
        .get_or_insert_with(|| label.to_string());
}

pub fn check(label: &str, ok: bool, detail: impl AsRef<str>) -> bool {
    let detail = detail.as_ref();
    let tag = if ok { "ok  " } else { "FAIL" };
    if detail.is_empty() {
        e2e_println!("{tag} {label}");
    } else {
        e2e_println!("{tag} {label}: {detail}");
    }
    if ok {
        PASSES.fetch_add(1, Ordering::SeqCst);
    } else {
        note_failure(label);
        fail();
    }
    crate::input::sign_checks(PASSES.load(Ordering::SeqCst), failed());
    ok
}

/// Count a failure without printing a check line.
pub fn fail() {
    FAILURES.fetch_add(1, Ordering::SeqCst);
}

pub fn failed() -> isize {
    FAILURES.load(Ordering::SeqCst)
}

/// Take back failures from a case whose run doesn't count.
pub fn voided(count: isize) {
    FAILURES.fetch_sub(count, Ordering::SeqCst);
}

/// Stop here without failing, unless the test showed a window on the
/// user's screen first.
pub fn skip(reason: &str) -> ! {
    e2e_println!("skip: {reason}");
    if !finish_sighting() {
        finish_sign(Outcome::Failed);
        #[expect(
            clippy::exit,
            reason = "E2E skip terminates the script process immediately"
        )]
        std::process::exit(1);
    }
    finish_sign(Outcome::Skipped(reason));
    #[expect(
        clippy::exit,
        reason = "E2E skip terminates the script process immediately"
    )]
    std::process::exit(0);
}

/// The lock runs of the isolated e2e instance take, as `lockf` does.
pub const E2E_LOCK: &str = "/tmp/agent-screen-e2e.lock";

/// Take `E2E_LOCK` for the life of the returned file, waiting while
/// another run holds it, so two runs never share the e2e app. None when
/// `AGENTSCREEN_E2E_LOCKED=1` says a caller holds it already (as
/// `lockf /tmp/agent-screen-e2e.lock …` around this run does, which would
/// otherwise wait on itself forever).
pub fn hold_e2e_lock() -> Result<Option<std::fs::File>> {
    if std::env::var("AGENTSCREEN_E2E_LOCKED").is_ok_and(|v| v == "1") {
        return Ok(None);
    }
    let file = fs_err::OpenOptions::new()
        .create(true)
        .append(true)
        .open(E2E_LOCK)
        .with_context(|| format!("open {E2E_LOCK}"))?
        .into_file();
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            e2e_eprintln!(
                "waiting for {E2E_LOCK}: another e2e run holds it. If this run is under lockf on that file already, set AGENTSCREEN_E2E_LOCKED=1"
            );
            file.lock().with_context(|| format!("lock {E2E_LOCK}"))?;
        }
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(e).with_context(|| format!("lock {E2E_LOCK}"));
        }
    }
    Ok(Some(file))
}

/// Run a script's body under the sign, then report: "all passed" or the
/// failure count. An error from the body counts as a failure. The sign
/// turns green whatever the result, a panic too.
pub fn run(body: impl FnOnce() -> Result<()>) -> ExitCode {
    let name = script_name();
    // Before the builds, so a slow one can't outlast the answer.
    let may_start = !counts_down() || asked();
    // The sign says the user can keep working until the countdown, which
    // comes right before the script acts: the build, the app's start and
    // the script's setup come first.
    open_sign();
    let needs_app = manifest::needs_app(&name);
    if needs_app && let Err(e) = bundle_debug() {
        check("the app builds", false, format!("{e:#}"));
        finish_sign(Outcome::Failed);
        return ExitCode::FAILURE;
    }
    // The Swift helpers and fixture apps too: built on first use, they
    // compiled after the countdown and kept a hands-off user waiting.
    prebuild_tools();
    // Before the script starts the app or takes the e2e lock, so a snoozed
    // run keeps nothing from other runs.
    if !may_start {
        if !ask_to_start(&[&name], None) {
            e2e_println!(
                "nothing ran: nobody could be asked to start; E2E_NOW=1 starts without asking"
            );
            return ExitCode::FAILURE;
        }
        close_sign();
        return start_over(needs_app);
    }
    start_sighting();
    sign_step("preparing, you can keep working", "准备中，可以继续操作");
    RUNNING.store(true, Ordering::SeqCst);
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            check("the script ran to the end", false, format!("{e:#}"));
        }
        Err(panic) => {
            fail();
            note_failure("the script panicked");
            finish_sighting();
            finish_sign(Outcome::Failed);
            std::panic::resume_unwind(panic);
        }
    }
    finish_sighting();
    if let Some(at) = *YOU_ACTED.lock() {
        e2e_println!(
            "note: you used the mouse or keyboard {at} s into the run; a failure may come from that"
        );
    }
    let n = failed();
    if n > 0 {
        e2e_println!("{n} failed");
        finish_sign(Outcome::Failed);
        ExitCode::FAILURE
    } else {
        e2e_println!("all passed");
        finish_sign(Outcome::Passed);
        ExitCode::SUCCESS
    }
}

/// Run this script again from its first line, now that the user was asked.
/// The card can wait for hours, so what the script looked at before it (whose
/// `TextEdit` is open, which displays there are) no longer holds.
fn start_over(prebuilt: bool) -> ExitCode {
    use std::os::unix::process::CommandExt;
    let failed = match std::env::current_exe() {
        Ok(exe) => {
            let mut again = std::process::Command::new(exe);
            again
                .args(std::env::args_os().skip(1))
                .env(ASKED_AT, now_ms().to_string());
            if prebuilt {
                again.env("AGENTSCREEN_E2E_PREBUILT", "1");
            }
            again.exec()
        }
        Err(e) => e,
    };
    e2e_eprintln!("can't start the script again: {failed}");
    ExitCode::FAILURE
}

/// Require `AGENTSCREEN_INSTANCE` to be set before running `body`.
pub fn e2e_main(body: impl FnOnce() -> ExitCode) -> ExitCode {
    if instance().is_none() {
        e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    body()
}

/// Require `AGENTSCREEN_INSTANCE=e2e` before running `body`.
pub fn e2e_only_main(body: impl FnOnce() -> ExitCode) -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    body()
}

/// Require `AGENTSCREEN_INSTANCE` to be set, printing the reminder and
/// returning `ExitCode::FAILURE` otherwise.
pub fn run_e2e(body: impl FnOnce() -> Result<()>) -> ExitCode {
    e2e_main(|| run(body))
}

/// Require `AGENTSCREEN_INSTANCE=e2e` specifically, then run `body`.
pub fn run_e2e_only(body: impl FnOnce() -> Result<()>) -> ExitCode {
    e2e_only_main(|| run(body))
}

/// Start the test app with `env`, run `body`, and stop the test app afterwards.
pub fn with_test_app(env: &[(&str, &str)], body: impl FnOnce() -> Result<()>) -> Result<()> {
    start_test_app(env)?;
    let result = body();
    stop_test_app();
    result
}

/// Start the test app with `env`, run `body` under `run`, and stop the app.
pub fn run_app(env: &[(&str, &str)], body: impl FnOnce() -> Result<()>) -> ExitCode {
    run(|| with_test_app(env, body))
}

/// Start the English test app under `run` and stop it afterwards.
pub fn run_en(body: impl FnOnce() -> Result<()>) -> ExitCode {
    run_app(&[("AGENTSCREEN_LANG", "en")], body)
}

/// Require `AGENTSCREEN_INSTANCE`, start the test app with `env`, run `body`, and stop it.
pub fn run_e2e_app(env: &[(&str, &str)], body: impl FnOnce() -> Result<()>) -> ExitCode {
    run_e2e(|| with_test_app(env, body))
}

/// Require `AGENTSCREEN_INSTANCE`, start the English test app, run `body`, and stop it.
pub fn run_e2e_en(body: impl FnOnce() -> Result<()>) -> ExitCode {
    run_e2e_app(&[("AGENTSCREEN_LANG", "en")], body)
}

/// Require `AGENTSCREEN_INSTANCE=e2e`, start the test app with `env`, run `body`, and stop it.
pub fn run_e2e_only_app(env: &[(&str, &str)], body: impl FnOnce() -> Result<()>) -> ExitCode {
    run_e2e_only(|| with_test_app(env, body))
}

/// Require `AGENTSCREEN_INSTANCE=e2e`, start the English test app, run `body`, and stop it.
pub fn run_e2e_only_en(body: impl FnOnce() -> Result<()>) -> ExitCode {
    run_e2e_only_app(&[("AGENTSCREEN_LANG", "en")], body)
}

/// Resolve `E2E_ELECTRON` or `target/e2e/Electron.app`, skipping the test if absent.
pub fn require_electron() -> PathBuf {
    let electron = std::env::var("E2E_ELECTRON")
        .map(PathBuf::from)
        .unwrap_or_else(|_| out().join("Electron.app"));
    if !electron.exists() {
        skip("no Electron.app; copy one to target/e2e or set E2E_ELECTRON");
    }
    electron
}
