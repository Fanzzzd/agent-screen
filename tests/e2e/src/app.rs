use crate::fixtures::modified;
use crate::{
    Control, command, env_is, json, osa, out, pid_of, root, sh, sh_lenient, sign_step, sleep_ms,
};
use anyhow::{Context, Result, bail};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

/// `AGENTSCREEN_INSTANCE=e2e` talks to a test app beside the user's, on its
/// own socket.
pub fn instance() -> Option<String> {
    std::env::var("AGENTSCREEN_INSTANCE")
        .ok()
        .filter(|s| !s.is_empty())
}

/// The debug app's socket. A build in the "Agent Screen Dev" bundle is the
/// `dev` instance unless `AGENTSCREEN_INSTANCE` names another.
pub fn socket_path() -> PathBuf {
    socket_of(Some(&instance().unwrap_or_else(|| "dev".into())))
}

/// The socket of an instance; `None` is the installed app's, and that of
/// any bundle not named "Agent Screen Dev", such as the ungranted copy.
pub fn socket_of(instance: Option<&str>) -> PathBuf {
    let name = match instance {
        Some(i) => format!("control-{i}.sock"),
        None => "control.sock".into(),
    };
    dirs::data_dir()
        .unwrap_or_default()
        .join("Agent Screen")
        .join(name)
}

pub fn debug_app() -> PathBuf {
    root().join("target/Agent Screen Dev.app")
}

pub const INSTALLED_APP: &str = "/Applications/Agent Screen.app";

/// The pid of this checkout's debug app. Other checkouts' debug apps and
/// `AgentScreen mcp` processes share its name, so the whole command line
/// must match.
pub fn debug_pid() -> Option<u32> {
    sh_lenient("/usr/bin/pgrep", &["-fx", &binary_of(&debug_app())])
        .lines()
        .next()
        .and_then(|p| p.parse().ok())
}

pub fn claim_path(pid: u32) -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join("Library/Application Support/AeroSpace/claims")
        .join(format!("{pid}.json"))
}

pub fn binary_of(app: &Path) -> String {
    format!("{}/Contents/MacOS/AgentScreen", app.display())
}

/// A normal quit hands each display's windows back; a kill leaves them to
/// macOS, which moves them onto the user's screen.
pub fn stop_app(app: &Path) {
    let binary = binary_of(app);
    if pid_of(&binary).is_none() {
        return;
    }
    osa(&format!("tell application \"{}\" to quit", app.display()));
    for _ in 0..40 {
        if pid_of(&binary).is_none() {
            break;
        }
        sleep_ms(100);
    }
}

pub fn listening() -> bool {
    listening_at(&socket_path())
}

fn listening_at(socket: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(socket).is_ok()
}

fn wait_for_test_app(child: &mut Child, socket: &Path, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            bail!("the test app exited before opening its control socket ({status})");
        }
        if listening_at(socket) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            child.kill().context("stop the unresponsive test app")?;
            child.wait()?;
            bail!(
                "the test app did not open {} within {timeout:?}",
                socket.display()
            );
        }
        sleep_ms(250);
    }
}

fn wait_listening_at(socket: &Path) -> bool {
    for _ in 0..60 {
        if listening_at(socket) {
            return true;
        }
        sleep_ms(250);
    }
    false
}

/// Build the debug bundle unconditionally, once per process. `suite` calls
/// this directly so an inherited `AGENTSCREEN_E2E_PREBUILT=1` in the caller's
/// shell never skips building fresh sources.
pub fn build_debug_bundle() -> Result<()> {
    static BUILT: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    BUILT
        .get_or_init(|| {
            sign_step(
                "building the test app, you can keep working",
                "正在编译测试 app，可以继续操作",
            );
            sh(root().join("apps/macos/scripts/bundle.sh"), &["debug"])
                .map(|_| ())
                .map_err(|e| format!("{e:#}"))
        })
        .clone()
        .map_err(|e| anyhow::anyhow!(e))
}

/// Build the debug bundle, once per process: `run` builds it before the
/// countdown, and starting the app later reuses that build. When `suite`
/// already built the bundle for the whole run (`AGENTSCREEN_E2E_PREBUILT=1`)
/// and the binary is present, child scripts skip rebuilding it.
pub fn bundle_debug() -> Result<()> {
    if env_is("AGENTSCREEN_E2E_PREBUILT", "1") && Path::new(&binary_of(&debug_app())).is_file() {
        return Ok(());
    }
    build_debug_bundle()
}

/// Start the debug app's binary. Started from here, it borrows this
/// terminal's privacy grants. `E2E_LOG=FILE` keeps its log.
fn spawn_debug(env: &[(&str, &str)]) -> Result<Child> {
    let (stdout, stderr): (Stdio, Stdio) = match std::env::var("E2E_LOG") {
        Ok(file) => {
            let log = fs_err::File::create(file)?.into_file();
            (log.try_clone()?.into(), log.into())
        }
        Err(_) => (Stdio::null(), Stdio::null()),
    };
    sign_step("starting the test app", "正在启动测试 app");
    // Its own process group, so Ctrl-C on a script leaves it running.
    command(binary_of(&debug_app()))
        .env_remove("ELECTRON_RUN_AS_NODE")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .process_group(0)
        .spawn()
        .context("launch the debug app")
}

/// Build the debug bundle and run it in place of the installed app.
pub fn start_debug_app(env: &[(&str, &str)]) -> Result<()> {
    bundle_debug()?;
    stop_app(Path::new(INSTALLED_APP));
    stop_app(&debug_app());
    let _app = spawn_debug(env)?;
    wait_listening_at(&socket_path());
    Ok(())
}

pub fn stop_debug_app() {
    stop_app(&debug_app());
}

/// How long the test app waits before it counts the user idle and tidies
/// with Spares. Never, unless a script asks: a Spare made mid-script moves
/// displays under it.
const DEFAULT_IDLE_SECS: &str = "1000000";

fn idle_secs_of(env: &[(&str, &str)]) -> String {
    env.iter()
        .find(|(k, _)| *k == "AGENTSCREEN_IDLE_SECS")
        .map_or(DEFAULT_IDLE_SECS, |(_, v)| v)
        .to_string()
}

/// `env` with `AGENTSCREEN_IDLE_SECS` set, and `AGENTSCREEN_TEST_UC_PEER`
/// `none` unless the script sets it: Auto then keeps the e2e instance's
/// side whatever Universal Control has stored on this Mac (ADR 0026).
fn with_idle_secs(env: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = env
        .iter()
        .filter(|(k, _)| *k != "AGENTSCREEN_IDLE_SECS")
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    all.push(("AGENTSCREEN_IDLE_SECS".into(), idle_secs_of(env)));
    if !env.iter().any(|(k, _)| *k == "AGENTSCREEN_TEST_UC_PEER") {
        all.push(("AGENTSCREEN_TEST_UC_PEER".into(), "none".into()));
    }
    all
}

/// Where `start_test_app` notes the env it started the instance with.
fn env_marker() -> PathBuf {
    let mut p = socket_path().into_os_string();
    p.push(".env");
    PathBuf::from(p)
}

/// The marker for the app process `pid` started with `env`: the pid and
/// the env as the process gets it (the last value of a key wins, as with
/// `Command::envs`), as JSON so no value can pass for another.
fn env_note(pid: u32, env: &[(String, String)]) -> String {
    let env: std::collections::BTreeMap<&str, &str> =
        env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    json!({ "pid": pid, "env": env }).to_string()
}

/// Whether the running test app is the one the marker names, started with
/// `env`.
fn started_with(env: &[(String, String)]) -> bool {
    let Some(pid) = debug_pid() else {
        return false;
    };
    fs_err::read_to_string(env_marker()).is_ok_and(|note| note == env_note(pid, env))
}

/// The debug app as a second instance beside the user's Agent Screen, which
/// keeps running with its displays. Needs `AGENTSCREEN_INSTANCE`. Agent-side
/// tests run this way at any time: their input goes to app processes, not
/// to the user's pointer and keyboard.
///
/// The app starts with `AGENTSCREEN_IDLE_SECS=1000000` unless `env` sets it,
/// so the idle tidy never moves displays mid-script. A running instance is
/// kept only when the marker beside its socket shows it started with this
/// very env, and is current and the process the marker names; otherwise it
/// is restarted, and a quit that fails stops the script. The marker is
/// written once the new instance listens, and removed before any stop or
/// start.
pub fn start_test_app(env: &[(&str, &str)]) -> Result<()> {
    if instance().is_none() {
        bail!("set AGENTSCREEN_INSTANCE to run beside the user's app");
    }
    bundle_debug()?;
    let all = with_idle_secs(env);
    // An instance another checkout left, or this checkout's from before the
    // build, would answer for code the script doesn't test. One started
    // with another env would ignore the script's: the idle tidy's Spares
    // would move displays mid-script, or never come for a script that tests
    // them. Scripts run one at a time under the shared lock, so none is
    // using it.
    if listening() {
        if current_instance() && started_with(&all) {
            return Ok(());
        }
        fs_err::remove_file(env_marker()).ok();
        stop_test_app();
        if listening() {
            bail!("the running test app didn't quit, so the script's build and env can't apply");
        }
    }
    fs_err::remove_file(env_marker()).ok();
    let envs: Vec<(&str, &str)> = all.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let mut app = spawn_debug(&envs)?;
    wait_for_test_app(&mut app, &socket_path(), Duration::from_secs(45))?;
    fs_err::write(env_marker(), env_note(app.id(), &all)).context("note the test app's env")?;
    Ok(())
}

/// Whether the running debug app is this checkout's, started after its
/// binary was last built.
fn current_instance() -> bool {
    let Some(pid) = debug_pid() else {
        return false;
    };
    let built = modified(Path::new(&binary_of(&debug_app())))
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    match (started_at(pid), built) {
        (Some(started), Some(built)) => started >= built,
        _ => false,
    }
}

/// When process `pid` started, in seconds since 1970.
fn started_at(pid: u32) -> Option<u64> {
    let start = sh_lenient("/bin/ps", &["-o", "lstart=", "-p", &pid.to_string()]);
    sh_lenient(
        "/bin/date",
        &["-j", "-f", "%a %b %d %T %Y", start.trim(), "+%s"],
    )
    .trim()
    .parse()
    .ok()
}

/// With `AGENTSCREEN_INSTANCE`, run `body` in the test app beside the user's,
/// started for it and quit after it; without, in the app that runs.
pub fn in_test_app(body: impl FnOnce() -> Result<()>) -> Result<()> {
    if instance().is_some() {
        start_test_app(&[])?;
    }
    let result = body();
    if instance().is_some() {
        stop_test_app();
    }
    result
}

/// Quit the test instance through its socket; `AppleScript` would find the
/// user's app by bundle id.
pub fn stop_test_app() {
    if !listening() {
        return;
    }
    if let Ok(control) = Control::connect() {
        // The app can quit before it answers; the loop below waits either way.
        control.send("debugQuit", json!({})).ok();
    }
    for _ in 0..50 {
        if !listening() {
            break;
        }
        sleep_ms(100);
    }
}

/// Start a copy under another bundle id, so it has no privacy grants.
pub fn start_ungranted_app() -> Result<PathBuf> {
    bundle_debug()?;
    let copy = out().join("Ungranted.app");
    let copy_str = copy.to_str().expect("e2e paths are valid UTF-8");
    sh("/bin/rm", &["-rf", copy_str])?;
    sh(
        "/usr/bin/ditto",
        &[
            debug_app().to_str().expect("e2e paths are valid UTF-8"),
            copy_str,
        ],
    )?;
    sh(
        "/usr/libexec/PlistBuddy",
        &[
            "-c",
            "Set :CFBundleIdentifier app.agentscreen.e2e-ungranted",
            &format!("{copy_str}/Contents/Info.plist"),
        ],
    )?;
    let identity = sh(
        "/bin/sh",
        &[
            "-c",
            "security find-identity -v -p codesigning | awk -F'\"' '/Apple Development/ { print $2; exit }'",
        ],
    )?;
    let identity = if identity.is_empty() { "-" } else { &identity };
    sh(
        "/usr/bin/codesign",
        &["--force", "--sign", identity, copy_str],
    )?;
    // Each run starts with no grants and no entries in the lists.
    sh_lenient(
        "/usr/bin/tccutil",
        &["reset", "All", "app.agentscreen.e2e-ungranted"],
    );
    stop_app(Path::new(INSTALLED_APP));
    stop_app(&debug_app());
    // Opened by launchd, it answers for itself instead of borrowing ours.
    // Run on the `e2e` instance so `debugShow` (`Reach::E2e`) answers without
    // touching the user's default instance socket.
    sh(
        "/usr/bin/open",
        &["-n", "--env", "AGENTSCREEN_INSTANCE=e2e", copy_str],
    )?;
    wait_listening_at(&socket_of(Some("e2e")));
    Ok(copy)
}

pub fn reopen_installed() {
    if Path::new(INSTALLED_APP).exists() {
        sh_lenient("/usr/bin/open", &[INSTALLED_APP]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_reports_an_early_exit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut child = command("/usr/bin/false").spawn()?;
        let err = wait_for_test_app(
            &mut child,
            &dir.path().join("app.sock"),
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(err.to_string().contains("exited before"));
        Ok(())
    }

    #[test]
    fn startup_timeout_reaps_the_child() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut child = command("/bin/sleep").arg("10").spawn()?;
        let err = wait_for_test_app(&mut child, &dir.path().join("app.sock"), Duration::ZERO)
            .unwrap_err();
        assert!(err.to_string().contains("did not open"));
        assert!(child.try_wait()?.is_some());
        Ok(())
    }
}
