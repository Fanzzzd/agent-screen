//! An element number read in one chat is refused in the next (#699), and one
//! of an Apple control that fails to say its description or subrole works
//! (#723).
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e staleelement
//!
//! One display, the owned Electron fixture, `TextEdit` and Calculator; no real
//! input. Leaves out `TextEdit` or Calculator when it already runs, as it may
//! be yours, and quits the one it opened.

use std::process::ExitCode;

use agent_screen_tests::{
    McpClient, ToolResult, allow_on_your_screen, check, e2e_main, e2e_println, fixture, json,
    kill_ours, listening, out, pid_of, run, running, sh, skip, sleep_ms, start_test_app,
    stop_test_app,
};
use anyhow::{Context, Result};
use regex::Regex;

fn main() -> ExitCode {
    e2e_main(|| {
        let electron = std::env::var("E2E_ELECTRON")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| out().join("Electron.app"));
        if !electron.exists() {
            skip("no owned Electron.app fixture");
        }
        run(|| {
            if listening() {
                skip("the test instance is already running");
            }
            if running("Electron") {
                skip("Electron is already running and may belong to another task");
            }
            allow_on_your_screen(
                "Electron",
                800,
                "the cold-start fixture may show before its first accessibility response",
            );
            start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
            let result = test(&electron);
            kill_ours(fixture("electron"));
            sleep_ms(500);
            stop_test_app();
            result
        })
    })
}

struct View<'a> {
    client: &'a McpClient,
    id: u64,
    window: u64,
}

impl<'a> View<'a> {
    /// The window `app` opened on display `id`.
    fn of(client: &'a McpClient, id: u64, app: &str) -> Result<Self> {
        let window = client
            .call("list_windows", json!({ "display_id": id }))?
            .windows()
            .unwrap_or_default()
            .into_iter()
            .find(|w| w.app == app)
            .with_context(|| format!("no {app} window"))?
            .window_id;
        Ok(Self { client, id, window })
    }

    fn read(&self) -> Result<ToolResult> {
        self.client.tool(
            "get_window_state",
            json!({ "display_id": self.id, "window_id": self.window, "image": false }),
        )
    }

    fn read_below(&self, root: u64) -> Result<ToolResult> {
        self.client.tool(
            "get_window_state",
            json!({ "display_id": self.id, "window_id": self.window, "image": false, "root": root }),
        )
    }

    fn act(&self, element: u64, action: &str, value: Option<&str>) -> Result<ToolResult> {
        let mut args = json!({
            "display_id": self.id,
            "window_id": self.window,
            "element": element,
            "action": action,
            "result": "none",
        });
        if let Some(value) = value {
            args["value"] = json!(value);
        }
        self.client.tool("act_on_element", args)
    }

    /// Text sent through `number` is refused, and no chat gets it.
    fn check_refused(&self, name: &str, number: u64, drafts: &str) -> Result<()> {
        let refused = self.act(number, "set_value", Some("lost"))?;
        let after = self.read()?;
        let text = refused.first_text();
        check(
            name,
            refused.is_error
                && text.contains("stale_element")
                && !["Alice", "Bob", "Carol", "Message"]
                    .iter()
                    .any(|private| text.contains(private))
                && after.first_text().contains(drafts),
            format!("{text}\n{}", after.first_text()),
        );
        Ok(())
    }
}

fn number(state: &ToolResult, label: &str) -> Result<u64> {
    let line = Regex::new(&format!(
        r#"(?m)^\s*\[(\d+)\] \S+ "{}"(?: |$)"#,
        regex::escape(label)
    ))?;
    let found = line
        .captures(state.first_text())
        .with_context(|| format!("no {label} in\n{}", state.first_text()))?;
    Ok(found[1].parse()?)
}

fn test(electron: &std::path::Path) -> Result<()> {
    let client = McpClient::start(&[])?;
    let id = client
        .call("create_display", json!({ "width": 1280, "height": 800 }))?
        .display_id()
        .context("display id")?;
    chats(&client, id, electron)?;
    unless_yours(&client, id, "TextEdit", text_edit)?;
    unless_yours(&client, id, "Calculator", calculator)?;
    client.call("end_display", json!({ "display_id": id }))?;
    client.close();
    Ok(())
}

/// Only the instance started with this run's marker belongs to us.
fn unless_yours(
    client: &McpClient,
    id: u64,
    app: &str,
    body: fn(&View<'_>) -> Result<()>,
) -> Result<()> {
    if running(app) {
        e2e_println!("  left out: {app} is already running and may be yours");
        return Ok(());
    }
    allow_on_your_screen(app, 800, "its first window opens on your screen and moves");
    let marker = format!("StaleElement{app}{}", std::process::id());
    let mut arguments = vec![
        "-AppleLanguages",
        "(en)",
        "-ApplePersistenceIgnoreState",
        "YES",
    ];
    if app == "TextEdit" {
        arguments.extend(["-NSShowAppCentricOpenPanelInsteadOfUntitledFile", "NO"]);
    }
    arguments.extend(["-AgentScreenTest", &marker]);
    let launched = client.call(
        "launch_app",
        json!({ "display_id": id, "app": app, "arguments": arguments }),
    )?;
    anyhow::ensure!(
        !launched.is_error && launched.get("wasRunning") == false,
        "expected a fresh {app}: {}",
        launched.first_text()
    );
    let pattern = format!("/MacOS/{app} .* -AgentScreenTest {marker}$");
    let pid = pid_of(&pattern).context("no marked test process")?;
    let mut owned = None;
    let result = (|| {
        let window = launch_window(client, id, app, &launched)?;
        anyhow::ensure!(
            agent_screen_tests::app_window_ids(pid)?.contains(&window),
            "the marked {app} process does not own window {window}"
        );
        owned = Some(window);
        let view = View { client, id, window };
        let result = body(&view);
        if pid_of(&pattern) == Some(pid) && app == "TextEdit" {
            close_document(&view)?;
        }
        result
    })();
    quit_marked(app, &pattern, pid, owned)?;
    result
}

fn launch_window(client: &McpClient, id: u64, app: &str, launched: &ToolResult) -> Result<u64> {
    if let Some(window) = launched.window() {
        return Ok(window.window_id);
    }
    anyhow::ensure!(
        launched.get("pending_late_window") == true,
        "{}",
        launched.first_text()
    );
    let start = std::time::Instant::now();
    loop {
        if let Ok(view) = View::of(client, id, app) {
            return Ok(view.window);
        }
        anyhow::ensure!(start.elapsed().as_secs() < 30, "no {app} window");
        sleep_ms(250);
    }
}

fn quit_marked(app: &str, pattern: &str, pid: u32, owned: Option<u64>) -> Result<()> {
    if pid_of(pattern) == Some(pid) {
        if agent_screen_tests::app_window_ids(pid)
            .with_context(|| format!("leaving {app} running because its windows are unknown"))?
            .iter()
            .any(|&id| Some(id) != owned)
        {
            anyhow::bail!("leaving {app} running because it has another window");
        }
        let quit = format!(
            "ObjC.import('AppKit'); $.NSRunningApplication.runningApplicationWithProcessIdentifier({pid}).terminate"
        );
        sh("/usr/bin/osascript", &["-l", "JavaScript", "-e", &quit])?;
        for _ in 0..50 {
            if pid_of(pattern) != Some(pid) {
                return Ok(());
            }
            sleep_ms(100);
        }
        anyhow::bail!("{app} test process did not quit");
    }
    Ok(())
}

/// Close only the test window. Its save sheet belongs to that same window.
fn close_document(view: &View<'_>) -> Result<()> {
    let state = view.read()?;
    let close = Regex::new(r"(?m)^\s*\[(\d+)\] button\(closebutton\)")?;
    let button = close
        .captures(state.first_text())
        .context("no document close button")?[1]
        .parse()?;
    let pressed = view.act(button, "press", None)?;
    anyhow::ensure!(!pressed.is_error, "{}", pressed.first_text());
    for _ in 0..30 {
        sleep_ms(100);
        let sheet = view.read()?;
        if sheet.is_error {
            break;
        }
        if let Ok(delete) = number(&sheet, "Delete") {
            let pressed = view.act(delete, "press", None)?;
            anyhow::ensure!(!pressed.is_error, "{}", pressed.first_text());
            break;
        }
    }
    Ok(())
}

/// `AppKit` fails to give the description of an unlabelled text view, every
/// time it is read.
fn text_edit(document: &View<'_>) -> Result<()> {
    let View { client, id, .. } = document;
    sleep_ms(700);
    let state = document.read()?;
    let line = Regex::new(r"(?m)^\s*\[(\d+)\] textarea\b")?;
    let text: u64 = line
        .captures(state.first_text())
        .with_context(|| format!("no text area in\n{}", state.first_text()))?[1]
        .parse()?;
    check(
        "a text area with no description reads whole",
        !state.first_text().contains("partial read error"),
        state.first_text(),
    );
    let focused = document.act(text, "focus", None)?;
    let typed = document.act(text, "set_value", Some("first"))?;
    let after = document.read()?;
    check(
        "it takes focus and text",
        !focused.is_error && !typed.is_error && after.first_text().contains("first"),
        format!(
            "{}\n{}\n{}",
            focused.first_text(),
            typed.first_text(),
            after.first_text()
        ),
    );
    let below = document.read_below(text)?;
    check(
        "it is a root to read below",
        !below.is_error && below.first_text().contains(&format!("[{text}] textarea")),
        below.first_text(),
    );

    client.tool(
        "computer",
        json!({ "display_id": id, "action": "key", "text": "Down", "screenshot": false }),
    )?;
    sleep_ms(300);
    let refused = document.act(text, "set_value", Some("lost"))?;
    client.tool(
        "wait_for_change",
        json!({ "display_id": id, "window_id": document.window, "timeout_seconds": 1 }),
    )?;
    let kept = document.act(text, "read_text", None)?;
    check(
        "a key that may open another document refuses its number",
        refused.is_error
            && refused.first_text().contains("stale_element")
            && !kept.is_error
            && kept.text().contains("first"),
        format!("{}\n{}", refused.first_text(), kept.text()),
    );
    let again = document.act(text, "set_value", Some("second"))?;
    let after = document.read()?;
    check(
        "its number works again after wait_for_change",
        !again.is_error && after.first_text().contains("second"),
        format!("{}\n{}", again.first_text(), after.first_text()),
    );
    Ok(())
}

/// `AppKit` fails to give the subrole of these toolbar buttons, every time it
/// is read.
fn calculator(window: &View<'_>) -> Result<()> {
    let mut expected = None;
    for step in 0..3 {
        let start = std::time::Instant::now();
        let (state, sidebar) = loop {
            let state = window.read()?;
            if let Some(label) = ["Show Sidebar", "Hide Sidebar"]
                .into_iter()
                .find(|label| number(&state, label).is_ok() && expected.is_none_or(|s| s == *label))
                && number(&state, "Mode").is_ok()
            {
                break (state, label);
            }
            anyhow::ensure!(
                start.elapsed().as_secs() < 5,
                "toolbar not ready: {}",
                state.first_text()
            );
            sleep_ms(100);
        };
        check(
            "buttons with no subrole read whole",
            !state.first_text().contains("partial read error"),
            state.first_text(),
        );
        // Toggle twice, waiting for the new label before each press.
        let name = if step == 2 { "Mode" } else { sidebar };
        expected = Some(if sidebar == "Show Sidebar" {
            "Hide Sidebar"
        } else {
            "Show Sidebar"
        });
        let button = number(&state, name)?;
        let below = window.read_below(button)?;
        check(
            &format!("{name} is a root to read below"),
            !below.is_error && below.first_text().contains(&format!("[{button}]")),
            below.first_text(),
        );
        let pressed = window.act(button, "press", None)?;
        check(
            &format!("{name} takes a press"),
            !pressed.is_error,
            pressed.first_text(),
        );
    }
    Ok(())
}

fn chats(client: &McpClient, id: u64, electron: &std::path::Path) -> Result<()> {
    client.call(
        "launch_app",
        json!({
            "display_id": id,
            "app": electron.to_str(),
            "arguments": [fixture("electron").to_str()],
            "environment": {
                "HARNESS_PAGE": "chats.html", "HARNESS_BACKGROUND": "1",
                "HARNESS_DISPLAY": id.to_string(), "HARNESS_SIZE": "900x600"
            }
        }),
    )?;
    sleep_ms(700);
    let chats = View::of(client, id, "Electron")?;
    // The first AX read requests Chromium's full accessibility tree.
    chats.read()?;
    sleep_ms(300);
    let alice = chats.read()?;
    let message = number(&alice, "Message")?;
    let ping = number(&alice, "Ping")?;

    let first = chats.act(message, "set_value", Some("a"))?;
    let second = chats.act(message, "set_value", Some("ab"))?;
    let typed = chats.read()?;
    check(
        "edits keep the number of the field they go to",
        !first.is_error && !second.is_error && typed.first_text().contains("Alice=ab Bob= Carol="),
        typed.first_text(),
    );

    let opened = chats.act(number(&typed, "Open Bob")?, "press", None)?;
    sleep_ms(300);
    check(
        "a named button takes a press",
        !opened.is_error,
        opened.first_text(),
    );
    chats.check_refused(
        "a new window title refuses the number of the chat before",
        message,
        "Alice=ab Bob= Carol=",
    )?;

    let bob = number(&chats.read()?, "Message")?;
    chats.act(bob, "focus", None)?;
    client.tool(
        "computer",
        json!({ "display_id": id, "action": "key", "text": "Down", "screenshot": false }),
    )?;
    sleep_ms(300);
    let pinged = chats.act(ping, "press", None)?;
    check(
        "a named button keeps its number after a key",
        !pinged.is_error,
        pinged.first_text(),
    );
    chats.check_refused(
        "a key that may open another chat refuses the number too",
        bob,
        "Alice=ab Bob= Carol=",
    )?;

    let carol = number(&chats.read()?, "Message")?;
    let sent = chats.act(carol, "set_value", Some("c"))?;
    let after = chats.read()?;
    check(
        "the number of a new read works in the chat that is open",
        !sent.is_error && after.first_text().contains("Alice=ab Bob= Carol=c"),
        after.first_text(),
    );
    Ok(())
}
