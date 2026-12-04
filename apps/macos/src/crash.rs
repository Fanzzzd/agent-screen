//! The crash record and the running marker, per instance in the state
//! folder (issue #379, `agent_screen_model::crash`): `crash-<instance>.json`,
//! which the panic hook writes, and `running-<instance>.json`, which a
//! launch writes and a clean quit removes. The next launch reads both and
//! offers the crash on the crash card.

use agent_screen_model::crash::{self as model, Marker, Record};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

/// The crash the card offers, until Report… or Dismiss.
static PENDING: Mutex<Option<Record>> = Mutex::new(None);

fn file(name: &str) -> PathBuf {
    let instance = agent_screen_mcp::endpoint::instance().unwrap_or_else(|| "default".into());
    agent_screen_mcp::endpoint::state_dir().join(format!("{name}-{instance}.json"))
}

fn record_path() -> PathBuf {
    file("crash")
}

fn marker_path() -> PathBuf {
    file("running")
}

fn now_ms() -> u64 {
    crate::reports::now_ms()
}

fn read(path: &PathBuf) -> Option<serde_json::Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn write(path: &PathBuf, value: &serde_json::Value) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(error) = std::fs::write(path, value.to_string()) {
        log::warn!("crash: {}: {error}", path.display());
    }
}

/// In the panic hook, before anything that can fail: the record of this
/// panic, with `backtrace` as `Backtrace` prints it.
pub fn write_panic(info: &std::panic::PanicHookInfo<'_>, backtrace: &str) {
    let payload = info.payload();
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("");
    let location = info.location().map(|l| (l.file(), l.line(), l.column()));
    let record = Record::panic(
        env!("CARGO_PKG_VERSION"),
        now_ms(),
        std::process::id(),
        message,
        location,
        backtrace,
    );
    let path = record_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, record.to_json().to_string());
}

/// A panic off the main thread the app lived through: it didn't quit, so
/// the crash it offers, if any, is the one from before.
pub fn lived_on() {
    match PENDING.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(earlier) => write(&record_path(), &earlier.to_json()),
        None => {
            let _ = std::fs::remove_file(record_path());
        }
    }
}

/// Whether process `pid` runs Agent Screen.
fn runs_agent_screen(pid: u32) -> bool {
    agent_screen_mcp::process::identity(i64::from(pid))
        .is_some_and(|i| i.executable.ends_with("/AgentScreen"))
}

/// At launch, once this app owns the instance: what the last launch left,
/// and this launch's marker. A process that crashed past the panic hook
/// lingers while macOS writes its crash report, so a marker's process that
/// still runs gets up to 5 s to go.
pub fn at_launch() {
    let own = std::process::id();
    let record = read(&record_path()).and_then(|v| Record::from_json(&v));
    let marker = read(&marker_path()).and_then(|v| Marker::from_json(&v));
    let alive = marker.as_ref().is_some_and(|m| {
        m.pid != own
            && record.is_none()
            && (0..50).all(|_| {
                let alive = runs_agent_screen(m.pid);
                if alive {
                    std::thread::sleep(Duration::from_millis(100));
                }
                alive
            })
    });
    let launch = model::at_launch(record, marker.as_ref(), own, alive, now_ms());
    if launch.drop_record {
        log::info!("crash: the card showed the last crash at an earlier launch; dropped");
        let _ = std::fs::remove_file(record_path());
    }
    if let Some(record) = &launch.show {
        log::info!(
            "crash: the last launch quit unexpectedly ({:?}, version {}); the crash card offers a report",
            record.kind,
            record.version
        );
        write(&record_path(), &record.to_json());
    }
    write(
        &marker_path(),
        &Marker {
            pid: own,
            version: env!("CARGO_PKG_VERSION").into(),
            started_ms: now_ms(),
        }
        .to_json(),
    );
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = launch.show;
}

/// The crash the card offers.
pub fn pending() -> Option<Record> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The card showed the crash: a launch after this one drops it.
pub fn mark_shown() {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(record) = pending.as_mut().filter(|r| !r.shown) {
        record.shown = true;
        write(&record_path(), &record.to_json());
    }
}

/// Report… or Dismiss: the record goes.
pub fn resolve() {
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
    let _ = std::fs::remove_file(record_path());
}

/// A clean quit: the next launch finds no marker. Another launch's marker
/// stays.
pub fn clean_quit() {
    let path = marker_path();
    let own = read(&path)
        .and_then(|v| Marker::from_json(&v))
        .is_some_and(|m| m.pid == std::process::id());
    if own {
        let _ = std::fs::remove_file(path);
    }
}

/// The crash as the Bug Report Card's report: version, diagnostics and
/// the record, redacted as `report_issue` redacts. Runs `id` and `scutil`
/// (`reports::who`), so call it off the main thread.
pub fn filing(record: &Record, aerospace: bool) -> agent_screen_model::report::Filing {
    use agent_screen_model::report::{self as report_model, Facts, Filing, Redactor};
    let build = agent_screen_mcp::diagnostics::build_identity(env!("CARGO_PKG_VERSION"));
    // The running build's revision says nothing of an older crashed one.
    let same = record.version == build.package_version;
    let facts = Facts {
        version: record.version.clone(),
        revision: build.git_revision.filter(|_| same),
        dirty: build.dirty.filter(|_| same),
        macos: Some(crate::reports::macos_version()),
        client: None,
        client_version: None,
        aerospace: Some(aerospace),
        diagnostics: serde_json::json!({
            "running_app": agent_screen_mcp::diagnostics::app_identity(env!("CARGO_PKG_VERSION")),
            "crashed_version": record.version,
            "crash_kind": format!("{:?}", record.kind),
        }),
        log: Vec::new(),
    };
    let (name, private) = crate::reports::who();
    let mut redactor = Redactor::new(Vec::<String>::new(), agent_screen_mcp::report::tool_names())
        .with_private(private.into_iter().chain(std::env::var("USER").ok()));
    if let Some(name) = name {
        redactor = redactor.with_name(&name);
    }
    let report = model::report(record, &facts, &redactor);
    let (url, _) = report_model::form_url(&report);
    Filing {
        agent: "Agent Screen".into(),
        title: report.title.clone(),
        fingerprint: report.fingerprint.clone(),
        url,
        body: report.review(),
    }
}
