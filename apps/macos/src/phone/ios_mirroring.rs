//! macOS iPhone Mirroring (`com.apple.ScreenContinuity`) backend.
//!
//! Discovers `/System/Applications/iPhone Mirroring.app` and its live window,
//! captures its screen via ScreenCaptureKit, and sends touch/swipe/key events
//! directly to the mirroring window via background SkyLight input.

use super::driver::{Changed, PhoneDriver, PhoneError};
use super::setup::{SetupAction, SetupPlan, plan_for_mirroring};
use super::window::{self, PhoneWindow};
use super::{ActionOutput, DirectInput, PhoneAction, PhoneShot, exec};
use crate::mac::{screenshot, windows};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::phone::{
    PhoneId, PhoneInfo, PhonePlatform, PhoneRoute, iphone_mirroring_id,
};
use agent_screen_model::phone_caps::{
    MirrorKey, PhoneCaps, base_caps, ios_edge_back_path, mirroring_key,
};
use agent_screen_model::phone_tree::PhoneTree;
use objc2_core_graphics::CGEventFlags;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

const APP_PATH: &str = "/System/Applications/iPhone Mirroring.app";
const BUNDLE_ID: &str = "com.apple.ScreenContinuity";

/// Backing pixel scale last observed from ScreenCaptureKit for a Mirroring
/// window, so periodic `discover()` scans report `screen_size` in the same
/// pixel space as `capture()` instead of resetting it back to 1x points.
fn last_capture_scale() -> &'static Mutex<Option<(u32, f64)>> {
    static SCALE: OnceLock<Mutex<Option<(u32, f64)>>> = OnceLock::new();
    SCALE.get_or_init(|| Mutex::new(None))
}

fn cached_scale_for(window_id: u32) -> f64 {
    last_capture_scale()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .filter(|(wid, _)| *wid == window_id)
        .map_or(1.0, |(_, scale)| scale)
}

fn remember_scale_for(window_id: u32, scale: f64) {
    if scale.is_finite() {
        *last_capture_scale()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((window_id, scale.clamp(1.0, 4.0)));
    }
}

fn scaled_screen_size(content: Rect, scale: f64) -> (u32, u32) {
    let s = if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    (
        (content.width.max(1.0) * s).round().max(1.0) as u32,
        (content.height.max(1.0) * s).round().max(1.0) as u32,
    )
}

// macOS iPhone Mirroring pads its window with a 38 pt hover-titlebar strip at
// the top and an 8 pt outer bezel margin on left/right/bottom (plus 1 pt AA
// fringe). Cropping to the inner display rect removes the thick black frame and
// keeps capture and input coordinates 1:1.
const INSET_LEFT: f64 = 9.0;
const INSET_TOP: f64 = 39.0;
const INSET_RIGHT: f64 = 9.0;
const INSET_BOTTOM: f64 = 9.0;

/// Window-local rect (in points) of the actual iPhone display inside the
/// iPhone Mirroring window.
pub(crate) fn local_content_rect(bounds: Rect) -> Rect {
    if bounds.width <= INSET_LEFT + INSET_RIGHT + 80.0
        || bounds.height <= INSET_TOP + INSET_BOTTOM + 80.0
    {
        return Rect::new(0.0, 0.0, bounds.width.max(2.0), bounds.height.max(2.0));
    }
    Rect::new(
        INSET_LEFT,
        INSET_TOP,
        (bounds.width - INSET_LEFT - INSET_RIGHT).max(2.0),
        (bounds.height - INSET_TOP - INSET_BOTTOM).max(2.0),
    )
}

/// Global screen-coordinate rect of the actual iPhone display.
fn global_content_rect(bounds: Rect) -> Rect {
    let local = local_content_rect(bounds);
    Rect::new(
        bounds.x + local.x,
        bounds.y + local.y,
        local.width,
        local.height,
    )
}

fn app_installed() -> bool {
    Path::new(APP_PATH).exists()
}

/// Whether macOS iPhone Mirroring is installed on this Mac (macOS 15+).
pub(crate) fn is_installed() -> bool {
    app_installed()
}

/// Launch `/System/Applications/iPhone Mirroring.app` when the user clicks
/// Open iPhone Mirroring in Agent Screen's setup UI.
pub(crate) fn open_app() -> Result<(), String> {
    if !app_installed() {
        return Err("iPhone Mirroring is not installed on this Mac.".into());
    }
    exec::log_spawn(Path::new("/usr/bin/open"), &["-a", APP_PATH]);
    let status = std::process::Command::new("/usr/bin/open")
        .args(["-a", APP_PATH])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("could not open iPhone Mirroring: {e}"))?;
    if !status.success() {
        return Err(format!("open iPhone Mirroring failed ({status})"));
    }
    Ok(())
}

/// Open iPhone Mirroring asynchronously for setup flows and notify `changed`
/// as its window comes up.
pub(crate) fn run_open_app_setup(changed: Changed) -> Result<(), PhoneError> {
    if !app_installed() {
        return Err(PhoneError::unsupported(
            "iPhone Mirroring is not installed on this Mac.",
        ));
    }
    if let Err(err) = std::thread::Builder::new()
        .name("phone-open-mirroring".into())
        .spawn(move || {
            if let Err(err) = open_app() {
                log::warn!("phone: open iPhone Mirroring failed: {err}");
                changed();
                return;
            }
            for delay_ms in [1200u64, 2500] {
                std::thread::sleep(Duration::from_millis(delay_ms));
                changed();
            }
        })
    {
        return Err(PhoneError::failed(format!(
            "could not open iPhone Mirroring: {err}"
        )));
    }
    Ok(())
}

fn is_mirroring_window_bounds(bounds: Rect) -> bool {
    let min_side = bounds.width.min(bounds.height);
    let max_side = bounds.width.max(bounds.height);
    min_side >= 180.0 && max_side >= 300.0
}

fn find_mirroring_window() -> Option<windows::Window> {
    let pids = crate::mac::app::running_pids(Path::new(APP_PATH));
    windows::all()
        .into_iter()
        .filter(|w| {
            w.layer == 0
                && is_mirroring_window_bounds(w.bounds)
                && (pids.contains(&w.target.pid)
                    || w.app == "iPhone Mirroring"
                    || w.app == "iPhone 镜像")
        })
        .max_by(|a, b| {
            (a.bounds.width * a.bounds.height)
                .partial_cmp(&(b.bounds.width * b.bounds.height))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}

/// Discover macOS iPhone Mirroring if installed on this Mac.
pub(crate) fn discover() -> Vec<PhoneInfo> {
    if !app_installed() {
        return Vec::new();
    }
    match find_mirroring_window() {
        Some(win) => {
            let content = local_content_rect(win.bounds);
            let title = win.title.trim();
            // A title that is only the app's name, in any language, names
            // no phone.
            let name = if title.is_empty()
                || title == "iPhone Mirroring"
                || title == "iPhone 镜像"
                || title == win.app.trim()
            {
                "iPhone Mirroring".to_string()
            } else {
                format!("iPhone Mirroring ({title})")
            };
            let scale = cached_scale_for(win.target.window_id);
            vec![PhoneInfo {
                id: iphone_mirroring_id("default"),
                platform: PhonePlatform::IphoneMirroring,
                route: agent_screen_model::phone::PhoneRoute::IphoneMirroring,
                name,
                serial: BUNDLE_ID.to_string(),
                os_version: None,
                screen_size: scaled_screen_size(content, scale),
                available: true,
                status_note: None,
                is_physical: true,
            }]
        }
        None => vec![PhoneInfo {
            id: iphone_mirroring_id("default"),
            platform: PhonePlatform::IphoneMirroring,
            route: agent_screen_model::phone::PhoneRoute::IphoneMirroring,
            name: "iPhone Mirroring".to_string(),
            serial: BUNDLE_ID.to_string(),
            os_version: None,
            screen_size: (390, 844),
            available: false,
            status_note: Some(
                "Open iPhone Mirroring on this Mac and authenticate once to stream your iPhone."
                    .to_string(),
            ),
            is_physical: true,
        }],
    }
}

fn require_window() -> Result<windows::Window, String> {
    find_mirroring_window().ok_or_else(|| {
        "iPhone Mirroring window is not open. Open iPhone Mirroring and unlock once on your Mac."
            .to_string()
    })
}

/// The live iPhone Mirroring window for zero-latency Viewer pointer/scroll
/// forwarding, cropped to the phone's display. A lookup is reused for
/// 300 ms so a Viewer event stream skips the window list.
pub(crate) fn phone_window(info: &PhoneInfo) -> Result<PhoneWindow, String> {
    type Cached = (WindowTarget, Rect, Rect, Instant);
    static CACHE: OnceLock<Mutex<HashMap<PhoneId, Cached>>> = OnceLock::new();
    let cache = || {
        CACHE
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    };
    let now = Instant::now();
    let found = cache()
        .get(&info.id)
        .copied()
        .filter(|&(.., at)| now.duration_since(at) < Duration::from_millis(300));
    let (target, bounds, content) = if let Some((target, bounds, content, _)) = found {
        (target, bounds, content)
    } else {
        let win = find_mirroring_window()
            .ok_or_else(|| "phone window not available for direct input".to_string())?;
        let content = global_content_rect(win.bounds);
        cache().insert(info.id.clone(), (win.target, win.bounds, content, now));
        (win.target, win.bounds, content)
    };
    Ok(PhoneWindow {
        target,
        bounds,
        content,
        screen: info.screen_size,
    })
}

/// Return `(window_id, local_source_rect)` so `PhoneStreams` can attach a
/// native 60 FPS zero-copy `SCStream` cropped to the iPhone display.
pub(crate) fn stream_window() -> Option<(u32, (f64, f64, f64, f64))> {
    let win = find_mirroring_window()?;
    let local = local_content_rect(win.bounds);
    Some((
        win.target.window_id,
        (local.x, local.y, local.width, local.height),
    ))
}

/// Capture the live iPhone Mirroring display region via ScreenCaptureKit as PNG.
pub(crate) fn capture() -> Result<PhoneShot, String> {
    let win = require_window()?;
    let local = local_content_rect(win.bounds);
    let size = (local.width.max(1.0), local.height.max(1.0));
    let shot = screenshot::window_region_png(win.target, local, size)?;
    #[expect(
        clippy::cast_precision_loss,
        reason = "a screenshot's width is far below 2^53, where f64 is exact"
    )]
    let observed_scale = shot.width as f64 / local.width.max(1.0);
    remember_scale_for(win.target.window_id, observed_scale);
    Ok(PhoneShot {
        png: shot.data,
        width: shot.width as u32,
        height: shot.height as u32,
    })
}

pub(crate) fn ui_tree() -> Result<PhoneTree, String> {
    Err(
        "macOS iPhone Mirroring renders a remote video stream without exposing iOS UI hierarchy. Use computer with screenshot and coordinates, or connect the iPhone over USB with WebDriverAgent for its element tree."
            .to_string(),
    )
}

pub(crate) fn perform(info: &PhoneInfo, action: &PhoneAction) -> Result<ActionOutput, String> {
    let win = require_window()?;
    let content = global_content_rect(win.bounds);
    let screen = (
        content.width.round().max(1.0) as u32,
        content.height.round().max(1.0) as u32,
    );
    let screen = if info.screen_size.0 > 0 && info.screen_size.1 > 0 {
        info.screen_size
    } else {
        screen
    };
    let mut note = None;

    let phone = PhoneWindow {
        target: win.target,
        bounds: win.bounds,
        content,
        screen,
    };
    match action {
        PhoneAction::Tap(at) => phone.tap(*at)?,
        PhoneAction::DoubleTap(at) => phone.double_tap(*at)?,
        PhoneAction::LongPress { at, duration_ms } => {
            phone.long_press(*at, duration_ms.unwrap_or(700))?;
        }
        PhoneAction::Swipe {
            from,
            to,
            duration_ms,
        } => phone.swipe(*from, *to, duration_ms.unwrap_or(300))?,
        PhoneAction::Scroll(scroll) => {
            let center = scroll
                .at
                .unwrap_or((screen.0 as f64 * 0.5, screen.1 as f64 * 0.5));
            // Continuous phased scroll-wheel events scroll lists and switch
            // pages cleanly without ever grabbing Home Screen icons.
            let amount = scroll.amount.unwrap_or(5);
            phone.scroll_burst(center, scroll.direction, amount)?;
        }
        PhoneAction::Type(text) => phone.type_text(text)?,
        PhoneAction::Key(key) => {
            let key = *key;
            // macOS iPhone Mirroring View menu items (⌘1 Home, ⌘2 App Switcher,
            // ⌘3 Spotlight): trigger via AXPress first so they work reliably in
            // the background across all macOS languages, falling back to key_chord.
            match mirroring_key(key) {
                Some(MirrorKey::MenuShortcut { shortcut, keycode }) => {
                    if !phone.press_menu_shortcut(shortcut, 0) {
                        phone.key_chord(keycode, CGEventFlags::MaskCommand)?;
                    }
                }
                Some(MirrorKey::KeyCode(keycode)) => {
                    phone.key_chord(keycode, CGEventFlags::empty())?;
                }
                Some(MirrorKey::EdgeBack) => {
                    let (start, end) = ios_edge_back_path(screen);
                    phone.swipe(start, end, 240)?;
                    note = Some("Performed iOS edge-back swipe.".into());
                }
                None => {
                    return Err(format!(
                        "key {} is not supported in macOS iPhone Mirroring",
                        key.as_str()
                    ));
                }
            }
        }
        PhoneAction::LaunchApp(_) | PhoneAction::OpenUrl(_) | PhoneAction::ListApps => {
            return Err(
                "iPhone Mirroring does not expose app management APIs; use Spotlight (key: menu) or tap the app icon on screen, or use USB WebDriverAgent."
                    .to_string(),
            );
        }
    }

    Ok(ActionOutput {
        note,
        apps: None,
        shot: None,
    })
}

pub(crate) struct IosMirroringDriver;

impl PhoneDriver for IosMirroringDriver {
    fn discover(&self) -> Vec<PhoneInfo> {
        discover()
    }

    fn caps(&self, _info: &PhoneInfo) -> PhoneCaps {
        base_caps(PhoneRoute::IphoneMirroring)
    }

    fn setup(&self, info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
        plan_for_mirroring(info, retrying)
    }

    fn run_setup(
        &self,
        _info: &PhoneInfo,
        action: SetupAction,
        changed: Changed,
    ) -> Result<(), PhoneError> {
        match action {
            SetupAction::OpenMirroring => run_open_app_setup(changed),
            SetupAction::Retry => {
                changed();
                Ok(())
            }
            _ => Err(PhoneError::unsupported(
                "setup action does not apply to iPhone Mirroring",
            )),
        }
    }

    fn capture(&self, _info: &PhoneInfo) -> Result<PhoneShot, PhoneError> {
        capture().map_err(PhoneError::failed)
    }

    fn ui_tree(&self, _info: &PhoneInfo) -> Result<PhoneTree, PhoneError> {
        ui_tree().map_err(PhoneError::unsupported)
    }

    fn perform(&self, info: &PhoneInfo, action: &PhoneAction) -> Result<ActionOutput, PhoneError> {
        perform(info, action).map_err(PhoneError::failed)
    }

    fn live_input(&self, info: &PhoneInfo, input: DirectInput) -> Result<(), PhoneError> {
        window::live_input(info, input, || phone_window(info)).map_err(PhoneError::failed)
    }

    fn release(&self, _id: &PhoneId) {}

    fn disconnect(&self, _id: &PhoneId) {}

    fn debug(&self) -> serde_json::Value {
        serde_json::json!({})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirroring_content_rect_crops_titlebar_and_bezel_margin() {
        let win = Rect::new(3010.0, 1147.0, 446.0, 978.0);
        let local = local_content_rect(win);
        assert_eq!(local.x, INSET_LEFT);
        assert_eq!(local.y, INSET_TOP);
        assert_eq!(local.width, 428.0);
        assert_eq!(local.height, 930.0);

        let global = global_content_rect(win);
        assert_eq!(global.x, 3019.0);
        assert_eq!(global.y, 1186.0);
        assert_eq!(global.width, 428.0);
        assert_eq!(global.height, 930.0);
    }

    #[test]
    fn mirroring_window_bounds_accepts_portrait_and_landscape_and_rejects_chrome() {
        assert!(is_mirroring_window_bounds(Rect::new(
            0.0, 0.0, 446.0, 978.0
        )));
        assert!(is_mirroring_window_bounds(Rect::new(
            0.0, 0.0, 600.0, 280.0
        )));
        assert!(!is_mirroring_window_bounds(Rect::new(
            0.0, 0.0, 200.0, 150.0
        )));
        assert!(!is_mirroring_window_bounds(Rect::new(
            0.0, 0.0, 400.0, 50.0
        )));
    }

    #[test]
    fn retina_scaled_capture_dimensions_map_identically_in_phone_to_window_point() {
        let win = Rect::new(3010.0, 1147.0, 446.0, 978.0);
        let local = local_content_rect(win);
        let content = global_content_rect(win);
        let s1x = scaled_screen_size(local, 1.0);
        let s2x = scaled_screen_size(local, 2.0);
        assert_eq!(s1x, (428, 930));
        assert_eq!(s2x, (856, 1860));

        let pt1x = window::phone_to_window_point((107.0, 232.5), s1x, content);
        let pt2x = window::phone_to_window_point((214.0, 465.0), s2x, content);
        assert!((pt1x.0 - pt2x.0).abs() < 1e-6);
        assert!((pt1x.1 - pt2x.1).abs() < 1e-6);
    }
}
