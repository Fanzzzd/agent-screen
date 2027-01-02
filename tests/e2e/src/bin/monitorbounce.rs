//! Attaching a monitor moves an Agent Display to a new parked spot, and its
//! windows go with it, also those whose app answers the change by shrinking
//! them onto the main screen, as a browser does (#785).
//!
//! `tools/monitor.swift` attaches a virtual display of another maker beside
//! the main one: a monitor of the user's to every rule. Field answers each
//! display change with `FIELD_BOUNCE_MS`.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e monitorbounce
//!
//! Makes 5 displays, one after the other, and attaches a monitor beside each,
//! which moves the main screen's neighbors for about 10 s each time: run it in
//! a VM, or while the user is away.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use agent_screen_tests::{
    Frame, McpClient, allow_on_your_screen, check, e2e_println, field_app, json, pid_of, run_e2e,
    sh, sleep_ms, start_test_app, stop_test_app, tool, windows_of,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    run_e2e(|| {
        let field = field_app()?;
        let monitor = tool("monitor")?;
        allow_on_your_screen("Field", 40_000, "Field moves its windows there itself");
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test(&field, &monitor);
        stop_test_app();
        result
    })
}

/// A process the script started itself, ended with it.
struct Ours(Child);

impl Drop for Ours {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

/// A Field of the script's, by what it does as the displays change.
struct Field {
    name: &'static str,
    pid: u32,
    /// None for one that `launch_app` started.
    own: Option<Ours>,
}

/// Its window would otherwise stay on the main screen into the next script.
impl Drop for Field {
    fn drop(&mut self) {
        if self.own.is_none() {
            sh("/bin/kill", &["-9", &self.pid.to_string()]).ok();
        }
    }
}

impl Field {
    fn frame(&self) -> Option<Frame> {
        windows_of(self.pid)
            .into_iter()
            .find(|w| w.layer == 0 && w.width > 100.0)
    }

    /// Started by the script with its window on `display`, if any, so no
    /// placement records it.
    fn unrecorded(
        app: &Path,
        name: &'static str,
        display: Option<u64>,
        bounce_ms: Option<u64>,
    ) -> Result<Self> {
        let mut command = Command::new(app.join("Contents/MacOS/Field"));
        command.env("FIELD_TITLE", name).stdin(Stdio::null());
        if let Some(id) = display {
            command.env("FIELD_DISPLAY", id.to_string());
        }
        if let Some(ms) = bounce_ms {
            command.env("FIELD_BOUNCE_MS", ms.to_string());
        }
        let child = command.spawn().context("start Field")?;
        Ok(Self {
            name,
            pid: child.id(),
            own: Some(Ours(child)),
        })
    }

    /// Launched onto `display`, which records its window.
    fn recorded(
        client: &McpClient,
        app: &Path,
        name: &'static str,
        display: u64,
        bounce_ms: u64,
    ) -> Result<Self> {
        let app = app.to_string_lossy();
        let marker = format!("--{name}-{}", std::process::id());
        client.call(
            "launch_app",
            json!({ "display_id": display, "app": app, "arguments": [marker], "environment": {
                "FIELD_DISPLAY": display.to_string(),
                "FIELD_TITLE": name,
                "FIELD_BOUNCE_MS": bounce_ms.to_string(),
                "FIELD_LIFETIME_MS": "90000",
            } }),
        )?;
        let executable = format!("{app}/Contents/MacOS/Field");
        let pid = pid_of(&format!("^{} {marker}( |$)", regex::escape(&executable)))
            .context("the Field launch_app started")?;
        Ok(Self {
            name,
            pid,
            own: None,
        })
    }
}

/// A display's bounds: x, y, width, height in points.
fn bounds(display: &str) -> Result<[f64; 4]> {
    let text = sh(tool("origin")?, &[display])?;
    let n: Vec<f64> = text
        .split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect();
    n.try_into()
        .map_err(|n| anyhow::anyhow!("bounds of {display}: {n:?}"))
}

fn on_main_screen(frame: &Frame, display: [f64; 4]) -> bool {
    frame.y > 0.0 && frame.x + frame.width / 2.0 < display[0]
}

/// `frame` measured from its display's corner.
fn within(frame: &Frame, display: [f64; 4]) -> [f64; 4] {
    [
        frame.x - display[0],
        frame.y - display[1],
        frame.width,
        frame.height,
    ]
}

fn attach_monitor(monitor: &Path, lift: &str) -> Result<(Ours, String)> {
    let mut child = Command::new(monitor)
        .args(["1600", "900", lift])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("start the monitor")?;
    let out = child.stdout.take().context("the monitor's output")?;
    let child = Ours(child);
    let mut id = String::new();
    BufReader::new(out).read_line(&mut id)?;
    Ok((child, id.trim().to_string()))
}

/// Beside the main display macOS moves the Agent Display to a spot that needs
/// no parking; 300 points higher, Agent Screen may have to park it itself.
fn test(field: &Path, monitor: &Path) -> Result<()> {
    let client = McpClient::start(&[])?;
    for (lift, names) in [
        ("0", ["beside-now", "beside-late"]),
        ("300", ["higher-now", "higher-late"]),
    ] {
        e2e_println!("\nmonitor {lift} points higher than the main display");
        round(&client, field, monitor, lift, names)?;
    }
    for by in [Touch::Drag, Touch::Shortcut, Touch::Earlier] {
        touched(&client, field, monitor, by)?;
    }
    client.close();
    Ok(())
}

/// How the user moves windows themselves.
#[derive(Clone, Copy, Debug)]
enum Touch {
    /// The button goes down before the displays change.
    Drag,
    /// A window manager's, with Control, Option and Command.
    Shortcut,
    /// The windows are on the main screen well before the displays change.
    Earlier,
}

/// Windows that turn up on the main screen while the user drags or presses
/// shortcuts stay there: the user may have moved them (#413).
fn touched(client: &McpClient, field: &Path, monitor: &Path, by: Touch) -> Result<()> {
    e2e_println!("\n{by:?} as the monitor comes");
    let made = client.call("create_display", json!({ "width": 1280, "height": 800 }))?;
    let id = made.display_id().context("display id")?;
    let (recorded, taken) = match by {
        Touch::Drag => ("drag", "dragged-before"),
        Touch::Shortcut => ("shortcut", "sent-before"),
        Touch::Earlier => ("earlier", "earlier-too"),
    };
    let on_display = [
        Field::recorded(client, field, recorded, id, 0)?,
        Field::unrecorded(field, "unrecorded", Some(id), Some(0))?,
        Field::recorded(client, field, taken, id, 0)?,
    ];
    sleep_ms(15_000);
    let args: &[&str] = match by {
        Touch::Drag => &["sweep", "640", "700", "3800"],
        Touch::Shortcut => &["key", "123", "1835008"],
        Touch::Earlier => &["where"],
    };
    // A drag lasts through the change; a shortcut is pressed again and again.
    let mut pressing = Command::new("/bin/sh")
        .args([
            "-c",
            r#"end=$(($(date +%s) + 4)); hid=$1; shift
            "$hid" "$@"
            [ "$1" != key ] || while [ $(date +%s) -lt $end ]; do "$hid" "$@"; done"#,
        ])
        .args(["sh".as_ref(), tool("hid")?.as_os_str()])
        .args(args)
        .spawn()
        .context("press")
        .map(Ours)?;
    sleep_ms(200);
    let (sent, ahead) = match by {
        Touch::Earlier => (&on_display[..], 3000),
        // The last one, about when the windows are noted again.
        _ => (&on_display[2..], 1200),
    };
    for field in sent {
        sh("/bin/kill", &["-USR1", &field.pid.to_string()])?;
    }
    sleep_ms(ahead);
    let attached = attach_monitor(monitor, "0")?;
    pressing.0.wait()?;
    sleep_ms(5000);
    let display = bounds(&id.to_string())?;
    for field in &on_display {
        let frame = field
            .frame()
            .with_context(|| format!("{}'s window", field.name))?;
        check(
            &format!(
                "the {} window stays where the user may have put it",
                field.name
            ),
            on_main_screen(&frame, display),
            format!("display {display:?}, window {frame:?}"),
        );
    }
    drop(attached);
    sleep_ms(3000);
    client.call("end_display", json!({ "display_id": id }))?;
    Ok(())
}

fn round(
    client: &McpClient,
    field: &Path,
    monitor: &Path,
    lift: &str,
    [now, late]: [&'static str; 2],
) -> Result<()> {
    let made = client.call("create_display", json!({ "width": 1280, "height": 800 }))?;
    let id = made.display_id().context("display id")?;
    let on_display = [
        Field::recorded(client, field, now, id, 0)?,
        Field::recorded(client, field, late, id, 250)?,
        Field::unrecorded(field, "unrecorded", Some(id), Some(0))?,
        Field::unrecorded(field, "unrecorded-late", Some(id), Some(250))?,
    ];
    let users = Field::unrecorded(field, "users", None, None)?;
    // The display's own regather and the launches' watches end first.
    sleep_ms(15_000);

    let display = id.to_string();
    let parked = bounds(&display)?;
    let before = on_display
        .iter()
        .map(|f| f.frame().with_context(|| format!("{}'s window", f.name)))
        .collect::<Result<Vec<_>>>()?;
    let users_before = users.frame().context("the user's window")?;
    let start = Instant::now();
    let (attached, monitor_id) = attach_monitor(monitor, lift)?;
    let mut seen = String::new();
    while start.elapsed() < Duration::from_secs(8) {
        let now = format!(
            "display {:?} {}",
            bounds(&display)?,
            on_display
                .iter()
                .map(|f| f.frame().map_or_else(
                    || format!("{} gone", f.name),
                    |w| format!(
                        "{} {:.0},{:.0} {:.0}x{:.0}",
                        f.name, w.x, w.y, w.width, w.height
                    )
                ))
                .collect::<Vec<_>>()
                .join("; ")
        );
        if now != seen {
            e2e_println!("  {:>5} ms: {now}", start.elapsed().as_millis());
            seen = now;
        }
        sleep_ms(30);
    }
    let moved = bounds(&display)?;
    check(
        "attaching a monitor moves the Agent Display",
        moved[..2] != parked[..2],
        format!("monitor {monitor_id}: {parked:?} -> {moved:?}"),
    );
    for (field, before) in on_display.iter().zip(&before) {
        let (want, now) = (within(before, parked), field.frame());
        let now = now.map(|w| within(&w, moved));
        check(
            &format!(
                "the {} window keeps its place and size on the display",
                field.name
            ),
            now.is_some_and(|now| now.iter().zip(want).all(|(a, b)| (a - b).abs() <= 2.0)),
            format!("wanted {want:?}, got {now:?}"),
        );
    }
    let users_now = users.frame().context("the user's window")?;
    check(
        "a window on the user's screen stays there",
        (users_now.x, users_now.y) == (users_before.x, users_before.y),
        format!(
            "{},{} -> {},{}",
            users_before.x, users_before.y, users_now.x, users_now.y
        ),
    );

    drop(attached);
    sleep_ms(3000);
    client.call("end_display", json!({ "display_id": id }))?;
    Ok(())
}
