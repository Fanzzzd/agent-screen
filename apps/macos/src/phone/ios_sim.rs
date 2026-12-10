//! Xcode iOS Simulator backend (`xcrun simctl` + `Simulator.app`).
//!
//! Uses `xcrun simctl io <udid> screenshot` for crisp exact-pixel screenshots
//! (even if Simulator.app is occluded), `simctl` for app launch and URLs,
//! and SkyLight background window input into the matching `Simulator.app` window
//! for taps, swipes, typing, and hardware shortcuts (`⇧⌘H`, `⌘L`).

use super::driver::{Changed, PhoneDriver, PhoneError};
use super::setup::{SetupAction, SetupPlan, plan_for_simulator};
use super::{
    ActionKind, ActionOutput, ActionRequest, DirectInput, PhoneShot, frame, viewer_input,
    window_input, xcode,
};
use crate::mac::windows;
use crate::model::Rect;
use agent_screen_model::phone::{
    BootedSimulator, PhoneId, PhoneInfo, PhoneKey, PhonePlatform, PhoneRoute,
    SimulatorWindowLookup, ios_sim_id, lookup_simulator_window_for_device, scroll_to_swipe,
};
use agent_screen_model::phone_caps::{
    PhoneCaps, SimKey, base_caps, ios_edge_back_path, simulator_key,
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

struct BootedEntry {
    udid: String,
    name: String,
    os_version: Option<String>,
    is_ios: bool,
}

fn query_booted_simulators() -> Option<Vec<BootedEntry>> {
    // Never invoke `/usr/bin/xcrun` on a clean Mac without full Xcode (avoids
    // macOS's "install command line developer tools" modal dialog).
    xcode::full_xcode()?;
    let out = super::run_cmd_with_timeout(
        Path::new(XCRUN),
        &["simctl", "list", "devices", "booted", "-j"],
        DISCOVER_TIMEOUT,
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let json = serde_json::from_slice::<Value>(&out.stdout).ok()?;
    let runtimes = json.get("devices").and_then(Value::as_object)?;
    let mut entries = Vec::new();
    for (runtime_id, list) in runtimes {
        let is_ios = runtime_id.contains("iOS");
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
            let device_type_id = dev.get("deviceTypeIdentifier").and_then(Value::as_str);
            let os_version = parse_runtime_version(runtime_id, device_type_id, &name);
            entries.push(BootedEntry {
                udid: udid.to_string(),
                name,
                os_version,
                is_ios,
            });
        }
    }
    Some(entries)
}

fn live_booted_simulators() -> Option<Vec<BootedSimulator>> {
    Some(
        query_booted_simulators()?
            .into_iter()
            .map(|e| BootedSimulator {
                udid: e.udid,
                name: e.name,
                os_version: e.os_version,
            })
            .collect(),
    )
}

/// Discover all currently booted iOS Simulators.
pub fn discover() -> Vec<PhoneInfo> {
    let Some(entries) = query_booted_simulators() else {
        return Vec::new();
    };
    entries
        .into_iter()
        .filter(|e| e.is_ios)
        .map(|e| {
            let screen_size = screen_size(&e.udid);
            PhoneInfo {
                id: ios_sim_id(&e.udid),
                platform: PhonePlatform::IosSimulator,
                route: agent_screen_model::phone::PhoneRoute::IosSimulator,
                name: format!("{} (Simulator)", e.name),
                serial: e.udid,
                os_version: e.os_version,
                screen_size,
                available: true,
                status_note: None,
                is_physical: false,
            }
        })
        .collect()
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

fn parse_runtime_version(
    runtime_id: &str,
    device_type_id: Option<&str>,
    device_name: &str,
) -> Option<String> {
    // e.g. "com.apple.CoreSimulator.SimRuntime.iOS-18-2" -> "iOS 18.2" or "iPadOS 18.2"
    let tail = runtime_id.rsplit('.').next()?;
    if let Some(ver) = tail.strip_prefix("iOS-") {
        let is_ipad = device_type_id
            .map(|dt| dt.contains("iPad"))
            .unwrap_or_else(|| device_name.trim_start().starts_with("iPad"));
        let label = if is_ipad { "iPadOS" } else { "iOS" };
        return Some(format!("{label} {}", ver.replace('-', ".")));
    }
    if let Some(ver) = tail.strip_prefix("watchOS-") {
        return Some(format!("watchOS {}", ver.replace('-', ".")));
    }
    if let Some(ver) = tail.strip_prefix("tvOS-") {
        return Some(format!("tvOS {}", ver.replace('-', ".")));
    }
    if let Some(ver) = tail.strip_prefix("xrOS-") {
        return Some(format!("visionOS {}", ver.replace('-', ".")));
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimulatorWindowError {
    NotFound,
    Ambiguous(usize),
    PeersUnavailable,
}

/// The unique `Simulator.app` window showing `device_name` (and matching
/// `os_version` when the title carries a runtime suffix) for booted simulator
/// `udid`. Verifies booted peers live via `simctl` and fails closed when peers
/// cannot be queried, so input and streaming never route to the wrong simulator.
fn find_simulator_window(
    udid: &str,
    device_name: &str,
    os_version: Option<&str>,
) -> Result<windows::Window, SimulatorWindowError> {
    let candidates: Vec<windows::Window> = windows::all()
        .into_iter()
        .filter(|w| w.app == "Simulator" && w.layer == 0 && w.bounds.width >= 150.0)
        .collect();
    if candidates.is_empty() {
        return Err(SimulatorWindowError::NotFound);
    }
    let entries: Vec<(&str, usize)> = candidates
        .iter()
        .enumerate()
        .map(|(idx, w)| (w.title.as_str(), idx))
        .collect();
    let Some(booted) = live_booted_simulators() else {
        log::warn!(
            "ios_sim: refusing Simulator.app window lookup for {device_name:?} ({os_version:?}, udid={udid}): could not verify booted simulators via simctl"
        );
        return Err(SimulatorWindowError::PeersUnavailable);
    };
    match lookup_simulator_window_for_device(&entries, udid, device_name, os_version, &booted) {
        SimulatorWindowLookup::Unique(&idx) => Ok(candidates.into_iter().nth(idx).unwrap()),
        SimulatorWindowLookup::NotFound => Err(SimulatorWindowError::NotFound),
        SimulatorWindowLookup::Ambiguous(count) => {
            log::warn!(
                "ios_sim: refusing ambiguous Simulator.app window lookup for {device_name:?} ({os_version:?}, udid={udid}): {count} matching simulators/windows"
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
/// (excluding the macOS titlebar) for zero-latency Viewer input forwarding,
/// distinguishing missing windows, ambiguous matches, and unavailable peer checks.
pub fn window_and_content_checked(
    udid: &str,
    device_name: &str,
    os_version: Option<&str>,
) -> Result<(crate::model::WindowTarget, Rect, Rect), SimulatorWindowError> {
    let win = find_simulator_window(udid, device_name, os_version)?;
    let content = sim_content_rect(&win);
    Ok((win.target, win.bounds, content))
}

/// Return `(window_id, (width_pt, height_pt))` of the matching `Simulator.app`
/// window so `PhoneStreams` can attach a native 60 FPS `SCStream` to it,
/// reporting `Ambiguous` / `PeersUnavailable` separately so running streams
/// tear down and fall back to UDID-based `simctl` capture.
pub fn stream_window_checked(
    udid: &str,
    device_name: &str,
    os_version: Option<&str>,
) -> Result<(u32, (u32, u32)), SimulatorWindowError> {
    let win = find_simulator_window(udid, device_name, os_version)?;
    Ok((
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

    if xcode::full_xcode().is_none() {
        return Err("Xcode is not installed".into());
    }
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
            let win = find_simulator_window(udid, &info.name, info.os_version.as_deref()).map_err(
                |err| match err {
                    SimulatorWindowError::NotFound => {
                        "Simulator.app window not found; open Simulator.app to send touch/key events to the booted simulator.".to_string()
                    }
                    SimulatorWindowError::Ambiguous(count) => format!(
                        "Refused to route input: {count} Simulator.app windows or booted simulators match {:?}; close or rename duplicate simulators so the target is unique.",
                        info.name
                    ),
                    SimulatorWindowError::PeersUnavailable => {
                        "Refused to route input: could not verify booted simulators via simctl.".to_string()
                    }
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
                    match simulator_key(key) {
                        Some(SimKey::Chord {
                            keycode,
                            command,
                            shift,
                        }) => {
                            let mut raw_flags = 0u64;
                            if command {
                                raw_flags |= CGEventFlags::MaskCommand.0;
                            }
                            if shift {
                                raw_flags |= CGEventFlags::MaskShift.0;
                            }
                            window_input::key_chord(
                                win.target,
                                win.bounds,
                                keycode,
                                CGEventFlags(raw_flags),
                            )?;
                        }
                        Some(SimKey::EdgeBack) => {
                            let (start, end) = ios_edge_back_path(screen);
                            let p1 = window_input::phone_to_window_point(start, screen, content);
                            let p2 = window_input::phone_to_window_point(end, screen, content);
                            window_input::swipe(win.target, win.bounds, p1, p2, 240)?;
                            note = Some("Performed iOS edge-back swipe.".into());
                        }
                        None => {
                            return Err(format!(
                                "key {} is not supported on iOS Simulator",
                                key.as_str()
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    Ok(ActionOutput {
        note,
        apps,
        shot: None,
    })
}

pub(crate) struct IosSimDriver;

impl PhoneDriver for IosSimDriver {
    fn discover(&self) -> Vec<PhoneInfo> {
        discover()
    }

    fn caps(&self, _info: &PhoneInfo) -> PhoneCaps {
        base_caps(PhoneRoute::IosSimulator)
    }

    fn setup(&self, info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
        plan_for_simulator(info, retrying)
    }

    fn run_setup(
        &self,
        _info: &PhoneInfo,
        action: SetupAction,
        changed: Changed,
    ) -> Result<(), PhoneError> {
        match action {
            SetupAction::Retry => {
                changed();
                Ok(())
            }
            _ => Err(PhoneError::unsupported(
                "setup action does not apply to iOS Simulator",
            )),
        }
    }

    fn capture(&self, info: &PhoneInfo) -> Result<PhoneShot, PhoneError> {
        capture(&info.serial).map_err(PhoneError::failed)
    }

    fn ui_tree(&self, info: &PhoneInfo) -> Result<PhoneTree, PhoneError> {
        ui_tree(&info.serial).map_err(PhoneError::unsupported)
    }

    fn perform(&self, info: &PhoneInfo, req: &ActionRequest) -> Result<ActionOutput, PhoneError> {
        perform(info, req).map_err(PhoneError::failed)
    }

    fn live_input(&self, info: &PhoneInfo, input: DirectInput) -> Result<(), PhoneError> {
        viewer_input::dispatch_window_direct(info, input).map_err(PhoneError::failed)
    }

    fn release(&self, _id: &PhoneId) {}

    fn disconnect(&self, _id: &PhoneId) {}

    fn debug(&self) -> serde_json::Value {
        serde_json::json!({})
    }
}

fn run_simctl(args: &[&str]) -> Result<String, String> {
    if xcode::full_xcode().is_none() {
        return Err("Xcode is not installed".into());
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_runtime_version_labels_ios_ipados_and_other_sim_platforms() {
        assert_eq!(
            parse_runtime_version(
                "com.apple.CoreSimulator.SimRuntime.iOS-18-2",
                Some("com.apple.CoreSimulator.SimDeviceType.iPhone-16"),
                "iPhone 16"
            ),
            Some("iOS 18.2".into())
        );
        // Renamed iPad simulator still gets iPadOS via immutable deviceTypeIdentifier.
        assert_eq!(
            parse_runtime_version(
                "com.apple.CoreSimulator.SimRuntime.iOS-18-2",
                Some("com.apple.CoreSimulator.SimDeviceType.iPad-Pro-13-inch-M4-8GB"),
                "QA Tablet"
            ),
            Some("iPadOS 18.2".into())
        );
        // Fallback to device name only when deviceTypeIdentifier is absent.
        assert_eq!(
            parse_runtime_version(
                "com.apple.CoreSimulator.SimRuntime.iOS-18-2",
                None,
                "iPad Air"
            ),
            Some("iPadOS 18.2".into())
        );
        assert_eq!(
            parse_runtime_version(
                "com.apple.CoreSimulator.SimRuntime.watchOS-11-2",
                Some("com.apple.CoreSimulator.SimDeviceType.Apple-Watch-Series-10-46mm"),
                "Apple Watch Series 10"
            ),
            Some("watchOS 11.2".into())
        );
        assert_eq!(
            parse_runtime_version(
                "com.apple.CoreSimulator.SimRuntime.tvOS-18-2",
                Some("com.apple.CoreSimulator.SimDeviceType.Apple-TV-4K-3rd-generation-4K"),
                "Apple TV"
            ),
            Some("tvOS 18.2".into())
        );
        assert_eq!(
            parse_runtime_version(
                "com.apple.CoreSimulator.SimRuntime.xrOS-2-2",
                Some("com.apple.CoreSimulator.SimDeviceType.Apple-Vision-Pro"),
                "Apple Vision Pro"
            ),
            Some("visionOS 2.2".into())
        );
    }
}
