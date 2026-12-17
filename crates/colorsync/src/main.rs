//! `app.agentscreen.colorsync`: the root helper Agent Screen runs with
//! `sudo -n` (ADR 0009). sudo lets the user run it with any arguments, so it
//! takes only these, reads no environment and starts no program:
//!
//!     app.agentscreen.colorsync --version
//!     app.agentscreen.colorsync reclaim [--keep UUID]...

use std::collections::BTreeSet;
use std::io::Write;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version") if args.len() == 1 => {
            // A closed stdout leaves nobody to tell.
            writeln!(std::io::stdout(), "{}", agent_screen_colorsync::VERSION).ok();
            ExitCode::SUCCESS
        }
        Some("reclaim") => match keep(&args[1..]) {
            Some(keep) => reclaim(&keep),
            None => usage(),
        },
        _ => usage(),
    }
}

fn usage() -> ExitCode {
    writeln!(
        std::io::stderr(),
        "usage: app.agentscreen.colorsync --version | reclaim [--keep UUID]..."
    )
    .ok();
    ExitCode::from(2)
}

/// The UUIDs after `--keep`, or None for anything else.
fn keep(args: &[String]) -> Option<BTreeSet<String>> {
    if !args.len().is_multiple_of(2) || args.len() > 2 * 256 {
        return None;
    }
    args.chunks(2)
        .map(|pair| {
            (pair[0] == "--keep" && agent_screen_colorsync::policy::is_uuid(&pair[1]))
                .then(|| pair[1].to_ascii_uppercase())
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn reclaim(keep: &BTreeSet<String>) -> ExitCode {
    use agent_screen_colorsync::reclaim;
    // SAFETY: `geteuid` takes no arguments, touches no memory and cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        writeln!(std::io::stderr(), "reclaim runs as root, through sudo").ok();
        return ExitCode::from(1);
    }
    let result = reclaim::lock().and_then(|_lock| reclaim::run(keep));
    match result {
        Ok(report) => {
            writeln!(std::io::stdout(), "{}", report.json()).ok();
            ExitCode::SUCCESS
        }
        Err(error) => {
            writeln!(
                std::io::stdout(),
                "{}",
                serde_json::json!({ "error": error })
            )
            .ok();
            ExitCode::from(1)
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn reclaim(_: &BTreeSet<String>) -> ExitCode {
    writeln!(std::io::stderr(), "only macOS has ColorSync").ok();
    ExitCode::from(1)
}
