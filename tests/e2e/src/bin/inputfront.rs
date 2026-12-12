//! An agent's key makes a running app the agent didn't start open a window
//! and activate itself, as Command-F does in Finder (#466). The window
//! belongs on the agent's display, and the user's front app comes back at
//! once. Before the fix, Finder's search window stayed on the user's screen
//! and Finder kept the front for 10 minutes: the user's typing, which went
//! to Finder once it was in front, counted as the user using Finder.
//!
//! Field starts outside `launch_app` with its window closed, and its File >
//! New Window (Command-N) activates Field, then shows a window titled
//! "Field new" on the main screen. `launch_app` puts one such window on the
//! display. Then a stand-in for the user types into whichever app is in
//! front, a key every 40 ms through the control socket's `debugUserKey`, as
//! the global key monitor reports their typing, while the agent presses
//! Command-N on the display and types on at once, as an agent types into
//! Finder's search field: the key after the activation mustn't hide the
//! Command-N that brought Field. `probe fronts` lists the apps that come to the
//! front meanwhile; macOS reports an activation only once it happened, so
//! Field may hold the front for a few ms, and the check allows 300. Its
//! activation must not open Peek over the user's next click.
//!
//! Then the user switches to Field three times, which keeps the front each
//! time: with no agent input to it in the last 3 s; right after the
//! agent's key, from Spotlight; and right after the agent's key, through a
//! window of Field's on the main screen that was there before the key, as
//! Command-Tab, an AeroSpace focus key or `open` bring an app forward with
//! no event a monitor sees.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e inputfront
//!
//! Makes 1 display. Sets the e2e instance to Ask and puts its Autonomy Mode
//! back after. Field shows in front of your app for a moment, twice, then
//! for 2.5 s three times, with one window on the main screen.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use agent_screen_tests::{
    Control, McpClient, allow_on_your_screen, check, debug_pid, field_app, instance, json, now_ms,
    out, put_back_autonomy, run, set_autonomy_file, sh, sh_lenient, sleep_ms, start_test_app,
    stop_test_app, tool, windows_of,
};
use anyhow::{Context, Result, bail};

/// How long Field may hold the front before Agent Screen hears of it.
const LONGEST_MS: u128 = 300;

fn main() -> ExitCode {
    if instance().is_none() {
        check(
            "runs on the e2e instance",
            false,
            "run with AGENTSCREEN_INSTANCE=e2e",
        );
        return ExitCode::FAILURE;
    }
    run(|| {
        stop_test_app();
        let before = set_autonomy_file(&json!({ "mode": "ask" }))?;
        field_app()?;
        let mut pid = None;
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| test(&mut pid));
        if let Some(pid) = pid {
            sh_lenient("/bin/kill", &["-TERM", &format!("{pid}")]);
        }
        stop_test_app();
        put_back_autonomy(before);
        result
    })
}

/// The apps that came to the front: (epoch ms, pid, name).
type Fronts = Vec<(u128, i64, String)>;

fn fronts(output: &str) -> Fronts {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, ' ');
            Some((
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
                parts.next().unwrap_or_default().to_string(),
            ))
        })
        .collect()
}

fn listed(seen: &Fronts, began: u128) -> String {
    seen.iter()
        .map(|(at, pid, name)| {
            let after = if *at >= began {
                format!("+{}", at - began)
            } else {
                format!("-{}", began - at)
            };
            format!("{name} ({pid}) at {after} ms")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The longest Field held the front from `began`, in ms.
fn field_held(seen: &Fronts, began: u128, ended: u128) -> u128 {
    seen.iter()
        .enumerate()
        .filter(|(_, (at, _, name))| *at >= began && name == "Field")
        .map(|(i, (at, _, _))| seen.get(i + 1).map_or(ended, |next| next.0) - at)
        .max()
        .unwrap_or(0)
}

/// How many of Field's "Field new" windows `list_windows` shows on the
/// display.
fn field_windows(client: &McpClient, id: u64) -> Result<usize> {
    let listed = client.tool("list_windows", json!({ "display_id": id }))?;
    Ok(listed.get("windows").as_array().map_or(0, |all| {
        all.iter()
            .filter(|w| w["title"].as_str() == Some("Field new"))
            .count()
    }))
}

fn check_no_reminder(app: u32, before: &[agent_screen_tests::Frame]) {
    let panels: Vec<_> = windows_of(app)
        .into_iter()
        .filter(|w| w.layer > 0 && !before.iter().any(|old| old.id == w.id))
        .collect();
    check(
        "the agent's Command-N didn't open a reminder over the user's app",
        panels.is_empty(),
        format!("new panels: {panels:?}"),
    );
}

fn test(pid: &mut Option<u64>) -> Result<()> {
    let client = McpClient::start(&[])?;
    let (field, state) = start_field()?;
    *pid = Some(field);
    check(
        "Field runs with its window closed",
        wait_state(&state, "0 0 0"),
        read(&state)?,
    );
    let id = client
        .call("create_display", json!({ "width": 1280, "height": 800 }))?
        .display_id()
        .context("display id")?;
    allow_on_your_screen(
        "Field",
        800,
        "launch_app's window shows where Field opens it until Agent Screen moves it",
    );
    let launched = client.tool(
        "launch_app",
        json!({ "display_id": id, "app": out().join("Field.app").display().to_string() }),
    )?;
    anyhow::ensure!(
        !launched.is_error && launched.text().contains("Field new"),
        "launch_app: {}",
        launched.text()
    );
    check(
        "launch_app put Field's new window on the display",
        field_windows(&client, id)? == 1,
        launched.text(),
    );
    // Past the launch's guard (`launch_front::TAIL`) and the agent's last
    // input (`input_front::INPUT_AFTER`): only the key below counts.
    sleep_ms(6000);
    let app = debug_pid().context("no test app")?;
    let before = windows_of(app);

    // The user types into their own app all along.
    let typing = Arc::new(AtomicBool::new(true));
    let typed = Arc::new(AtomicU32::new(0));
    let person = {
        let (typing, typed) = (typing.clone(), typed.clone());
        std::thread::spawn(move || -> Result<()> {
            let control = Control::connect()?;
            while typing.load(Ordering::Relaxed) {
                control.call("debugUserKey", json!({}))?;
                typed.fetch_add(1, Ordering::Relaxed);
                sleep_ms(40);
            }
            Ok(())
        })
    };
    let watch = std::process::Command::new(tool("probe")?)
        .args(["fronts", "30"])
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    sleep_ms(500);
    allow_on_your_screen(
        "Field",
        1500,
        "Field's window shows where Field opens it until Agent Screen moves it",
    );
    let began = now_ms();
    let pressed = client.tool(
        "computer",
        json!({ "display_id": id, "action": "key", "text": "cmd+n", "screenshot": false }),
    )?;
    // The agent types on into the window Command-N opened.
    let typed_on = client.tool(
        "computer",
        json!({ "display_id": id, "action": "type", "text": "x", "screenshot": false }),
    )?;
    // Field may activate itself late: watch a while longer.
    sleep_ms(1500);
    check_no_reminder(app, &before);
    sleep_ms(2500);
    let ended = now_ms();
    typing.store(false, Ordering::Relaxed);
    let person = person
        .join()
        .map_err(|_| anyhow::anyhow!("the typing thread panicked"))?;
    std::process::Command::new("/bin/kill")
        .arg(watch.id().to_string())
        .status()
        .ok();
    let output = String::from_utf8_lossy(&watch.wait_with_output()?.stdout).to_string();
    let seen = fronts(&output);
    person?;
    anyhow::ensure!(!pressed.is_error, "pressing Command-N: {}", pressed.text());
    anyhow::ensure!(
        !typed_on.is_error,
        "typing after Command-N: {}",
        typed_on.text()
    );
    let user = seen.first().map(|f| f.2.clone()).unwrap_or_default();
    check(
        "Field activated itself after the agent's Command-N",
        seen.iter().any(|f| f.2 == "Field" && f.0 >= began),
        format!(
            "{} keys typed meanwhile; {}",
            typed.load(Ordering::Relaxed),
            listed(&seen, began)
        ),
    );
    let held = field_held(&seen, began, ended);
    check(
        "the user's front app is in front again at once and stays",
        held < LONGEST_MS && user != "Field" && seen.last().is_some_and(|f| f.2 == user),
        format!("front before: {user}; Field held the front for {held} ms"),
    );
    let on_display = field_windows(&client, id)?;
    check(
        "the window Command-N opened is on the display",
        on_display == 2 && !pressed.text().contains("stayed there"),
        format!(
            "{on_display} Field windows on the display; the key said: {}",
            pressed.text()
        ),
    );
    let user_pid = seen.first().map_or(0, |f| f.1);
    switches(&client, id, field, user_pid)?;
    client.call("end_display", json!({ "display_id": id }))?;
    client.close();
    Ok(())
}

/// The user switches to Field themselves, and it keeps the front: an app
/// the agent's input didn't just reach; one it did, which the user brings
/// forward from a launcher; and one it did, which comes to the front
/// through a window of Field's that was there before the agent's key, as
/// Command-Tab brings it. `probe activate` stands in for the switch. After
/// each, the user's app `user_pid` comes back to the front.
fn switches(client: &McpClient, id: u64, field: u64, user_pid: i64) -> Result<()> {
    let control = Control::connect()?;
    let field_pid = field.to_string();
    let type_x = || -> Result<()> {
        let typed = client.tool(
            "computer",
            json!({ "display_id": id, "action": "type", "text": "x", "screenshot": false }),
        )?;
        anyhow::ensure!(!typed.is_error, "typing into Field: {}", typed.text());
        Ok(())
    };
    // Past the last case's input.
    sleep_ms(3500);
    let (seen, began) = switch_to_field(&field_pid, user_pid, || Ok(()))?;
    check(
        "Field keeps the front when the agent's input didn't just reach it",
        kept(&seen, began),
        listed(&seen, began),
    );

    // The user types Field's name into Spotlight, which takes keys without
    // coming to the front, as a Dock click opens an app. The Simulator's
    // runtimes run a Spotlight of their own.
    let spotlight: i64 = sh_lenient(
        "/usr/bin/pgrep",
        &["-f", "^/System/Library/CoreServices/Spotlight.app/"],
    )
    .lines()
    .next()
    .and_then(|l| l.trim().parse().ok())
    .context("Spotlight isn't running")?;
    let (seen, began) = switch_to_field(&field_pid, user_pid, || {
        type_x()?;
        control.call("debugUserKey", json!({ "pid": spotlight }))?;
        Ok(())
    })?;
    check(
        "Field keeps the front when the user brings it forward from Spotlight right after the agent's key",
        kept(&seen, began),
        listed(&seen, began),
    );

    // Field's own window comes back on the main screen as its key window,
    // without activating Field, until Field quits below.
    allow_on_your_screen("Field", 8000, "Field's own window, as one the user had");
    sh("/bin/kill", &["-HUP", &field_pid])?;
    sleep_ms(500);
    let (seen, began) = switch_to_field(&field_pid, user_pid, || {
        type_x()?;
        sh("/bin/kill", &["-HUP", &field_pid])?;
        sleep_ms(100);
        Ok(())
    })?;
    check(
        "Field keeps the front when the user switches to a window it had before the agent's key",
        kept(&seen, began),
        listed(&seen, began),
    );
    sh_lenient("/bin/kill", &["-TERM", &field_pid]);
    Ok(())
}

/// Run `before`, then bring Field (`field_pid`) to the front, as Command-Tab
/// would, and watch the front for 2.5 s: what came to the front, and when
/// Field was brought. Then bring `user_pid` back.
fn switch_to_field(
    field_pid: &str,
    user_pid: i64,
    before: impl FnOnce() -> Result<()>,
) -> Result<(Fronts, u128)> {
    let watch = std::process::Command::new(tool("probe")?)
        .args(["fronts", "10"])
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    sleep_ms(300);
    allow_on_your_screen(
        "Field",
        3000,
        "the user's switch to Field, played by the test",
    );
    let ran = before();
    let began = now_ms();
    if ran.is_ok() {
        sh(tool("probe")?, &["activate", field_pid]).ok();
        sleep_ms(2500);
    }
    std::process::Command::new("/bin/kill")
        .arg(watch.id().to_string())
        .status()
        .ok();
    let output = String::from_utf8_lossy(&watch.wait_with_output()?.stdout).to_string();
    if user_pid > 0 {
        sh_lenient(tool("probe")?, &["activate", &user_pid.to_string()]);
        sleep_ms(500);
    }
    ran?;
    Ok((fronts(&output), began))
}

/// Whether Field came to the front from `began` and was still there at the
/// end.
fn kept(seen: &Fronts, began: u128) -> bool {
    seen.iter().any(|f| f.2 == "Field" && f.0 >= began)
        && seen.last().is_some_and(|f| f.2 == "Field")
}

/// Start Field outside `launch_app` with its window closed and a New Window
/// item that activates it: its pid and the file its state ("minimized
/// hidden visible") goes to.
fn start_field() -> Result<(u64, PathBuf)> {
    let marker = format!("--inputfront-{}", std::process::id());
    let out_file = out().join("inputfront.txt");
    let state = out_file.with_extension("txt.away");
    std::fs::remove_file(&state).ok();
    let mut args: Vec<String> = ["-n", "-g", "-j"].map(String::from).to_vec();
    for e in [
        "FIELD_AWAY=close".to_string(),
        "FIELD_NEW_WINDOW=activate".into(),
        "FIELD_HUP=key".into(),
        format!("FIELD_OUT={}", out_file.display()),
        "FIELD_LIFETIME_MS=120000".into(),
    ] {
        args.push("--env".into());
        args.push(e);
    }
    args.push(out().join("Field.app").display().to_string());
    args.push("--args".into());
    args.push(marker.clone());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    sh("/usr/bin/open", &refs)?;
    for _ in 0..50 {
        let found = sh_lenient("/usr/bin/pgrep", &["-f", "--", &marker]);
        if let Some(pid) = found.lines().next().and_then(|l| l.trim().parse().ok()) {
            read(&state)?;
            return Ok((pid, state));
        }
        sleep_ms(100);
    }
    bail!("Field with {marker} didn't start")
}

/// Wait up to 5 s for Field's state to read `want`.
fn wait_state(state: &Path, want: &str) -> bool {
    for _ in 0..50 {
        if read(state).is_ok_and(|s| s == want) {
            return true;
        }
        sleep_ms(100);
    }
    false
}

/// What Field wrote to `file`, once it has, trimmed.
fn read(file: &Path) -> Result<String> {
    for _ in 0..50 {
        if let Ok(text) = std::fs::read_to_string(file)
            && !text.trim().is_empty()
        {
            return Ok(text.trim().to_string());
        }
        sleep_ms(100);
    }
    bail!("Field wrote no {}", file.display())
}
