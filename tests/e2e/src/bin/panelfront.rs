//! A system panel that comes to the front right after an agent's action,
//! as autofill's does when an agent types into a background app's field,
//! gives the front back to the user's app at once. In the 10-agent
//! benchmark `AutoFillPanelService` held the front for about a second after
//! agents typed into Notes and Reminders, and took the user's keys. No
//! script can make autofill present, so Panel, Field under its own bundle
//! id, stands in for it: the e2e instance treats that id as a system panel
//! (`AGENTSCREEN_TEST_PANEL`), and Panel activates itself as it starts.
//! Without an agent action just before, Panel keeps the front: the user's
//! own autofill stays.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e panelfront
//!
//! Makes 1 display. Sets the e2e instance to Ask and puts its Autonomy
//! Mode back after. Panel's window shows on your screen twice, and holds
//! the front the second time until the script quits it.

use std::process::ExitCode;

use agent_screen_tests::{
    McpClient, allow_on_your_screen, check, field_app, instance, json, kill_ours, now_ms,
    our_binary, out, put_back_autonomy, run, set_autonomy_file, sh, sh_lenient, sleep_ms,
    start_test_app, stop_test_app, tool, tool_app_as,
};
use anyhow::{Context, Result, bail};

/// Panel's bundle id (`tool_app_as`).
const PANEL_ID: &str = "app.agentscreen.e2e.panel";

/// How long Panel may hold the front before Agent Screen hears of it.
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
        kill_ours(our_binary("Field"));
        let before = set_autonomy_file(&json!({ "mode": "ask" }))?;
        field_app()?;
        tool_app_as("field", "Panel", "panel")?;
        let result = start_test_app(&[
            ("AGENTSCREEN_LANG", "en"),
            ("AGENTSCREEN_TEST_PANEL", PANEL_ID),
        ])
        .and_then(|()| test());
        quit_panels();
        kill_ours(our_binary("Field"));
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

/// What came to the front while `during` ran and `watch_ms` after it
/// began, with the time `during` began.
fn watch_fronts(
    watch_ms: u64,
    during: impl FnOnce() -> Result<()>,
) -> Result<(u128, Fronts, u128)> {
    let watch = std::process::Command::new(tool("probe")?)
        .args(["fronts", "30"])
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    sleep_ms(500);
    let began = now_ms();
    during()?;
    sleep_ms(watch_ms);
    let ended = now_ms();
    std::process::Command::new("/bin/kill")
        .arg(watch.id().to_string())
        .status()
        .ok();
    let output = String::from_utf8_lossy(&watch.wait_with_output()?.stdout).to_string();
    Ok((began, fronts(&output), ended))
}

/// The longest Panel held the front from `began`, in ms.
fn panel_held(seen: &[(u128, i64, String)], began: u128, ended: u128) -> u128 {
    seen.iter()
        .enumerate()
        .filter(|(_, (at, _, name))| *at >= began && name == "Panel")
        .map(|(i, (at, _, _))| seen.get(i + 1).map_or(ended, |next| next.0) - at)
        .max()
        .unwrap_or(0)
}

fn listed(seen: &[(u128, i64, String)], began: u128) -> String {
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

fn test() -> Result<()> {
    let client = McpClient::start(&[])?;
    let id = client
        .call("create_display", json!({ "width": 1280, "height": 800 }))?
        .display_id()
        .context("display id")?;
    let launched = client.tool(
        "launch_app",
        json!({ "display_id": id, "app": out().join("Field.app").display().to_string() }),
    )?;
    anyhow::ensure!(!launched.is_error, "launching Field: {}", launched.text());
    // Click Field's text view first, as an agent does before it types.
    let shot = client.tool(
        "computer",
        json!({ "display_id": id, "action": "screenshot" }),
    )?;
    let (mut frame, mut width) = (None, 1280.0);
    for _ in 0..20 {
        let listed = client.tool("list_windows", json!({ "display_id": id }))?;
        width = listed.get("display")["width"].as_f64().unwrap_or(1280.0);
        frame = field_frame(listed.get("windows"));
        if frame.is_some() {
            break;
        }
        sleep_ms(250);
    }
    let Some((x, y)) = frame else {
        bail!(
            "Field has no window on the display; launch_app said: {}",
            launched.text()
        );
    };
    let scale = shot.get("width").as_f64().unwrap_or(1280.0) / width;
    sleep_ms(500);
    let clicked = client.tool(
        "computer",
        json!({
            "display_id": id,
            "action": "left_click",
            "coordinate": [(x * scale).round(), (y * scale).round()],
        }),
    )?;
    anyhow::ensure!(!clicked.is_error, "clicking Field: {}", clicked.text());
    // Past `PANEL_AFTER_ACTION` from the click, so only the typing counts.
    sleep_ms(3500);
    allow_on_your_screen(
        "Panel",
        3000,
        "Panel stands in for AutoFill's panel, which shows on the user's screen",
    );

    // An agent types into Field on the display; Panel comes up right after.
    let (began, seen, ended) = watch_fronts(3000, || {
        let typed = client.tool(
            "computer",
            json!({ "display_id": id, "action": "type", "text": "abc" }),
        )?;
        anyhow::ensure!(!typed.is_error, "typing: {}", typed.text());
        start_panel()
    })?;
    let user = seen.first().map(|f| f.2.clone()).unwrap_or_default();
    check(
        "Panel came to the front right after the agent typed",
        seen.iter().any(|f| f.2 == "Panel" && f.0 >= began),
        listed(&seen, began),
    );
    let held = panel_held(&seen, began, ended);
    check(
        "the user's front app is in front again at once and stays",
        held < LONGEST_MS && user != "Panel" && seen.last().is_some_and(|f| f.2 == user),
        format!("front before: {user}; Panel held the front for {held} ms"),
    );
    quit_panels();
    sleep_ms(4000);

    // No agent action for 4 s, past `launch_front::PANEL_AFTER_ACTION`:
    // Panel's activation is the user's.
    allow_on_your_screen("Panel", 3000, "Panel with no agent action keeps the front");
    let (began, seen, ended) = watch_fronts(2000, start_panel)?;
    let held = panel_held(&seen, began, ended);
    check(
        "with no agent action just before, Panel keeps the front",
        seen.last().is_some_and(|f| f.2 == "Panel") && held >= 1000,
        format!(
            "{}; Panel held the front for {held} ms",
            listed(&seen, began)
        ),
    );
    quit_panels();
    client.call("end_display", json!({ "display_id": id }))?;
    client.close();
    Ok(())
}

/// A point in Field's text view, from `list_windows`' windows.
fn field_frame(windows: &serde_json::Value) -> Option<(f64, f64)> {
    let field = windows.as_array()?.iter().find(|w| {
        [&w["app"], &w["title"]]
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.contains("Field")))
    })?;
    let n = |key: &str| field[key].as_f64();
    Some((n("x")? + n("width")? / 2.0, n("y")? + n("height")? * 0.6))
}

/// Start Panel, which activates itself and shows its window as it starts.
fn start_panel() -> Result<()> {
    let marker = format!("--panelfront-{}", std::process::id());
    let app = out().join("Panel.app").display().to_string();
    sh(
        "/usr/bin/open",
        &[
            "-n",
            "-g",
            "--env",
            "FIELD_FRONT=activate",
            "--env",
            "FIELD_LIFETIME_MS=60000",
            &app,
            "--args",
            &marker,
        ],
    )?;
    for _ in 0..50 {
        if !sh_lenient("/usr/bin/pgrep", &["-f", "--", &marker])
            .trim()
            .is_empty()
        {
            return Ok(());
        }
        sleep_ms(50);
    }
    bail!("Panel didn't start")
}

fn quit_panels() {
    let marker = format!("--panelfront-{}", std::process::id());
    sh_lenient("/usr/bin/pkill", &["-f", "--", &marker]);
}
