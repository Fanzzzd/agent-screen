//! A crash and the card about it at the next launch (issue #379).
//!
//! The panic hook writes a crash record beside the app's state: the
//! version, the time, the panic's message and place, and its backtrace
//! trimmed to Agent Screen's own frames. A launch also leaves a running
//! marker that a clean quit removes. At the next launch a crash record, or
//! a marker whose process is gone, means the app quit unexpectedly: a card
//! says so once, with Report… and Dismiss. Report… puts the crash on the
//! Bug Report Card, redacted as `report_issue` redacts, for the user to
//! review before anything is sent.

#[cfg(not(test))]
use crate::prelude::*;
use crate::report::{Draft, Facts, Redactor, Report, Reproducible, prepare};
use serde_json::{Value, json};

/// The most frames a record keeps.
pub const MAX_FRAMES: usize = 24;
/// The most characters of the panic's message a record keeps.
pub const MAX_MESSAGE: usize = 500;

/// How the app quit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The panic hook ran.
    Panic,
    /// The running marker stayed and its process is gone: a signal, or an
    /// abort past the panic hook.
    Unclean,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Panic => "panic",
            Self::Unclean => "unclean",
        }
    }
}

/// What a crash leaves for the next launch. No user text: the message is
/// the panic's, and the frames and place are compiled names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub kind: Kind,
    /// The crashed build's version, which may be older than the next
    /// launch's after an update.
    pub version: String,
    /// Milliseconds since 1970.
    pub time_ms: u64,
    pub pid: u32,
    pub message: String,
    /// `file:line:column` from the source tree, never a home folder.
    pub location: String,
    /// Function names, outermost last, panic machinery left out.
    pub frames: Vec<String>,
    /// The card showed it at a launch: the next launch drops it.
    pub shown: bool,
}

impl Record {
    /// A panic's record, as the hook writes it.
    pub fn panic(
        version: &str,
        time_ms: u64,
        pid: u32,
        message: &str,
        location: Option<(&str, u32, u32)>,
        backtrace: &str,
    ) -> Self {
        Self {
            kind: Kind::Panic,
            version: version.into(),
            time_ms,
            pid,
            message: message.chars().take(MAX_MESSAGE).collect(),
            location: location
                .map(|(file, line, column)| format!("{}:{line}:{column}", source_path(file)))
                .unwrap_or_default(),
            frames: trim_backtrace(backtrace),
            shown: false,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind.as_str(),
            "version": self.version,
            "time": self.time_ms,
            "pid": self.pid,
            "message": self.message,
            "location": self.location,
            "frames": self.frames,
            "shown": self.shown,
        })
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(String::from);
        Some(Self {
            kind: match value.get("kind")?.as_str()? {
                "panic" => Kind::Panic,
                "unclean" => Kind::Unclean,
                _ => return None,
            },
            version: text("version")?,
            time_ms: value.get("time").and_then(Value::as_u64).unwrap_or(0),
            pid: value
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|pid| u32::try_from(pid).ok())
                .unwrap_or(0),
            message: text("message").unwrap_or_default(),
            location: text("location").unwrap_or_default(),
            frames: value
                .get("frames")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .take(MAX_FRAMES)
                .map(String::from)
                .collect(),
            shown: value.get("shown").and_then(Value::as_bool).unwrap_or(false),
        })
    }
}

/// What a launch leaves until it quits cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    pub pid: u32,
    pub version: String,
    pub started_ms: u64,
    /// The Mac's boot session (`kern.bootsessionuuid`), fixed for a boot
    /// whatever the clock does; empty when unknown.
    pub boot: String,
    /// When the process started, in microseconds since 1970, as
    /// `process::identity` says; 0 when unknown.
    pub start_us: u64,
}

impl Marker {
    pub fn to_json(&self) -> Value {
        json!({
            "pid": self.pid,
            "version": self.version,
            "started": self.started_ms,
            "boot": self.boot,
            "startUs": self.start_us,
        })
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            pid: u32::try_from(value.get("pid")?.as_u64()?).ok()?,
            version: value.get("version")?.as_str()?.into(),
            started_ms: value.get("started").and_then(Value::as_u64).unwrap_or(0),
            boot: value
                .get("boot")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
            start_us: value.get("startUs").and_then(Value::as_u64).unwrap_or(0),
        })
    }

    /// Whether the marker was left in the Mac's current boot. One from an
    /// earlier boot was left by a restart or a shutdown, which may end the
    /// app without its quit hook: not a crash. Unknown boots count as this
    /// one.
    pub fn from_this_boot(&self, boot: &str) -> bool {
        self.boot.is_empty() || boot.is_empty() || self.boot == boot
    }
}

/// What a launch does about the last one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    /// The crash the card offers, written back to disk when it is new.
    pub show: Option<Record>,
    /// Remove the record on disk: the card showed it at an earlier launch
    /// and the user left it.
    pub drop_record: bool,
}

/// The last launch, from the record and the marker it left. `alive` says
/// whether the marker's process still runs as Agent Screen. A record the
/// card showed once goes; a new one shows. Without a record, a marker of a
/// process that is gone is an unclean exit, of the marker's version, at
/// `now_ms`. A clean quit removed its marker, so a normal quit, an
/// install's quit and a Sparkle update show nothing.
pub fn at_launch(
    record: Option<Record>,
    marker: Option<&Marker>,
    own_pid: u32,
    alive: bool,
    now_ms: u64,
) -> Launch {
    let mut launch = Launch {
        show: None,
        drop_record: false,
    };
    match record {
        Some(record) if !record.shown => {
            launch.show = Some(record);
            return launch;
        }
        Some(_) => launch.drop_record = true,
        None => {}
    }
    if let Some(marker) = marker.filter(|m| m.pid != own_pid && !alive) {
        launch.show = Some(Record {
            kind: Kind::Unclean,
            version: marker.version.clone(),
            time_ms: now_ms,
            pid: marker.pid,
            message: String::new(),
            location: String::new(),
            frames: Vec::new(),
            shown: false,
        });
    }
    launch
}

/// A source file's path as the report shows it: from the repository, a
/// crate's folder or the standard library, never the folder it was built
/// in, which names the builder's home.
pub fn source_path(file: &str) -> String {
    let parts: Vec<&str> = file.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    if !file.starts_with('/') && !file.contains(':') && !parts.contains(&"..") {
        return parts.join("/");
    }
    // A crate from the registry: `…/registry/src/<index>/<crate>/…`.
    if let Some(at) = parts.iter().position(|p| *p == "registry")
        && parts.get(at + 1) == Some(&"src")
        && parts.len() > at + 3
    {
        return parts[at + 3..].join("/");
    }
    // A git dependency: `…/git/checkouts/<repo>/<commit>/…`.
    if let Some(at) = parts.iter().position(|p| *p == "checkouts")
        && parts.len() > at + 3
    {
        let mut kept = vec![parts[at + 1]];
        kept.extend(&parts[at + 3..]);
        return kept.join("/");
    }
    // The standard library: `/rustc/<hash>/library/…`.
    if let Some(at) = parts.iter().position(|p| *p == "library") {
        return parts[at..].join("/");
    }
    // The repository's own crates.
    if let Some(at) = parts.iter().rposition(|p| *p == "apps" || *p == "crates") {
        return parts[at..].join("/");
    }
    let keep = parts.len().saturating_sub(2);
    parts[keep..].join("/")
}

/// Frames that raise a panic and run its hook, above the panicking code.
fn raising(name: &str) -> bool {
    [
        "std::panicking::",
        "core::panicking::",
        "rust_begin_unwind",
        "__rustc::",
        "std::sys::backtrace::__rust_end_short_backtrace",
        "core::option::unwrap_failed",
        "core::option::expect_failed",
        "core::result::unwrap_failed",
    ]
    .iter()
    .any(|m| name.starts_with(m))
}

/// Frames of the runtime that starts `main`, below Agent Screen's own.
fn runtime(name: &str) -> bool {
    name.starts_with("std::rt::")
        || name.starts_with("std::sys::backtrace::__rust_begin_short_backtrace")
}

/// The function names of a `std::backtrace::Backtrace`'s text, without
/// file paths: from the frame that panicked, past the hook and the
/// frames that raised the panic, down to the runtime that started `main`,
/// at most `MAX_FRAMES`.
pub fn trim_backtrace(text: &str) -> Vec<String> {
    let names: Vec<String> = text
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let (number, name) = line.split_once(": ")?;
            number.parse::<u32>().ok()?;
            Some(strip_hash(name.trim()).to_string())
        })
        .collect();
    // The first run of raising frames ends where the panicking code starts.
    let start = names.iter().position(|n| raising(n)).map_or(0, |first| {
        names[first..]
            .iter()
            .position(|n| !raising(n))
            .map_or(names.len(), |rest| first + rest)
    });
    names
        .into_iter()
        .skip(start)
        .take_while(|n| !runtime(n))
        .filter(|n| !n.is_empty() && n != "<unknown>")
        .take(MAX_FRAMES)
        .collect()
}

/// A symbol without its `::h0123456789abcdef` hash.
fn strip_hash(name: &str) -> &str {
    match name.rsplit_once("::h") {
        Some((head, hash)) if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => {
            head
        }
        _ => name,
    }
}

/// The report's title: what the user and the issue list read.
pub fn title(record: &Record) -> String {
    match record.kind {
        Kind::Panic if !record.location.is_empty() => {
            format!(
                "Agent Screen quit unexpectedly: panic at {}",
                file_name(&record.location)
            )
        }
        Kind::Panic => "Agent Screen quit unexpectedly: panic".into(),
        Kind::Unclean => "Agent Screen quit unexpectedly".into(),
    }
}

/// `debug.rs:409` of `apps/macos/src/control/debug.rs:409:17`.
fn file_name(location: &str) -> String {
    let file = location.rsplit('/').next().unwrap_or(location);
    let mut parts = file.splitn(3, ':');
    match (parts.next(), parts.next()) {
        (Some(name), Some(line)) => format!("{name}:{line}"),
        (Some(name), None) => name.into(),
        _ => file.into(),
    }
}

/// The crash as a bug report, redacted as `report_issue` redacts: the
/// panic's message goes through `redactor`, and the title, place and
/// frames, compiled names with no user text, are added after. Its fingerprint
/// hashes the place, numbers folded, so one crash from two Macs or two
/// versions has the same one.
pub fn report(record: &Record, facts: &Facts, redactor: &Redactor) -> Report {
    let actual = match record.kind {
        Kind::Panic => "Agent Screen panicked and quit.".to_string(),
        Kind::Unclean => "Agent Screen quit without a clean quit and without a panic: a signal, a kill, or an abort past the panic hook. Nothing records why.".to_string(),
    };
    let draft = Draft {
        title: title(record),
        steps: Vec::new(),
        expected: "Agent Screen keeps running until the user quits it.".into(),
        actual,
        reproducible: Reproducible::Unknown,
        tool: None,
        error: (!record.message.is_empty()).then(|| record.message.clone()),
    };
    let mut report = prepare(&draft, facts, redactor);
    // Compiled names, which redaction would take for file names.
    report.title = title(record);
    report.fingerprint = crate::report::fingerprint(
        None,
        Some(&format!("{} {}", record.kind.as_str(), record.location)),
        &report.title,
    );
    let place: String = [
        (!record.location.is_empty()).then(|| format!("\n\nWhere: `{}`", record.location)),
        (!record.frames.is_empty()).then(|| {
            format!(
                "\n\nBacktrace, panic machinery left out:\n\n```text\n{}\n```",
                record.frames.join("\n")
            )
        }),
    ]
    .into_iter()
    .flatten()
    .collect();
    let fingerprint = report.fingerprint.clone();
    for field in &mut report.fields {
        match field.id {
            "actual" => field.text.push_str(&place),
            "agent" => field.text = "Agent Screen itself, after a crash".into(),
            "steps" => {
                field.text = "unknown: Agent Screen reported this itself at its next launch".into();
            }
            "more" => {
                field.text = format!(
                    "Filed from Agent Screen's crash card at its next launch. Crashed version: {}. Report fingerprint: {fingerprint}",
                    record.version
                );
            }
            _ => {}
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As a main-thread panic in a GPUI task prints it, shortened.
    const BACKTRACE: &str = "   0: std::backtrace_rs::backtrace::libunwind::trace
             at /rustc/abc/library/std/src/../../backtrace/src/backtrace/libunwind.rs:117:9
   1: <std::backtrace::Backtrace>::create
   2: AgentScreen::main::{closure#1}
             at ./apps/macos/src/main.rs:552:13
   3: <alloc::boxed::Box<dyn for<'a, 'b> core::ops::function::Fn<(&'a std::panic::PanicHookInfo<'b>,)>>>::call
   4: std::panicking::panic_with_hook
   5: std::panicking::panic_handler::{closure#0}
   6: std::sys::backtrace::__rust_end_short_backtrace::<std::panicking::panic_handler::{closure#0}, !>
   7: __rustc::rust_begin_unwind
   8: core::panicking::panic_fmt
   9: AgentScreen::control::debug::handle::{closure#0}::h0123456789abcdef
             at ./apps/macos/src/control/debug.rs:409:17
  10: gpui_platform_apple::dispatcher::trampoline
  11: <unknown>
  12: AgentScreen::main
  13: std::sys::backtrace::__rust_begin_short_backtrace::<fn(), ()>
  14: std::rt::lang_start::<()>::{closure#0}
  15: std::panicking::catch_unwind::do_call
  16: std::panic::catch_unwind
  17: std::rt::lang_start_internal
  18: _main";

    fn record() -> Record {
        Record::panic(
            "0.1.48",
            1_000,
            42,
            "debugPanic",
            Some(("apps/macos/src/control/debug.rs", 409, 17)),
            BACKTRACE,
        )
    }

    #[test]
    fn the_backtrace_keeps_the_panicking_code_and_no_paths() {
        assert_eq!(
            trim_backtrace(BACKTRACE),
            [
                "AgentScreen::control::debug::handle::{closure#0}",
                "gpui_platform_apple::dispatcher::trampoline",
                "AgentScreen::main",
            ]
        );
        let long = (0..100)
            .map(|i| format!("{i}: frame{i}\n"))
            .collect::<Vec<_>>()
            .concat();
        assert_eq!(trim_backtrace(&long).len(), MAX_FRAMES);
        assert!(trim_backtrace("no frames here").is_empty());
    }

    #[test]
    fn a_place_never_names_the_builders_home() {
        assert_eq!(
            source_path("apps/macos/src/control/debug.rs"),
            "apps/macos/src/control/debug.rs"
        );
        assert_eq!(
            source_path(
                "/Users/alice/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tokio-1.40.0/src/runtime/park.rs"
            ),
            "tokio-1.40.0/src/runtime/park.rs"
        );
        assert_eq!(
            source_path(
                "/Users/alice/.cargo/git/checkouts/gpui-a1b2/c3d4e5/crates/gpui/src/app.rs"
            ),
            "gpui-a1b2/crates/gpui/src/app.rs"
        );
        assert_eq!(
            source_path(
                "/rustc/90b35a6239c3d8bdabc530a6a0816f7ff89a0aaf/library/core/src/option.rs"
            ),
            "library/core/src/option.rs"
        );
        assert_eq!(
            source_path("/Users/alice/code/agent-screen/crates/model/src/crash.rs"),
            "crates/model/src/crash.rs"
        );
        assert_eq!(
            source_path("/Users/alice/secret/thing.rs"),
            "secret/thing.rs"
        );
        assert_eq!(source_path("../../alice/x.rs"), "alice/x.rs");
        assert!(!record().location.contains("alice"));
    }

    #[test]
    fn a_record_survives_its_file() {
        let r = record();
        assert_eq!(Record::from_json(&r.to_json()), Some(r.clone()));
        assert_eq!(r.location, "apps/macos/src/control/debug.rs:409:17");
        assert_eq!(
            Record::from_json(&json!({ "kind": "other", "version": "1" })),
            None
        );
        let long = Record::panic("1", 0, 1, &"x".repeat(2000), None, "");
        assert_eq!(long.message.chars().count(), MAX_MESSAGE);
        let m = Marker {
            pid: 7,
            version: "0.1.48".into(),
            started_ms: 5,
            boot: "B1".into(),
            start_us: 9,
        };
        assert_eq!(Marker::from_json(&m.to_json()), Some(m));
    }

    #[test]
    fn a_new_record_shows_once() {
        let launch = at_launch(Some(record()), None, 99, false, 2_000);
        assert_eq!(launch.show, Some(record()));
        assert!(!launch.drop_record);
        // Shown at a launch and left: the next launch drops it.
        let shown = Record {
            shown: true,
            ..record()
        };
        let launch = at_launch(Some(shown), None, 99, false, 2_000);
        assert_eq!(launch.show, None);
        assert!(launch.drop_record);
    }

    #[test]
    fn a_clean_quit_shows_nothing() {
        // A normal quit, an install's quit and a Sparkle update removed
        // the marker.
        assert_eq!(
            at_launch(None, None, 99, false, 2_000),
            Launch {
                show: None,
                drop_record: false
            }
        );
    }

    #[test]
    fn a_marker_from_an_earlier_boot_is_a_restart_not_a_crash() {
        let marker = |boot: &str| Marker {
            pid: 42,
            version: "0.1.48".into(),
            started_ms: 1,
            boot: boot.into(),
            start_us: 0,
        };
        assert!(marker("B1").from_this_boot("B1"));
        assert!(!marker("B1").from_this_boot("B2"));
        // Unknown on either side: counted as this boot.
        assert!(marker("").from_this_boot("B2"));
        assert!(marker("B1").from_this_boot(""));
    }

    #[test]
    fn a_marker_left_by_a_dead_process_is_an_unclean_exit() {
        let marker = Marker {
            pid: 42,
            version: "0.1.47".into(),
            started_ms: 1,
            boot: String::new(),
            start_us: 0,
        };
        let launch = at_launch(None, Some(&marker), 99, false, 2_000);
        let shown = launch.show.expect("an unclean exit");
        assert_eq!(shown.kind, Kind::Unclean);
        assert_eq!(shown.version, "0.1.47");
        assert_eq!(shown.time_ms, 2_000);
        // Still running, or our own: no crash.
        assert_eq!(at_launch(None, Some(&marker), 99, true, 2_000).show, None);
        assert_eq!(at_launch(None, Some(&marker), 42, false, 2_000).show, None);
        // A panic's record wins over the marker it also left.
        let launch = at_launch(Some(record()), Some(&marker), 99, false, 2_000);
        assert_eq!(launch.show.map(|r| r.kind), Some(Kind::Panic));
        // A shown record goes, and the marker still counts.
        let old = Record {
            shown: true,
            ..record()
        };
        let launch = at_launch(Some(old), Some(&marker), 99, false, 2_000);
        assert!(launch.drop_record);
        assert_eq!(launch.show.map(|r| r.kind), Some(Kind::Unclean));
    }

    fn facts() -> Facts {
        Facts {
            version: "0.1.48".into(),
            diagnostics: json!({ "build": { "package_version": "0.1.48" } }),
            ..Facts::default()
        }
    }

    #[test]
    fn the_report_redacts_the_message_and_keeps_the_place() {
        let r = Record {
            message: "called unwrap on \"Taxes 2025\" at /Users/alice/Documents/x.txt".into(),
            ..record()
        };
        let redactor = Redactor::new(Vec::<String>::new(), Vec::<String>::new())
            .with_private(["alice".to_string()]);
        let report = report(&r, &facts(), &redactor);
        let body = report.body();
        assert!(!body.contains("Taxes"), "{body}");
        assert!(!body.contains("alice"), "{body}");
        assert!(
            body.contains("apps/macos/src/control/debug.rs:409:17"),
            "{body}"
        );
        assert!(
            body.contains("AgentScreen::control::debug::handle::{closure#0}"),
            "{body}"
        );
        assert_eq!(
            report.title,
            "Agent Screen quit unexpectedly: panic at debug.rs:409"
        );
        assert!(report.field("more").unwrap().contains("crash card"));
        assert!(!report.field("more").unwrap().contains("report_issue"));
    }

    #[test]
    fn one_crash_has_one_fingerprint_across_versions() {
        let redactor = Redactor::new(Vec::<String>::new(), Vec::<String>::new());
        let a = report(&record(), &facts(), &redactor);
        let moved = Record {
            location: "apps/macos/src/control/debug.rs:412:17".into(),
            version: "0.1.49".into(),
            ..record()
        };
        let b = report(&moved, &facts(), &redactor);
        assert_eq!(a.fingerprint, b.fingerprint);
        assert!(a.fingerprint.starts_with("agentscreen-"));
        let unclean = at_launch(
            None,
            Some(&Marker {
                pid: 1,
                version: "1".into(),
                started_ms: 0,
                boot: String::new(),
                start_us: 0,
            }),
            2,
            false,
            0,
        )
        .show
        .unwrap();
        let c = report(&unclean, &facts(), &redactor);
        assert_ne!(a.fingerprint, c.fingerprint);
        assert_eq!(c.title, "Agent Screen quit unexpectedly");
    }
}
