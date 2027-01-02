//! Shared helpers factored out of the `src/bin` E2E scripts: pointer
//! inspection, display bounds, Field/Electron fixtures, and loopback HTTP
//! servers for browser tests.

use crate::{
    Control, Rect, Value, cut, fixture, instance, json, osa, out, pid_of, probe, sh, sh_lenient,
    sleep_ms, trunc_u64, windows_of,
};
use agent_screen_model::model::DisplayRole;
use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreate(source: *const std::ffi::c_void) -> *mut std::ffi::c_void;
    fn CGEventGetLocation(event: *mut std::ffi::c_void) -> Point;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *mut std::ffi::c_void);
}

/// Current global pointer position from CoreGraphics.
pub fn cursor() -> Point {
    // SAFETY: `CGEventCreate(null)` returns a retained event owned by this call and released once.
    unsafe {
        let event = CGEventCreate(std::ptr::null());
        let at = CGEventGetLocation(event);
        CFRelease(event);
        at
    }
}

/// PID of the current frontmost application.
pub fn front_pid() -> Option<i32> {
    probe(&["frontpid"]).ok()?.trim().parse().ok()
}

/// PID of a process matching exact name `name` (`pgrep -x`).
pub fn exact_pid(name: &str) -> Option<i32> {
    sh_lenient("/usr/bin/pgrep", &["-x", name])
        .lines()
        .next()
        .and_then(|l| l.trim().parse().ok())
}

/// The bundle id of the app in front, to bring it back with [`activate_bundle`].
pub fn front_bundle_id() -> Option<String> {
    let asn = sh_lenient("/usr/bin/lsappinfo", &["front"]);
    let info = sh_lenient(
        "/usr/bin/lsappinfo",
        &["info", "-only", "bundleid", asn.trim()],
    );
    info.split('"').nth(3).map(String::from)
}

/// Bring the app with bundle id `bundle_id` to the front.
pub fn activate_bundle(bundle_id: &str) {
    osa(&format!("tell application id \"{bundle_id}\" to activate"));
}

/// `pid`'s main window ID, as Accessibility names it, or 0 for none.
pub fn main_window(pid: i32) -> u64 {
    probe(&["mainwindow", &pid.to_string()])
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// `pid`'s normal windows on screen, each with its frame.
pub fn normal_windows(pid: i32) -> Vec<(u64, String)> {
    probe(&["windows", &pid.to_string()])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|w| w["layer"] == 0)
        .filter_map(|w| {
            let frame = format!("{},{},{},{}", w["x"], w["y"], w["width"], w["height"]);
            Some((w["id"].as_u64()?, frame))
        })
        .collect()
}

/// Focused window ID of `pid`, or 0 when unavailable.
pub fn focused_window(pid: i32) -> u64 {
    probe(&["focused", &pid.to_string()])
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// A display's bounds in global points.
pub fn bounds_of(display: u64) -> Result<Rect> {
    let b: Vec<f64> = probe(&["bounds", &display.to_string()])?
        .split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect();
    anyhow::ensure!(b.len() == 4, "no bounds for display {display}");
    Ok([b[0], b[1], b[2], b[3]])
}

/// Whether `window` of `pid` has its center inside `display`'s bounds.
pub fn window_on_display(pid: u32, window: u64, display: u64) -> bool {
    let Ok([x, y, w, h]) = bounds_of(display) else {
        return false;
    };
    windows_of(pid).into_iter().any(|f| {
        let (cx, cy) = (f.x + f.width / 2.0, f.y + f.height / 2.0);
        f.id == window && cx >= x && cy >= y && cx < x + w && cy < y + h
    })
}

/// Poll `test` until it returns true or `seconds` elapse.
pub fn within(seconds: u64, test: impl FnMut() -> bool) -> bool {
    within_every(100, seconds, test)
}

/// [`within`], with `pause_ms` between two tests.
pub fn within_every(pause_ms: u64, seconds: u64, mut test: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(seconds);
    loop {
        if test() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        sleep_ms(pause_ms);
    }
}

/// Kill the processes whose arguments hold `tag`, then wait up to 3 s for
/// each `<tag>-<name>` to be gone.
pub fn kill_tagged(tag: &str, names: &[&str]) {
    sh_lenient("/usr/bin/pkill", &["-KILL", "-f", "--", tag]);
    for name in names {
        // pgrep reads a pattern that starts with "--" as an option.
        let pattern = format!("{}-{name}", tag.trim_start_matches('-'));
        for _ in 0..30 {
            if pid_of(&pattern).is_none() {
                break;
            }
            sleep_ms(100);
        }
    }
}

/// Whether display `holder` has `window` by turn, with no move under way:
/// the move's record is written once the window has settled.
pub fn turn_settled(window: u64, holder: u64) -> bool {
    Control::connect()
        .and_then(|c| c.call("debugTurn", json!({})))
        .ok()
        .and_then(|t| t["slots"].as_array().cloned())
        .is_some_and(|slots| {
            slots
                .iter()
                .any(|s| s["windowId"] == window && s["holder"] == holder && s["moving"] == false)
        })
}

/// The entries of the `turns: [...]` line in a reply's or an error's text.
pub fn turns_in(text: &str) -> Option<Vec<Value>> {
    let at = text.rfind("turns: [")? + "turns: ".len();
    serde_json::Deserializer::from_str(&text[at..])
        .into_iter::<Vec<Value>>()
        .next()?
        .ok()
}

/// Answer `display`'s pending Window Request after 800 ms, as the card's button would.
pub fn answer_window_soon(display: u64, give: bool) -> std::thread::JoinHandle<Result<Value>> {
    std::thread::spawn(move || {
        sleep_ms(800);
        Control::connect()?.call(
            "debugAnswerWindow",
            json!({ "displayId": display, "give": give }),
        )
    })
}

/// Sorted `id x y width height` lines for every online display (including closet/other instances).
pub fn online_display_bounds() -> Result<Vec<String>> {
    let text = sh(
        "/usr/bin/swift",
        &[
            "-e",
            "import CoreGraphics
var ids = [CGDirectDisplayID](repeating: 0, count: 64); var n: UInt32 = 0
CGGetOnlineDisplayList(64, &ids, &n)
for d in ids.prefix(Int(n)) { let b = CGDisplayBounds(d)
print(d, b.origin.x, b.origin.y, b.width, b.height) }",
        ],
    )?;
    let mut lines: Vec<_> = text.lines().map(str::to_string).collect();
    lines.sort();
    Ok(lines)
}

/// An online display, in global points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OnlineDisplay {
    pub id: u64,
    pub role: DisplayRole,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl OnlineDisplay {
    pub fn max_x(&self) -> f64 {
        self.x + self.width
    }
    pub fn max_y(&self) -> f64 {
        self.y + self.height
    }
}

/// Every online display, AeroSpace's closet left out.
pub fn online_displays() -> Result<Vec<OnlineDisplay>> {
    let out = sh(
        "/usr/bin/swift",
        &[
            "-e",
            "import CoreGraphics
var ids = [CGDirectDisplayID](repeating: 0, count: 32); var n: UInt32 = 0
CGGetOnlineDisplayList(32, &ids, &n)
for d in ids.prefix(Int(n)) { let b = CGDisplayBounds(d)
print(d, CGDisplayVendorNumber(d), CGDisplayModelNumber(d), b.origin.x, b.origin.y, b.width, b.height) }",
        ],
    )?;
    Ok(out
        .lines()
        .filter_map(|l| {
            let v: Vec<f64> = l
                .split_whitespace()
                .filter_map(|p| p.parse().ok())
                .collect();
            let [id, vendor, model, x, y, width, height] = v[..] else {
                return None;
            };
            let role = DisplayRole::from_hardware(
                u32::try_from(trunc_u64(vendor)).ok()?,
                u32::try_from(trunc_u64(model)).ok()?,
                false,
            );
            (role != DisplayRole::Closet).then_some(OnlineDisplay {
                id: trunc_u64(id),
                role,
                x,
                y,
                width,
                height,
            })
        })
        .collect())
}

/// Create a default 1280x800 display whose title equals `key`.
pub fn create_display_default(control: &Control, key: &str) -> Result<u64> {
    control.call(
        "createDisplay",
        json!({ "sessionKey": key, "title": key, "width": 1280, "height": 800 }),
    )?["displayId"]
        .as_u64()
        .context("display id")
}

/// Chrome with a fresh `<key>-profile` under target/e2e, showing the web
/// fixture `page` on a new 1100x700 display titled `title`: the display and
/// the window.
pub fn throwaway_chrome(
    control: &Control,
    key: &str,
    title: &str,
    page: &str,
) -> Result<(u64, u64)> {
    let profile = out().join(format!("{key}-profile"));
    fs_err::remove_dir_all(&profile).ok();
    let display = control.call(
        "createDisplay",
        json!({ "sessionKey": key, "title": title, "width": 1100, "height": 700 }),
    )?;
    let id = display["displayId"].as_u64().context("display id")?;
    let page = format!("file://{}", fixture(page).display());
    let launched = control.call(
        "launchApp",
        json!({ "sessionKey": key, "displayId": id, "app": "Google Chrome", "arguments": [
            format!("--user-data-dir={}", profile.display()),
            "--no-first-run", "--no-default-browser-check", page,
        ] }),
    )?;
    let window = launched["window"]["windowId"]
        .as_u64()
        .context("no window")?;
    Ok((id, window))
}

/// The title of `window` as `listWindows` gives it; empty when unlisted.
pub fn window_title(control: &Control, key: &str, id: u64, window: u64) -> Result<String> {
    let listed = control.call("listWindows", json!({ "sessionKey": key, "displayId": id }))?;
    Ok(listed["windows"]
        .as_array()
        .and_then(|w| w.iter().find(|w| w["windowId"] == window))
        .and_then(|w| w["title"].as_str())
        .unwrap_or_default()
        .to_string())
}

/// Quit this checkout's Electron harness processes and optionally pause `wait_ms`.
pub fn quit_electron_harness(wait_ms: u64) {
    let _ = sh_lenient(
        "/usr/bin/pkill",
        &["-f", fixture("electron").to_str().unwrap_or_default()],
    );
    if wait_ms > 0 {
        sleep_ms(wait_ms);
    }
}

/// Find the Electron harness's window entry on `displayId`.
pub fn harness_window(control: &Control, id: &Value) -> Result<Option<Value>> {
    let list = control.call("listWindows", json!({ "displayId": id }))?;
    Ok(list["windows"].as_array().and_then(|w| {
        w.iter()
            .find(|w| w["app"].as_str() == Some("Electron") && w["kind"] == "window")
            .cloned()
    }))
}

/// The test instance's displays log file.
pub fn display_log_path() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(format!(
        "Library/Logs/Agent Screen/displays-{}.log",
        instance().unwrap_or_default()
    ))
}

/// The test instance's displays log; empty when it can't be read.
pub fn e2e_log_text() -> String {
    fs_err::read_to_string(display_log_path()).unwrap_or_default()
}

/// Where the displays log's lines of the app now running begin.
pub fn e2e_log_start() -> usize {
    let text = e2e_log_text();
    let started = text.rfind(" app started ").unwrap_or(0);
    text[..started].rfind('\n').map_or(0, |end| end + 1)
}

/// Center of the Dock icon named `name`, via Accessibility.
pub fn dock_icon(name: &str) -> Option<(f64, f64)> {
    let script = format!(
        r#"import AppKit
let dock = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.dock").first!
let app = AXUIElementCreateApplication(dock.processIdentifier)
func get(_ e: AXUIElement, _ a: String) -> AnyObject? {{ var v: AnyObject?; AXUIElementCopyAttributeValue(e, a as CFString, &v); return v }}
for list in (get(app, "AXChildren") as? [AXUIElement]) ?? [] {{
  for item in (get(list, "AXChildren") as? [AXUIElement]) ?? [] where (get(item, "AXTitle") as? String) == "{name}" {{
    var p = CGPoint.zero; var s = CGSize.zero
    AXValueGetValue(get(item, "AXPosition") as! AXValue, .cgPoint, &p)
    AXValueGetValue(get(item, "AXSize") as! AXValue, .cgSize, &s)
    print(p.x + s.width / 2, p.y + s.height / 2); exit(0)
  }}
}}"#
    );
    let out = sh_lenient("/usr/bin/swift", &["-e", &script]);
    let v: Vec<f64> = out
        .split_whitespace()
        .filter_map(|p| p.parse().ok())
        .collect();
    (v.len() == 2).then(|| (v[0], v[1]))
}

/// AeroSpace's visible and focused workspaces, formatted for equality checks.
pub fn aerospace_visible() -> String {
    let visible = sh_lenient(
        "/opt/homebrew/bin/aerospace",
        &["list-workspaces", "--monitor", "all", "--visible"],
    );
    let focused = sh_lenient(
        "/opt/homebrew/bin/aerospace",
        &["list-workspaces", "--focused"],
    );
    format!(
        "visible {} focused {}",
        visible.split_whitespace().collect::<Vec<_>>().join(","),
        focused.trim()
    )
}

/// Agent Screen's per-instance browser profile folder for `bundle_id`.
pub fn agents_profile_dir(bundle_id: &str) -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    Path::new(&home)
        .join("Library/Application Support/Agent Screen")
        .join(format!(
            "Browser Profiles ({})",
            instance().unwrap_or_default()
        ))
        .join(bundle_id)
}

/// Parse `probe frontsamples` output lines `(ms, pid, name)`.
pub fn parse_fronts(output: &str) -> Vec<(u128, i64, String)> {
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

/// Wait up to 5 s for a Field fixture file to contain non-empty text.
pub fn read_field_file(file: &Path) -> Result<String> {
    for _ in 0..50 {
        if let Ok(text) = fs_err::read_to_string(file)
            && !text.trim().is_empty()
        {
            return Ok(text.trim().to_string());
        }
        sleep_ms(100);
    }
    bail!("Field wrote no {}", file.display())
}

/// Launch `Field.app` in the background with `env` pairs and CLI `marker`, returning its PID.
pub fn open_field_bg(env: &[String], marker: &str) -> Result<u64> {
    let mut args: Vec<String> = ["-n", "-g", "-j"].map(String::from).to_vec();
    for entry in env {
        args.push("--env".into());
        args.push(entry.clone());
    }
    args.push(out().join("Field.app").display().to_string());
    args.push("--args".into());
    args.push(marker.into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    sh("/usr/bin/open", &refs)?;
    for _ in 0..50 {
        let found = sh_lenient("/usr/bin/pgrep", &["-f", "--", marker]);
        if let Some(pid) = found.lines().next().and_then(|l| l.trim().parse().ok()) {
            return Ok(pid);
        }
        sleep_ms(100);
    }
    bail!("Field with {marker} didn't start")
}

/// Percent-decode a URL query component (`+` -> space, `%XX` -> byte).
pub fn percent_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(&s.replace('+', " "))
        .decode_utf8_lossy()
        .into_owned()
}

/// Bind `127.0.0.1:0` and spawn a thread running `handle` for each incoming connection.
pub fn serve_loopback(
    handle: impl Fn(TcpStream) -> Result<()> + Send + Sync + 'static,
) -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").context("bind")?;
    let port = listener.local_addr()?.port();
    let handle = Arc::new(handle);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let handle = handle.clone();
            std::thread::spawn(move || {
                handle(stream).ok();
            });
        }
    });
    Ok(port)
}

/// Read the HTTP request path (and drain headers) from `stream`.
pub fn read_http_path(stream: &TcpStream) -> Result<String> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut line = String::new();
    while reader.read_line(&mut line)? > 2 {
        line.clear();
    }
    Ok(first.split_whitespace().nth(1).unwrap_or("/").to_string())
}

/// Write a `200 OK` no-store HTTP response with the given MIME type to `stream`.
pub fn write_http_ok(stream: &mut TcpStream, content_type: &str, body: &str) -> Result<()> {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    Ok(())
}

/// Write a `200 OK` HTML no-store response to `stream`.
pub fn write_html_ok(stream: &mut TcpStream, body: &str) -> Result<()> {
    write_http_ok(stream, "text/html", body)
}

/// Serve `agent_page` at `/agent` and record `/log?e=...` events into `log`.
pub fn serve_agent_page(agent_page: &'static str, log: Arc<Mutex<Vec<String>>>) -> Result<u16> {
    serve_loopback(move |mut stream| {
        let path = read_http_path(&stream)?;
        let body = match path.split_once('?') {
            Some(("/log", query)) => {
                let event = query.strip_prefix("e=").unwrap_or_default();
                log.lock().push(percent_decode(event));
                ""
            }
            _ if path == "/agent" => agent_page,
            _ => "",
        };
        write_html_ok(&mut stream, body)
    })
}

/// Poll `log` from index `from` until `event` appears or `ms` elapses.
pub fn seen_event(log: &Arc<Mutex<Vec<String>>>, from: usize, event: &str, ms: u64) -> bool {
    let started = Instant::now();
    loop {
        if log
            .lock()
            .get(from..)
            .unwrap_or_default()
            .iter()
            .any(|e| e == event)
        {
            return true;
        }
        if started.elapsed() > Duration::from_millis(ms) {
            return false;
        }
        sleep_ms(100);
    }
}

/// Slice of events appended to `log` starting at `from`.
pub fn since_events(log: &Arc<Mutex<Vec<String>>>, from: usize) -> Vec<String> {
    log.lock().get(from..).unwrap_or_default().to_vec()
}

/// Current length of an event log.
pub fn mark_log<T>(log: &Arc<Mutex<Vec<T>>>) -> usize {
    log.lock().len()
}

/// Format a control-socket reply for test diagnostics.
pub fn said_reply(reply: &Result<Value>) -> String {
    match reply {
        Ok(v) => v.to_string(),
        Err(e) => format!("error: {e}"),
    }
}

/// Posted: the answer names no accessibility route.
pub fn posted(reply: &Result<Value>) -> bool {
    reply
        .as_ref()
        .is_ok_and(|v| v.get("route").is_none_or(|r| r != "accessibility"))
}

/// A window state's tree, for the session `key`.
pub fn window_tree(control: &Control, key: &str, id: &Value, window: u64) -> Result<String> {
    let state = control.call(
        "windowState",
        json!({ "sessionKey": key, "displayId": id, "windowId": window }),
    )?;
    Ok(state["tree"].as_str().unwrap_or_default().to_string())
}

/// The center of the element labelled `label` in a `windowState` tree.
pub fn element_center(tree: &str, label: &str) -> Result<(i64, i64)> {
    Ok(element_line(tree, label)?.1)
}

/// The line of the element labelled `label` in a `windowState` tree, and
/// its center.
pub fn element_line(tree: &str, label: &str) -> Result<(String, (i64, i64))> {
    let line = tree
        .lines()
        .find(|l| l.contains(&format!("\"{label}\"")))
        .with_context(|| format!("no {label} in the tree:\n{}", cut(tree, 2000)))?;
    let at = line
        .split(" at (")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .with_context(|| format!("no position in {line}"))?;
    let (x, y) = at.split_once(',').context("x,y")?;
    Ok((line.to_string(), (x.trim().parse()?, y.trim().parse()?)))
}
