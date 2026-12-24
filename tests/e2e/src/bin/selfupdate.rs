//! A release build updates itself through Sparkle: it finds a newer
//! version in its feed, downloads it, checks its `EdDSA` signature, and
//! holds it while an Agent Display is open; once none is, it installs it
//! and restarts. A newer version published meanwhile replaces the one that
//! waits, so no update stops at a version in between.
//!
//! Copies of this checkout's bundles under their own bundle id, so the
//! user's Agent Screen and its settings stay out of it. The feed on
//! 127.0.0.1 names DMGs signed with the key in `SPARKLE_ED_KEY_FILE`.
//!
//!     AGENTSCREEN_INSTANCE=e2e SPARKLE_ED_KEY_FILE=<private key file> \
//!         cargo e2e selfupdate [-- <case>]
//!
//! Any key does when `SPARKLE_ED_PUBLIC_KEY` holds its public half, which
//! the copies then carry in place of the release's.
//!
//! - `idle`: the release build, as the `updtest` instance, holds 0.0.2 for
//!   a display, moves on to 0.0.3 and installs it once the display ends.
//!   Its restart finds the user's Agent Screen on the default socket and
//!   quits. Builds the release bundle (minutes). 1 display.
//! - `watch`: with no display open, the install watch finds 0.0.3 before it
//!   installs 0.0.2, and installs 0.0.3 by itself. Shows the Update card.
//! - `restart`: Restart to Update with 0.0.2 downloaded and 0.0.3 out goes
//!   straight to 0.0.3. Shows the Update card.
//! - `offline`: Restart to Update installs 0.0.2 when the feed is gone.
//! - `quit`: quitting while 0.0.2 is cancelled neither hangs nor installs
//!   it.
//! - `stuck`: the same with 0.0.2's installer frozen, so that it never
//!   reads the cancellation.
//! - `nightly`: leaving Nightly cancels a downloaded nightly and gets the
//!   release below it, which a quit installs. Shows the Update card once.
//! - `late`: a quit ends the download of a nightly the user left.
//! - `agents`: Restart Anyway with an agent's display up restarts on that
//!   press. 2 displays, one a stage for the card.
//! - `asked`, `joined`, `cancelled`: the Update card follows an update the
//!   user asks for (`selfupdate/asked.rs`).
//!
//! All but `idle` play the user through `debugShow`, which only a debug
//! build answers: the `e2e` instance, from a debug bundle with Sparkle put
//! in. Their updates are stand-ins that do nothing when Sparkle opens them.

#[path = "selfupdate/asked.rs"]
mod asked;
#[path = "selfupdate/server.rs"]
mod server;

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use agent_screen_model::update::Channel;
use agent_screen_store::records::UpdateTold;
use agent_screen_tests::{
    Control, Value, allow_on_your_screen, bundle_debug, check, debug_app, e2e_println, json,
    open_stage, out, put_back_record, root, run_e2e_only, sh, sh_lenient, skip, sleep_ms,
    socket_of, swap_record,
};
use anyhow::{Context, Result, bail};
use server::Server;

const BUNDLE_ID: &str = "app.agentscreen.AgentScreen.updtest";
const PORT: &str = "8768";
/// The debug build, as its windows name it.
const OWNER: &str = "Agent Screen Dev";
const NIGHTLY: &str = "0.0.3-nightly.20261222.1";

type Case = (&'static str, fn(&Bench) -> Result<()>);
const CASES: &[Case] = &[
    ("idle", idle),
    ("watch", watch),
    ("restart", restart),
    ("offline", offline),
    ("quit", quit),
    ("stuck", stuck),
    ("nightly", nightly),
    ("late", late),
    ("agents", agents),
    ("asked", asked::asked),
    ("joined", asked::joined),
    ("cancelled", asked::cancelled),
    ("held", asked::held),
    ("superseded", asked::superseded),
];

fn main() -> ExitCode {
    let Ok(key) = std::env::var("SPARKLE_ED_KEY_FILE") else {
        skip("set SPARKLE_ED_KEY_FILE to the Sparkle private key");
    };
    let only = std::env::args().nth(1);
    if let Some(only) = &only
        && !CASES.iter().any(|(name, _)| name == only)
    {
        skip(&format!("no case {only}"));
    }
    run_e2e_only(|| {
        let dir = out().join("selfupdate");
        fs_err::remove_dir_all(&dir).ok();
        let bench = Bench {
            sparkle: sh(root().join("apps/macos/scripts/sparkle.sh"), &[])?
                .trim()
                .into(),
            key: shellexpand(&key),
            dir,
        };
        for (name, case) in CASES {
            if only.as_ref().is_none_or(|only| only == name) {
                e2e_println!("     {name}");
                fs_err::remove_dir_all(bench.dir.join("feed")).ok();
                fs_err::create_dir_all(bench.dir.join("feed"))?;
                let result = case(&bench);
                let _ = sh_lenient("/usr/bin/pkill", &["-f", &bench.dir.to_string_lossy()]);
                result.with_context(|| (*name).to_string())?;
            }
        }
        Ok(())
    })
}

fn shellexpand(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(path),
    }
}

struct Bench {
    dir: PathBuf,
    sparkle: PathBuf,
    key: PathBuf,
}

impl Bench {
    /// The feed's item for `version`, a DMG of `payload` built the first
    /// time a case asks.
    fn item(&self, version: &str, payload: &Path) -> Result<String> {
        let item = self.dir.join(format!("feed/{version}.item"));
        if let Ok(built) = fs_err::read_to_string(&item) {
            return Ok(built);
        }
        let dmg = self.dir.join(format!("feed/{version}.dmg"));
        let folder = self.dir.join(format!("payload-{version}"));
        fs_err::remove_dir_all(&folder).ok();
        fs_err::create_dir_all(&folder)?;
        Self::copy(payload, &folder.join("Agent Screen.app"), version)?;
        sh(
            "/usr/bin/hdiutil",
            &[
                "create",
                "-quiet",
                "-ov",
                "-volname",
                "Agent Screen",
                "-srcfolder",
                &folder.to_string_lossy(),
                "-format",
                "UDZO",
                &dmg.to_string_lossy(),
            ],
        )?;
        let signature = sh(
            self.sparkle.join("bin/sign_update"),
            &[
                "--ed-key-file",
                &self.key.to_string_lossy(),
                &dmg.to_string_lossy(),
            ],
        )?;
        let text = format!(
            r#"    <item>
      <title>Agent Screen {version}</title>
      <sparkle:version>{}</sparkle:version>
      <sparkle:shortVersionString>{version}</sparkle:shortVersionString>
      <enclosure url="http://127.0.0.1:{PORT}/{version}.dmg" {} type="application/octet-stream"/>
    </item>
"#,
            agent_screen_model::update::sparkle_version(version),
            signature.trim()
        );
        fs_err::write(item, &text)?;
        Ok(text)
    }

    /// The feed names `version` alone from now on, a DMG of `payload`.
    fn publish(&self, version: &str, payload: &Path) -> Result<()> {
        let item = self.item(version, payload)?;
        let feed = self.dir.join("feed/appcast.xml");
        let next = self.dir.join("feed/appcast.next");
        fs_err::write(
            &next,
            format!(
                r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
  <channel>
    <title>Agent Screen</title>
{item}  </channel>
</rss>
"#
            ),
        )?;
        fs_err::rename(next, feed)?;
        Ok(())
    }

    /// A copy of `app` at `to`, as `version` under the test's bundle id,
    /// signed again as it was.
    fn copy(app: &Path, to: &Path, version: &str) -> Result<()> {
        sh(
            "/usr/bin/ditto",
            &[&app.to_string_lossy(), &to.to_string_lossy()],
        )?;
        let plist = to.join("Contents/Info.plist");
        let sparkle_version = agent_screen_model::update::sparkle_version(version);
        let public = std::env::var("SPARKLE_ED_PUBLIC_KEY").ok();
        for (key, value) in [
            ("CFBundleIdentifier", Some(BUNDLE_ID)),
            ("CFBundleShortVersionString", Some(version)),
            ("CFBundleVersion", Some(&sparkle_version)),
            ("SUPublicEDKey", public.as_deref()),
        ] {
            if let Some(value) = value {
                sh(
                    "/usr/bin/plutil",
                    &["-replace", key, "-string", value, &plist.to_string_lossy()],
                )?;
            }
        }
        let signed = String::from_utf8(
            Command::new("/usr/bin/codesign")
                .args(["-dvv", &app.to_string_lossy()])
                .output()?
                .stderr,
        )?;
        let name = signed
            .lines()
            .find_map(|l| l.strip_prefix("Authority="))
            .unwrap_or("-");
        let framework = to.join("Contents/Frameworks/Sparkle.framework");
        let version_b = framework.join("Versions/B");
        let mut parts = vec![to.to_path_buf()];
        if framework.exists() {
            parts = vec![
                version_b.join("Autoupdate"),
                version_b.join("Updater.app"),
                framework,
                to.to_path_buf(),
            ];
        }
        for part in parts {
            let part = part.to_string_lossy();
            let mut args = vec!["--force", "--sign", name];
            if signed.contains("(runtime)") {
                args.extend(["--options", "runtime"]);
            }
            args.push(&part);
            sh("/usr/bin/codesign", &args)?;
        }
        Ok(())
    }

    /// 0.0.1 in `name`'s own folder, from `app` with Sparkle in it.
    fn old(&self, name: &str, app: &Path) -> Result<PathBuf> {
        let sparkle = self.dir.join("with-sparkle/Agent Screen.app");
        let framework = sparkle.join("Contents/Frameworks/Sparkle.framework");
        fs_err::remove_dir_all(&sparkle).ok();
        sh(
            "/usr/bin/ditto",
            &[&app.to_string_lossy(), &sparkle.to_string_lossy()],
        )?;
        if !framework.exists() {
            sh(
                "/usr/bin/ditto",
                &[
                    &self.sparkle.join("Sparkle.framework").to_string_lossy(),
                    &framework.to_string_lossy(),
                ],
            )?;
            fs_err::remove_dir_all(framework.join("Versions/B/XPCServices"))?;
        }
        let old = self.dir.join(format!("{name}/Agent Screen.app"));
        Self::copy(&sparkle, &old, "0.0.1")?;
        Ok(old)
    }

    /// An app that ends as soon as it is opened, to install in place of a
    /// real one.
    fn stand_in(&self) -> Result<PathBuf> {
        let app = self.dir.join("stand-in/Agent Screen.app");
        if app.exists() {
            return Ok(app);
        }
        fs_err::create_dir_all(app.join("Contents/MacOS"))?;
        fs_err::copy(
            debug_app().join("Contents/Info.plist"),
            app.join("Contents/Info.plist"),
        )?;
        let source = self.dir.join("stand-in/main.c");
        fs_err::write(&source, "int main(void) { return 0; }\n")?;
        sh(
            "/usr/bin/cc",
            &[
                &source.to_string_lossy(),
                "-o",
                &app.join("Contents/MacOS/AgentScreen").to_string_lossy(),
            ],
        )?;
        sh(
            "/usr/bin/codesign",
            &["--force", "--sign", "-", &app.to_string_lossy()],
        )?;
        Ok(app)
    }

    fn log(app: &Path) -> String {
        let log = app.with_file_name("app.log");
        let text = fs_err::read_to_string(log).unwrap_or_default();
        let updates: Vec<_> = text.lines().filter(|l| l.contains("update: ")).collect();
        updates.join("\n")
    }
}

/// Run `app` as `instance` with the test feed. `watch` is the install
/// watch's tick in seconds.
fn launch(app: &Path, instance: &str, watch: &str) -> Result<(Child, Control)> {
    let socket = socket_of(Some(instance));
    if Control::connect_to(&socket).is_ok() {
        bail!("the {instance} instance runs already");
    }
    let log = fs_err::File::create(app.with_file_name("app.log"))?.into_file();
    let child = Command::new(app.join("Contents/MacOS/AgentScreen"))
        .env_remove("ELECTRON_RUN_AS_NODE")
        .env("AGENTSCREEN_INSTANCE", instance)
        .env("AGENTSCREEN_DEBUG", "1")
        .env("AGENTSCREEN_LANG", "en")
        .env("AGENTSCREEN_LOG_DEBUG", "1")
        .env("AGENTSCREEN_IDLE_SECS", "1000000")
        .env("AGENTSCREEN_TEST_UC_PEER", "none")
        .env(
            "AGENTSCREEN_UPDATE_FEED",
            format!("http://127.0.0.1:{PORT}/appcast.xml"),
        )
        .env("AGENTSCREEN_UPDATE_IDLE_SECS", watch)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .spawn()?;
    for _ in 0..100 {
        sleep_ms(200);
        if let Ok(control) = Control::connect_to(&socket) {
            return Ok((child, control));
        }
    }
    bail!("0.0.1 didn't start")
}

/// What the `e2e` instance's store held before a case gave it a record of
/// its own, put back when this drops.
struct Saved<R: agent_screen_store::Record>(Option<R>);

impl<R: agent_screen_store::Record> Saved<R> {
    fn swap(record: &R) -> Result<Self> {
        swap_record(Some(record)).map(Self)
    }
}

impl<R: agent_screen_store::Record> Drop for Saved<R> {
    fn drop(&mut self) {
        put_back_record(self.0.take());
    }
}

/// The staged update's installer, stopped so that it answers nothing, and
/// ended when this drops before `resume`.
struct Frozen;

impl Frozen {
    fn stop() -> Result<Self> {
        sh("/usr/bin/pkill", &["-STOP", "-f", &Self::pattern()])?;
        Ok(Self)
    }

    fn resume(self) {
        sh_lenient("/usr/bin/pkill", &["-CONT", "-f", &Self::pattern()]);
        std::mem::forget(self);
    }

    fn pattern() -> String {
        format!("Autoupdate {BUNDLE_ID}")
    }
}

impl Drop for Frozen {
    fn drop(&mut self) {
        sh_lenient("/usr/bin/pkill", &["-KILL", "-f", &Self::pattern()]);
    }
}

/// The debug build's 0.0.1 as the `e2e` instance on `channel`, whose store
/// is put back once the app is gone.
struct Debug<'a> {
    bench: &'a Bench,
    app: PathBuf,
    child: Child,
    control: Control,
    stand_in: PathBuf,
    _channel: Saved<Channel>,
    _told: Saved<UpdateTold>,
}

impl<'a> Debug<'a> {
    /// The feed names the first of `versions`, which it downloads. The rest
    /// are ready to publish. The install watch stays away, so the case
    /// decides when to read the feed.
    fn start(bench: &'a Bench, name: &str, channel: Channel, versions: &[&str]) -> Result<Self> {
        Ok(Self::launch(bench, name, channel, versions, "100000")?.downloaded(versions[0]))
    }

    fn downloaded(self, version: &str) -> Self {
        let state = wait_state(&self.control, |s| s["pending"] == version);
        check(
            "it downloads the feed's version and holds it",
            state["pending"] == version,
            format!("{state}\n{}", Bench::log(&self.app)),
        );
        self
    }

    /// As `start`, with the install watch's tick every `watch` seconds, and
    /// not waiting for the download.
    fn launch(
        bench: &'a Bench,
        name: &str,
        channel: Channel,
        versions: &[&str],
        watch: &str,
    ) -> Result<Self> {
        bundle_debug()?;
        let stand_in = bench.stand_in()?;
        for version in versions {
            bench.item(version, &stand_in)?;
        }
        let staged = *versions.first().context("a version to download")?;
        bench.publish(staged, &stand_in)?;
        let app = bench.old(name, &debug_app())?;
        let channel = Saved::swap(&channel)?;
        // Told already, so the Update card stays away.
        let told = Saved::swap(&UpdateTold(staged.into()))?;
        let (child, control) = launch(&app, "e2e", watch)?;
        Ok(Self {
            bench,
            app,
            child,
            control,
            stand_in,
            _channel: channel,
            _told: told,
        })
    }

    fn publish(&self, version: &str) -> Result<()> {
        self.bench.publish(version, &self.stand_in)
    }

    /// Wait up to 30 s for a download to begin.
    fn downloads(&self) {
        let begun = || Bench::log(&self.app).contains("downloading");
        let start = Instant::now();
        while !begun() && start.elapsed().as_secs() < 30 {
            sleep_ms(50);
        }
        check("a download begins", begun(), Bench::log(&self.app));
    }

    fn show(&self, surface: &str) -> Result<Value> {
        self.control
            .call("debugShow", json!({ "surface": surface }))
    }

    /// Press a Restart whose install may end the app before it replies.
    fn press_restart(&self, surface: &str) -> Result<()> {
        self.control
            .begin("debugShow", json!({ "surface": surface }))?;
        Ok(())
    }

    /// The bundle goes from 0.0.1 straight to `version`.
    fn installs(&self, what: &str, version: &str) {
        let seen = versions(&self.app, version, 60);
        check(
            what,
            seen == ["0.0.1", version],
            format!("the bundle read {seen:?}\n{}", Bench::log(&self.app)),
        );
    }

    fn exited(&mut self, within: Duration) -> Option<Duration> {
        let start = Instant::now();
        while start.elapsed() < within {
            if self.child.try_wait().ok().flatten().is_some() {
                return Some(start.elapsed());
            }
            sleep_ms(50);
        }
        None
    }
}

impl Drop for Debug<'_> {
    fn drop(&mut self) {
        self.control.send("debugQuit", json!({})).ok();
        if self.exited(Duration::from_secs(10)).is_none() {
            self.child.kill().ok();
            self.child.wait().ok();
        }
    }
}

/// The update state once `ok` holds, or after a minute.
fn wait_state(control: &Control, ok: impl Fn(&Value) -> bool) -> Value {
    let mut last = Value::Null;
    for _ in 0..600 {
        match control.call("debugUpdateState", json!({})) {
            Ok(state) => last = state,
            Err(_) => break,
        }
        if ok(&last) {
            break;
        }
        sleep_ms(100);
    }
    last
}

/// Each version the bundle reads in turn, until `last` or `secs` pass.
fn versions(app: &Path, last: &str, secs: u64) -> Vec<String> {
    let start = Instant::now();
    let mut seen: Vec<String> = Vec::new();
    while start.elapsed() < Duration::from_secs(secs) {
        let version = version_of(app);
        // No bundle for the moment Sparkle swaps it.
        if !version.is_empty() && seen.last() != Some(&version) {
            seen.push(version);
        }
        if seen.last().is_some_and(|v| v == last) {
            break;
        }
        sleep_ms(50);
    }
    seen
}

fn version_of(app: &Path) -> String {
    sh_lenient(
        "/usr/bin/plutil",
        &[
            "-extract",
            "CFBundleShortVersionString",
            "raw",
            &app.join("Contents/Info.plist").to_string_lossy(),
        ],
    )
    .trim()
    .to_string()
}

/// The version Sparkle hides from background checks, empty without one.
fn skipped() -> String {
    sh_lenient(
        "/usr/bin/defaults",
        &["read", BUNDLE_ID, "SUSkippedVersion"],
    )
    .trim()
    .to_string()
}

fn idle(bench: &Bench) -> Result<()> {
    e2e_println!("     building the release bundle");
    sh(root().join("apps/macos/scripts/bundle.sh"), &["release"])?;
    let release = root().join("target/Agent Screen.app");
    let old = bench.old("idle", &release)?;
    bench.item("0.0.3", &release)?;
    bench.publish("0.0.2", &release)?;
    let _server = bench.serve()?;
    let (_child, control) = launch(&old, "updtest", "2")?;
    // An Agent Display open: the update must wait for it.
    let display = control.call(
        "createDisplay",
        json!({ "sessionKey": "selfupdate", "title": "Update", "width": 1024, "height": 640 }),
    )?["displayId"]
        .as_u64()
        .context("display id")?;
    let state = control.call("debugCheckForUpdates", json!({}))?;
    check(
        "the release build carries Sparkle and starts it",
        state["available"] == true,
        state.to_string(),
    );
    if state["available"] != true {
        bail!("no updater");
    }
    let state = wait_state(&control, |s| s["pending"].is_string());
    check(
        "it downloads 0.0.2 and holds it to install",
        state["pending"] == "0.0.2",
        state.to_string(),
    );
    sleep_ms(8000);
    let waiting = version_of(&old);
    check(
        "while an Agent Display is open, it doesn't install",
        waiting == "0.0.1",
        format!("the bundle reads {waiting}"),
    );

    bench.publish("0.0.3", &release)?;
    control.call("debugCheckForUpdates", json!({}))?;
    let state = wait_state(&control, |s| s["pending"] == "0.0.3");
    check(
        "0.0.3 replaces 0.0.2 while the display holds the install",
        state["pending"] == "0.0.3" && state["target"] == "0.0.3" && version_of(&old) == "0.0.1",
        format!("{state}\n{}", Bench::log(&old)),
    );
    check(
        "Sparkle hides no version afterwards",
        skipped().is_empty(),
        skipped(),
    );
    control.call(
        "endDisplay",
        json!({ "sessionKey": "selfupdate", "displayId": display }),
    )?;
    let seen = versions(&old, "0.0.3", 60);
    check(
        "once the display ends, it installs 0.0.3 in place and never 0.0.2",
        seen == ["0.0.1", "0.0.3"],
        format!("the bundle read {seen:?}\n{}", Bench::log(&old)),
    );
    let verified = Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict", &old.to_string_lossy()])
        .status()?
        .success();
    check(
        "the updated bundle's signature holds",
        verified,
        "codesign --verify",
    );
    Ok(())
}

fn watch(bench: &Bench) -> Result<()> {
    let _server = bench.serve()?;
    // Long enough to publish 0.0.3 before the first tick.
    let app = Debug::launch(bench, "watch", Channel::Stable, &["0.0.2", "0.0.3"], "10")?
        .downloaded("0.0.2");
    app.publish("0.0.3")?;
    allow_on_your_screen(OWNER, 60_000, "the Update card");
    app.installs("the install watch goes straight to 0.0.3", "0.0.3");
    Ok(())
}

fn restart(bench: &Bench) -> Result<()> {
    let _server = bench.serve()?;
    let app = Debug::start(bench, "restart", Channel::Stable, &["0.0.2", "0.0.3"])?;
    app.publish("0.0.3")?;
    allow_on_your_screen(OWNER, 60_000, "the Update card");
    app.press_restart("update-menu-restart")?;
    app.installs(
        "Restart to Update goes straight to the version out by then",
        "0.0.3",
    );
    Ok(())
}

fn offline(bench: &Bench) -> Result<()> {
    let server = bench.serve()?;
    let app = Debug::start(bench, "offline", Channel::Stable, &["0.0.2"])?;
    drop(server);
    allow_on_your_screen(OWNER, 60_000, "the Update card");
    app.press_restart("update-menu-restart")?;
    app.installs(
        "Restart to Update installs what waits when the feed is gone",
        "0.0.2",
    );
    Ok(())
}

fn quit(bench: &Bench) -> Result<()> {
    quit_while_cancelling(bench, "quit", false)
}

fn stuck(bench: &Bench) -> Result<()> {
    quit_while_cancelling(bench, "stuck", true)
}

fn quit_while_cancelling(bench: &Bench, name: &str, frozen: bool) -> Result<()> {
    let _server = bench.serve()?;
    let versions_out = ["0.0.2", "0.0.3"];
    let mut app = Debug::start(bench, name, Channel::Stable, &versions_out)?;
    app.publish("0.0.3")?;
    let frozen = if frozen { Some(Frozen::stop()?) } else { None };
    app.control.call("debugCheckForUpdates", json!({}))?;
    let mut state = Value::Null;
    for _ in 0..500 {
        state = app.control.call("debugUpdateState", json!({}))?;
        if state["phase"] == "disarming" {
            break;
        }
        sleep_ms(10);
    }
    check(
        "a newer version cancels the one that waits",
        state["phase"] == "disarming" && state["pending"].is_null(),
        state.to_string(),
    );
    app.control.call("debugQuit", json!({}))?;
    let took = app.exited(Duration::from_secs(10));
    check(
        "quitting meanwhile waits for the installer to be gone, not for ever",
        // The quit itself starts 0.1 s after the reply and tidies up.
        took.is_some_and(|t| t < Duration::from_millis(4500)),
        format!("{took:?}\n{}", Bench::log(&app.app)),
    );
    // One the quit left behind installs once it runs again.
    if let Some(frozen) = frozen {
        frozen.resume();
    }
    let seen = versions(&app.app, "0.0.2", 10);
    check(
        "and doesn't install the cancelled version",
        seen == ["0.0.1"],
        format!("the bundle read {seen:?}"),
    );
    Ok(())
}

fn nightly(bench: &Bench) -> Result<()> {
    let _server = bench.serve()?;
    let app = Debug::start(bench, "nightly", Channel::Nightly, &[NIGHTLY, "0.0.2"])?;
    app.publish("0.0.2")?;
    allow_on_your_screen(OWNER, 15_000, "the release's Update card");
    app.show("update-stable")?;
    let state = wait_state(&app.control, |s| s["pending"] == "0.0.2");
    check(
        "leaving Nightly drops the nightly and downloads the release below it",
        state["pending"] == "0.0.2" && state["channel"] == "stable",
        format!("{state}\n{}", Bench::log(&app.app)),
    );
    check(
        "Sparkle hides no version afterwards",
        skipped().is_empty(),
        skipped(),
    );
    app.control.call("debugQuit", json!({}))?;
    app.installs("quitting installs that release, not the nightly", "0.0.2");
    Ok(())
}

fn late(bench: &Bench) -> Result<()> {
    bench.item(NIGHTLY, &bench.stand_in()?)?;
    // The server waits for ever to read a pipe that nobody writes to.
    let dmg = bench.dir.join(format!("feed/{NIGHTLY}.dmg"));
    fs_err::remove_file(&dmg)?;
    sh("/usr/bin/mkfifo", &[&dmg.to_string_lossy()])?;
    let _server = bench.serve()?;
    let mut app = Debug::launch(bench, "late", Channel::Nightly, &[NIGHTLY], "100000")?;
    app.downloads();
    app.show("update-stable")?;
    app.control.call("debugQuit", json!({}))?;
    let took = app.exited(Duration::from_secs(10));
    let log = Bench::log(&app.app);
    check(
        "quitting ends the nightly's download and then goes ahead",
        took.is_some_and(|t| t.as_secs() < 3) && log.contains("ending a download"),
        format!("{took:?}\n{log}"),
    );
    Ok(())
}

fn agents(bench: &Bench) -> Result<()> {
    let server = bench.serve()?;
    let app = Debug::start(bench, "agents", Channel::Stable, &["0.0.2"])?;
    open_stage(&app.control)?;
    app.control.call(
        "createDisplay",
        json!({ "sessionKey": "selfupdate", "title": "Update", "width": 1024, "height": 640 }),
    )?;
    drop(server);
    app.show("update-menu-restart")?;
    let state = wait_state(&app.control, |s| s["card"]["warned"] == true);
    check(
        "Restart to Update warns of the agent's display and installs nothing",
        state["card"]["warned"] == true && state["pending"] == "0.0.2",
        state.to_string(),
    );
    app.press_restart("update-card-restart")?;
    app.installs("Restart Anyway restarts on the first press", "0.0.2");
    Ok(())
}
