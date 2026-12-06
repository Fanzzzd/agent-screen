//! Xcode iOS Simulator backend (`xcrun simctl` + `Simulator.app`).
//!
//! Uses `xcrun simctl io <udid> screenshot` for crisp exact-pixel screenshots
//! (even if Simulator.app is occluded), `simctl` for app launch and URLs,
//! and SkyLight background window input into the matching `Simulator.app` window
//! for taps, swipes, typing, and hardware shortcuts (`⇧⌘H`, `⌘L`).

use super::{ActionKind, ActionOutput, ActionRequest, PhoneShot, frame, window_input};
use crate::mac::windows;
use crate::model::Rect;
use agent_screen_model::phone::{
    PhoneInfo, PhoneKey, PhonePlatform, SimulatorWindowLookup, ios_sim_id, lookup_simulator_window,
    scroll_to_swipe,
};
use agent_screen_model::phone_tree::PhoneTree;
use objc2_core_graphics::CGEventFlags;
use serde_json::Value;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const XCRUN: &str = "/usr/bin/xcrun";
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(5);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(8);
const CMD_TIMEOUT: Duration = Duration::from_secs(12);
const SIM_TITLEBAR_INSET: f64 = 28.0;

/// Discover all currently booted iOS Simulators.
pub fn discover() -> Vec<PhoneInfo> {
    let Ok(out) = super::run_cmd_with_timeout(
        Path::new(XCRUN),
        &["simctl", "list", "devices", "booted", "-j"],
        DISCOVER_TIMEOUT,
    ) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let Ok(json) = serde_json::from_slice::<Value>(&out.stdout) else {
        return Vec::new();
    };
    let Some(runtimes) = json.get("devices").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut phones = Vec::new();
    for (runtime_id, list) in runtimes {
        if !runtime_id.contains("iOS") {
            continue;
        }
        let os_version = parse_runtime_version(runtime_id);
        let Some(devices) = list.as_array() else {
            continue;
        };
        for dev in devices {
            if dev.get("state").and_then(Value::as_str) != Some("Booted") {
                continue;
            }
            let Some(udid) = dev.get("udid").and_then(Value::as_str) else {
                continue;
            };
            let name = dev
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("iOS Simulator")
                .to_string();
            let screen_size = screen_size(udid);
            phones.push(PhoneInfo {
                id: ios_sim_id(udid),
                platform: PhonePlatform::IosSimulator,
                name: format!("{name} (Simulator)"),
                serial: udid.to_string(),
                os_version: os_version.clone(),
                screen_size,
                available: true,
                status_note: None,
                is_physical: false,
            });
        }
    }
    phones
}

/// A booted simulator's screen size in pixels, measured from one screenshot
/// and remembered, so discovery doesn't take a screenshot every tick. A
/// failed measurement waits [`SIZE_RETRY`] before the next screenshot.
fn screen_size(udid: &str) -> (u32, u32) {
    const FALLBACK: (u32, u32) = (1179, 2556);
    type Sizes = HashMap<String, Result<(u32, u32), Instant>>;
    static SIZES: OnceLock<Mutex<Sizes>> = OnceLock::new();
    let sizes = SIZES.get_or_init(Default::default);
    match sizes.lock().unwrap_or_else(|e| e.into_inner()).get(udid) {
        Some(Ok(size)) => return *size,
        Some(Err(at)) if at.elapsed() < SIZE_RETRY => return FALLBACK,
        _ => {}
    }
    let measured = capture(udid).map(|shot| (shot.width, shot.height));
    let entry = measured.as_ref().copied().map_err(|_| Instant::now());
    sizes
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(udid.to_string(), entry);
    measured.unwrap_or(FALLBACK)
}

/// How long a failed screen-size measurement stands before discovery
/// takes another screenshot.
const SIZE_RETRY: Duration = Duration::from_secs(30);

fn parse_runtime_version(runtime_id: &str) -> Option<String> {
    // e.g. "com.apple.CoreSimulator.SimRuntime.iOS-18-2" -> "iOS 18.2"
    let tail = runtime_id.rsplit('.').next()?;
    let ver = tail.strip_prefix("iOS-")?;
    Some(format!("iOS {}", ver.replace('-', ".")))
}

enum SimulatorWindowError {
    NotFound,
    Ambiguous(usize),
}

/// The unique `Simulator.app` window showing `device_name` (and matching
/// `os_version` when the title carries a runtime suffix). Refuses ambiguous
/// multi-window matches so input and streaming never route to the wrong
/// simulator.
fn find_simulator_window(
    device_name: &str,
    os_version: Option<&str>,
) -> Result<windows::Window, SimulatorWindowError> {
    let candidates: Vec<windows::Window> = windows::all()
        .into_iter()
        .filter(|w| w.app == "Simulator" && w.layer == 0 && w.bounds.width >= 150.0)
        .collect();
    let entries: Vec<(&str, usize)> = candidates
        .iter()
        .enumerate()
        .map(|(idx, w)| (w.title.as_str(), idx))
        .collect();
    match lookup_simulator_window(&entries, device_name, os_version) {
        SimulatorWindowLookup::Unique(&idx) => Ok(candidates.into_iter().nth(idx).unwrap()),
        SimulatorWindowLookup::NotFound => Err(SimulatorWindowError::NotFound),
        SimulatorWindowLookup::Ambiguous(count) => {
            log::warn!(
                "ios_sim: refusing ambiguous Simulator.app window lookup for {device_name:?} ({os_version:?}): {count} windows matched"
            );
            Err(SimulatorWindowError::Ambiguous(count))
        }
    }
}

fn sim_content_rect(win: &windows::Window) -> Rect {
    let top = SIM_TITLEBAR_INSET.min(win.bounds.height * 0.10);
    Rect::new(
        win.bounds.x,
        win.bounds.y + top,
        win.bounds.width,
        (win.bounds.height - top).max(1.0),
    )
}

/// Return the live `Simulator.app` window target, full bounds, and content rect
/// (excluding the macOS titlebar) for zero-latency Viewer input forwarding.
pub fn window_and_content(
    device_name: &str,
    os_version: Option<&str>,
) -> Option<(crate::model::WindowTarget, Rect, Rect)> {
    let win = find_simulator_window(device_name, os_version).ok()?;
    let content = sim_content_rect(&win);
    Some((win.target, win.bounds, content))
}

/// Return `(window_id, (width_pt, height_pt))` of the matching `Simulator.app`
/// window so `PhoneStreams` can attach a native 60 FPS `SCStream` to it.
pub fn stream_window(device_name: &str, os_version: Option<&str>) -> Option<(u32, (u32, u32))> {
    let win = find_simulator_window(device_name, os_version).ok()?;
    Some((
        win.target.window_id,
        (
            win.bounds.width.round().max(2.0) as u32,
            win.bounds.height.round().max(2.0) as u32,
        ),
    ))
}

/// Capture an exact-pixel PNG from a booted iOS Simulator using `simctl io`.
///
/// Writes to a unique temporary file instead of `-` because `simctl io` treats
/// `-` as a literal filename rather than stdout.
pub fn capture(udid: &str) -> Result<PhoneShot, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);

    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp =
        std::env::temp_dir().join(format!("agent-screen-sim-{}-{seq}.png", std::process::id()));
    let args = [
        OsString::from("simctl"),
        OsString::from("io"),
        OsString::from(udid),
        OsString::from("screenshot"),
        OsString::from("--type=png"),
        tmp.as_os_str().to_os_string(),
    ];
    let out = super::run_cmd_with_timeout(Path::new(XCRUN), &args, CAPTURE_TIMEOUT);
    let bytes = std::fs::read(&tmp);
    let _ = std::fs::remove_file(&tmp);
    let out = out.map_err(|e| format!("failed to run xcrun simctl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            "xcrun simctl screenshot failed".into()
        } else {
            err
        });
    }
    let png = bytes.map_err(|e| format!("failed to read simctl screenshot: {e}"))?;
    let (width, height) = frame::png_dimensions(&png)
        .ok_or_else(|| "simctl screenshot did not return a valid PNG".to_string())?;
    Ok(PhoneShot { png, width, height })
}

pub fn ui_tree(_udid: &str) -> Result<PhoneTree, String> {
    Err(
        "iOS Simulator does not expose a native UI hierarchy over simctl without WebDriverAgent. Use computer with screenshot and coordinates."
            .to_string(),
    )
}

pub fn perform(info: &PhoneInfo, req: &ActionRequest) -> Result<ActionOutput, String> {
    let udid = &info.serial;
    let mut note = None;
    let mut apps = None;

    match req.kind {
        ActionKind::LaunchApp => {
            let app = req.app.as_deref().ok_or("app bundle ID is required")?;
            run_simctl(&["launch", udid, app])?;
        }
        ActionKind::OpenUrl => {
            let url = req.url.as_deref().ok_or("url is required")?;
            run_simctl(&["openurl", udid, url])?;
        }
        ActionKind::ListApps => {
            let out = run_simctl(&["listapps", udid])?;
            // Parse top-level bundle IDs from simctl's OpenStep plist output.
            let mut found = Vec::new();
            for line in out.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix('"')
                    && let Some((bundle, after)) = rest.split_once('"')
                    && after.trim().starts_with("= {")
                    && bundle.contains('.')
                {
                    found.push(bundle.to_string());
                }
            }
            found.sort();
            apps = Some(found);
        }
        _ => {
            let win = find_simulator_window(&info.name, info.os_version.as_deref()).map_err(
                |err| match err {
                    SimulatorWindowError::NotFound => {
                        "Simulator.app window not found; open Simulator.app to send touch/key events to the booted simulator.".to_string()
                    }
                    SimulatorWindowError::Ambiguous(count) => format!(
                        "Refused to route input: {count} Simulator.app windows match {:?}; close or rename duplicate simulator windows so the target is unique.",
                        info.name
                    ),
                },
            )?;
            let content = sim_content_rect(&win);
            let screen = info.screen_size;
            match req.kind {
                ActionKind::Tap => {
                    let c = req.coordinate.ok_or("coordinate is required for tap")?;
                    let pt = window_input::phone_to_window_point(c, screen, content);
                    window_input::tap(win.target, win.bounds, pt)?;
                }
                ActionKind::DoubleTap => {
                    let c = req
                        .coordinate
                        .ok_or("coordinate is required for double_tap")?;
                    let pt = window_input::phone_to_window_point(c, screen, content);
                    window_input::double_tap(win.target, win.bounds, pt)?;
                }
                ActionKind::LongPress => {
                    let c = req
                        .coordinate
                        .ok_or("coordinate is required for long_press")?;
                    let pt = window_input::phone_to_window_point(c, screen, content);
                    window_input::long_press(
                        win.target,
                        win.bounds,
                        pt,
                        req.duration_ms.unwrap_or(700),
                    )?;
                }
                ActionKind::Swipe => {
                    let c1 = req
                        .start_coordinate
                        .ok_or("start_coordinate is required for swipe")?;
                    let c2 = req.coordinate.ok_or("coordinate is required for swipe")?;
                    let p1 = window_input::phone_to_window_point(c1, screen, content);
                    let p2 = window_input::phone_to_window_point(c2, screen, content);
                    window_input::swipe(
                        win.target,
                        win.bounds,
                        p1,
                        p2,
                        req.duration_ms.unwrap_or(300),
                    )?;
                }
                ActionKind::Scroll => {
                    let dir = req
                        .scroll_direction
                        .ok_or("scroll_direction is required for scroll")?;
                    let ((x1, y1), (x2, y2), dur) = scroll_to_swipe(
                        req.coordinate,
                        dir,
                        req.scroll_amount.unwrap_or(5),
                        screen,
                    );
                    let p1 = window_input::phone_to_window_point((x1, y1), screen, content);
                    let p2 = window_input::phone_to_window_point((x2, y2), screen, content);
                    window_input::swipe(win.target, win.bounds, p1, p2, dur)?;
                }
                ActionKind::Type => {
                    let text = req.text.as_deref().ok_or("text is required for type")?;
                    window_input::type_text(win.target, win.bounds, text)?;
                }
                ActionKind::Key => {
                    let key_str = req.key.as_deref().ok_or("key is required for key")?;
                    let key = PhoneKey::parse(key_str)
                        .ok_or_else(|| format!("unsupported phone key: {key_str}"))?;
                    match key {
                        // ⇧⌘H: Home in Simulator.app
                        PhoneKey::Home => {
                            let flags = CGEventFlags(
                                CGEventFlags::MaskCommand.0 | CGEventFlags::MaskShift.0,
                            );
                            window_input::key_chord(win.target, win.bounds, 4, flags)?;
                        }
                        // ⌘L: Lock Screen in Simulator.app
                        PhoneKey::Lock | PhoneKey::Power => {
                            window_input::key_chord(
                                win.target,
                                win.bounds,
                                37,
                                CGEventFlags::MaskCommand,
                            )?;
                        }
                        PhoneKey::Enter => {
                            window_input::key_chord(
                                win.target,
                                win.bounds,
                                36,
                                CGEventFlags::empty(),
                            )?;
                        }
                        PhoneKey::Backspace => {
                            window_input::key_chord(
                                win.target,
                                win.bounds,
                                51,
                                CGEventFlags::empty(),
                            )?;
                        }
                        PhoneKey::Escape => {
                            window_input::key_chord(
                                win.target,
                                win.bounds,
                                53,
                                CGEventFlags::empty(),
                            )?;
                        }
                        PhoneKey::Back => {
                            let p1 = window_input::phone_to_window_point(
                                (6.0, screen.1 as f64 * 0.5),
                                screen,
                                content,
                            );
                            let p2 = window_input::phone_to_window_point(
                                (screen.0 as f64 * 0.72, screen.1 as f64 * 0.5),
                                screen,
                                content,
                            );
                            window_input::swipe(win.target, win.bounds, p1, p2, 240)?;
                            note = Some("Performed iOS edge-back swipe.".into());
                        }
                        other => {
                            return Err(format!(
                                "key {} is not supported on iOS Simulator",
                                other.as_str()
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let shot = if req.screenshot {
        if !matches!(req.kind, ActionKind::ListApps) {
            std::thread::sleep(Duration::from_millis(120));
        }
        Some(capture(udid)?)
    } else {
        None
    };
    Ok(ActionOutput { note, apps, shot })
}

fn run_simctl(args: &[&str]) -> Result<String, String> {
    let mut full = vec!["simctl"];
    full.extend_from_slice(args);
    let out = super::run_cmd_with_timeout(Path::new(XCRUN), &full, CMD_TIMEOUT)
        .map_err(|e| format!("failed to run xcrun simctl: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("xcrun simctl failed ({})", out.status)
        } else {
            stderr
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}
