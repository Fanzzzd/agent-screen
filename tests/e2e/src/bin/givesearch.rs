//! The Viewer's Give menu lists a window the user minimized to the Dock,
//! and its search finds it: a real click on the header's Give button
//! opens the menu with the keyboard, typing its title filters the list
//! down to it, Return picks it, and it comes out of the Dock onto the
//! display, no longer minimized. Take Back puts it back into the Dock at
//! its old frame. Escape closes the menu and leaves the keyboard where it
//! was before the click, and a search that matches nothing says so.
//!
//! Field starts hidden through `open -g -j`, outside `launch_app`, so its
//! window is the user's: minimized while the app is hidden, then the app
//! shows. The keys are posted to the app's process, so they reach the menu
//! through AppKit and GPUI as the user's would, without the user's
//! keyboard.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e givesearch
//!
//! Makes 1 display. Clicks the Viewer's Give button twice with your
//! pointer, after the sign's countdown. Field sits minimized in your Dock
//! for a few seconds, and the menu takes the keyboard while it shows.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_screen_tests::{
    Control, McpClient, check, debug_pid, field_app, hid, instance, json, out, run, sh, sh_lenient,
    sign_step, sleep_ms, start_test_app, stop_test_app, tool,
};
use anyhow::{Context, Result, bail};
use serde_json::Value;

fn main() -> ExitCode {
    if instance().is_none() {
        agent_screen_tests::e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        field_app()?;
        let mut pid = None;
        let result = test(&mut pid);
        if let Some(pid) = pid {
            sh_lenient("/bin/kill", &["-TERM", &format!("{pid}")]);
        }
        stop_test_app();
        result
    })
}

fn test(field: &mut Option<u64>) -> Result<()> {
    let control = Control::connect()?;
    let app = debug_pid().context("the test app's pid")?;
    let client = McpClient::start(&[])?;
    let made = client.call("create_display", json!({ "width": 1280, "height": 800 }))?;
    let id = made.display_id().context("display id")?;
    // A title no other window has, in letters postkeys can type.
    let word = format!("givesearch{}", letters(std::process::id()));
    sign_step("Field minimized / Field 已最小化");
    let (pid, state) = start_field(&word)?;
    *field = Some(pid);
    check(
        "Field starts minimized, its app shown",
        read(&state.with_extension("txt.away"))? == "1 0",
        read(&state.with_extension("txt.away"))?,
    );
    let frame = read(&state.with_extension("txt.awayframe"))?;
    control.call("debugShow", json!({ "surface": "viewer", "displayId": id }))?;
    sleep_ms(800);

    // Escape closes it.
    sign_step("Click Give / 点“交给”");
    let viewer_key = control.call("debugViewer", json!({}))?["key"].clone();
    let menu = open(&control)?;
    check(
        "the Give menu opens with the keyboard",
        menu["key"] == true,
        menu.to_string(),
    );
    let window = menu["rows"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|r| r["title"].as_str() == Some(word.as_str()))
                .cloned()
        })
        .unwrap_or(Value::Null);
    check(
        "it lists the minimized window, marked minimized, that a pick can take",
        window["minimized"] == true && window["pickable"] == true,
        format!("{window}; rows {}", menu["rows"]),
    );
    keys(app, &["zzqx"])?;
    let empty = wait_menu(&control, |m| m["query"] == "zzqx")?;
    check(
        "a search that matches nothing shows no row",
        empty["shown"].as_array().is_some_and(Vec::is_empty) && empty["selected"].is_null(),
        empty.to_string(),
    );
    keys(app, &["key:escape"])?;
    let closed = wait_menu(&control, |m| m["open"] == false)?;
    check(
        "Escape closes it",
        closed["open"] == false,
        closed.to_string(),
    );
    sleep_ms(300);
    let key_after = control.call("debugViewer", json!({}))?["key"].clone();
    check(
        "the Viewer has the keyboard after Escape only if it had it before the click",
        key_after == viewer_key,
        format!("before the click {viewer_key}, after Escape {key_after}"),
    );

    // Its title filters the list down to it; Return picks it.
    sign_step("Search and pick / 搜索并选取");
    open(&control)?;
    keys(app, &[&word])?;
    let filtered = wait_menu(&control, |m| m["query"] == word.as_str())?;
    let wid = window["windowId"].clone();
    check(
        "typing its title leaves it alone in the list, selected",
        filtered["shown"] == json!([wid]) && filtered["selected"] == wid,
        filtered.to_string(),
    );
    keys(app, &["key:return"])?;
    let picked = wait_menu(&control, |m| m["open"] == false)?;
    check(
        "Return closes the menu",
        picked["open"] == false,
        picked.to_string(),
    );
    let mut away = String::new();
    let mut listed = String::new();
    for _ in 0..50 {
        away = read(&state.with_extension("txt.away"))?;
        listed = client
            .call("list_windows", json!({ "display_id": id }))?
            .text()
            .to_string();
        if away == "0 0" && listed.contains(&word) {
            break;
        }
        sleep_ms(200);
    }
    check(
        "the window lands on the display, out of the Dock",
        away == "0 0" && listed.contains(&word) && listed.contains("\"handedOver\""),
        format!("minimized, hidden: {away:?}; {listed}"),
    );

    // Take Back: back into the Dock where it was, as Give found it.
    sign_step("Take Back / 取回");
    let taken = control.call("debugTakeBack", json!({ "displayId": id, "windowId": wid }))?;
    let mut frame_after = String::new();
    for _ in 0..30 {
        away = read(&state.with_extension("txt.away"))?;
        frame_after = read(&state.with_extension("txt.awayframe"))?;
        if away == "1 0" && frame_after == frame {
            break;
        }
        sleep_ms(100);
    }
    check(
        "Take Back puts it back into the Dock at its old frame",
        away == "1 0" && frame_after == frame,
        format!("minimized, hidden: {away:?}, frame {frame_after:?} (was {frame:?}); {taken}"),
    );

    sh_lenient("/bin/kill", &["-KILL", &pid.to_string()]);
    *field = None;
    sleep_ms(500);
    client.call("end_display", json!({ "display_id": id }))?;
    client.close();
    Ok(())
}

/// `n` as lowercase letters.
fn letters(mut n: u32) -> String {
    let mut out = String::new();
    while n > 0 {
        out.push((b'a' + (n % 26) as u8) as char);
        n /= 26;
    }
    out
}

/// Open the Give menu with a real click on the Viewer's Give button, and
/// wait until it has read the minimized windows.
fn open(control: &Control) -> Result<Value> {
    let viewer = control.call("debugViewer", json!({}))?;
    let at = |v: &Value, i: usize| v[i].as_f64();
    let (frame, give) = (&viewer["frame"], &viewer["give"]);
    let (Some(fx), Some(fy), Some(gx), Some(gy), Some(gw), Some(gh)) = (
        at(frame, 0),
        at(frame, 1),
        at(give, 0),
        at(give, 1),
        at(give, 2),
        at(give, 3),
    ) else {
        bail!("no Give button in the Viewer: {viewer}");
    };
    let (x, y) = (fx + gx + gw / 2.0, fy + gy + gh / 2.0);
    agent_screen_tests::e2e_println!("     real click on Give at ({x}, {y})");
    hid(&["click", &x.to_string(), &y.to_string()])?;
    wait_menu(control, |m| m["open"] == true && m["loading"] == false)
}

/// The Give menu as `debugViewer` describes it, once `done` holds, or as
/// it is after 5 s.
fn wait_menu(control: &Control, done: impl Fn(&Value) -> bool) -> Result<Value> {
    let mut menu = Value::Null;
    for _ in 0..50 {
        menu = control.call("debugViewer", json!({}))?["giveMenu"].clone();
        if done(&menu) {
            break;
        }
        sleep_ms(100);
    }
    Ok(menu)
}

/// Press `keys` in the test app, through its process.
fn keys(app: u32, keys: &[&str]) -> Result<()> {
    let mut args = vec![app.to_string()];
    args.extend(keys.iter().map(ToString::to_string));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    sh(tool("postkeys")?, &refs)?;
    sleep_ms(200);
    Ok(())
}

/// Start Field minimized, titled `title`, outside `launch_app`: its pid and
/// the file its state goes to.
fn start_field(title: &str) -> Result<(u64, PathBuf)> {
    let marker = format!("--givesearch-{}", std::process::id());
    let state = out().join("givesearch.txt");
    for ext in ["txt.away", "txt.awayframe"] {
        std::fs::remove_file(state.with_extension(ext)).ok();
    }
    let mut args: Vec<String> = ["-n", "-g", "-j"].map(String::from).to_vec();
    for e in [
        "FIELD_AWAY=minimize".to_string(),
        format!("FIELD_TITLE={title}"),
        format!("FIELD_OUT={}", state.display()),
        "FIELD_LIFETIME_MS=60000".into(),
    ] {
        args.push("--env".into());
        args.push(e);
    }
    args.push(out().join("Field.app").display().to_string());
    args.push("--args".into());
    args.push(marker.clone());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    sh("/usr/bin/open", &refs)?;
    let pid = pid_of(&marker)?;
    read(&state.with_extension("txt.away"))?;
    Ok((pid, state))
}

/// The pid of the Field started with `marker` among its arguments.
fn pid_of(marker: &str) -> Result<u64> {
    for _ in 0..50 {
        let found = sh_lenient("/usr/bin/pgrep", &["-f", "--", marker]);
        if let Some(pid) = found.lines().next().and_then(|l| l.trim().parse().ok()) {
            return Ok(pid);
        }
        sleep_ms(100);
    }
    bail!("Field with {marker} didn't start")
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
