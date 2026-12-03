//! macOS iPhone Mirroring (`com.apple.ScreenContinuity`) backend.
//!
//! Discovers `/System/Applications/iPhone Mirroring.app` and its live window,
//! captures its screen via ScreenCaptureKit, and sends touch/swipe/key events
//! directly to the mirroring window via background SkyLight input.

use super::{ActionKind, ActionOutput, ActionRequest, PhoneShot, window_input};
use crate::mac::{screenshot, windows};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::phone::{PhoneInfo, PhoneKey, PhonePlatform, iphone_mirroring_id};
use agent_screen_model::phone_tree::PhoneTree;
use objc2_core_graphics::CGEventFlags;
use std::path::Path;
use std::time::Duration;

const APP_PATH: &str = "/System/Applications/iPhone Mirroring.app";
const BUNDLE_ID: &str = "com.apple.ScreenContinuity";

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
pub fn local_content_rect(bounds: Rect) -> Rect {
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

fn find_mirroring_window() -> Option<windows::Window> {
    let pids = crate::mac::app::running_pids(Path::new(APP_PATH));
    windows::all()
        .into_iter()
        .filter(|w| {
            w.layer == 0
                && w.bounds.width >= 180.0
                && w.bounds.height >= 300.0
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
pub fn discover() -> Vec<PhoneInfo> {
    if !app_installed() {
        return Vec::new();
    }
    match find_mirroring_window() {
        Some(win) => {
            let content = local_content_rect(win.bounds);
            let title = win.title.trim();
            let name = if title.is_empty() || title == "iPhone Mirroring" || title == "iPhone 镜像"
            {
                "iPhone Mirroring".to_string()
            } else {
                format!("iPhone Mirroring ({title})")
            };
            vec![PhoneInfo {
                id: iphone_mirroring_id("default"),
                platform: PhonePlatform::IphoneMirroring,
                name,
                serial: BUNDLE_ID.to_string(),
                os_version: None,
                screen_size: (
                    content.width.round().max(1.0) as u32,
                    content.height.round().max(1.0) as u32,
                ),
                available: true,
                status_note: None,
                is_physical: true,
            }]
        }
        None => vec![PhoneInfo {
            id: iphone_mirroring_id("default"),
            platform: PhonePlatform::IphoneMirroring,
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

/// Return the live iPhone Mirroring window target, full window bounds, and
/// cropped display content rect for zero-latency Viewer pointer/scroll forwarding.
pub fn window_and_content() -> Option<(WindowTarget, Rect, Rect)> {
    let win = find_mirroring_window()?;
    Some((win.target, win.bounds, global_content_rect(win.bounds)))
}

/// Return `(window_id, local_source_rect)` so `PhoneStreams` can attach a
/// native 60 FPS zero-copy `SCStream` cropped to the iPhone display.
pub fn stream_window() -> Option<(u32, (f64, f64, f64, f64))> {
    let win = find_mirroring_window()?;
    let local = local_content_rect(win.bounds);
    Some((
        win.target.window_id,
        (local.x, local.y, local.width, local.height),
    ))
}

/// Capture the live iPhone Mirroring display region via ScreenCaptureKit.
pub fn capture() -> Result<PhoneShot, String> {
    let win = require_window()?;
    let local = local_content_rect(win.bounds);
    let size = (local.width.max(1.0), local.height.max(1.0));
    let shot = screenshot::window_region(win.target, local, size)?;
    Ok(PhoneShot {
        png: shot.data,
        width: shot.width as u32,
        height: shot.height as u32,
    })
}

pub fn ui_tree() -> Result<PhoneTree, String> {
    Err(
        "macOS iPhone Mirroring renders a remote video stream without exposing iOS UI hierarchy. Use phone_action screenshot + coordinates, or connect via USB WebDriverAgent for native iOS UI trees."
            .to_string(),
    )
}

pub fn perform(info: &PhoneInfo, req: &ActionRequest) -> Result<ActionOutput, String> {
    let win = require_window()?;
    let target: WindowTarget = win.target;
    let bounds = win.bounds;
    let content = global_content_rect(bounds);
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

    match req.kind {
        ActionKind::Screenshot => {}
        ActionKind::Tap => {
            let c = req.coordinate.ok_or("coordinate is required for tap")?;
            let pt = window_input::phone_to_window_point(c, screen, content);
            window_input::tap(target, bounds, pt)?;
        }
        ActionKind::DoubleTap => {
            let c = req
                .coordinate
                .ok_or("coordinate is required for double_tap")?;
            let pt = window_input::phone_to_window_point(c, screen, content);
            window_input::double_tap(target, bounds, pt)?;
        }
        ActionKind::LongPress => {
            let c = req
                .coordinate
                .ok_or("coordinate is required for long_press")?;
            let pt = window_input::phone_to_window_point(c, screen, content);
            window_input::long_press(target, bounds, pt, req.duration_ms.unwrap_or(700))?;
        }
        ActionKind::Swipe => {
            let c1 = req
                .start_coordinate
                .ok_or("start_coordinate is required for swipe")?;
            let c2 = req.coordinate.ok_or("coordinate is required for swipe")?;
            let p1 = window_input::phone_to_window_point(c1, screen, content);
            let p2 = window_input::phone_to_window_point(c2, screen, content);
            window_input::swipe(target, bounds, p1, p2, req.duration_ms.unwrap_or(300))?;
        }
        ActionKind::Scroll => {
            let dir = req
                .scroll_direction
                .ok_or("scroll_direction is required for scroll")?;
            let center = req
                .coordinate
                .unwrap_or((screen.0 as f64 * 0.5, screen.1 as f64 * 0.5));
            let at = window_input::phone_to_window_point(center, screen, content);
            // Continuous phased scroll-wheel events scroll lists and switch
            // pages cleanly without ever grabbing Home Screen icons.
            window_input::scroll_burst(target, bounds, at, dir, req.scroll_amount.unwrap_or(5))?;
        }
        ActionKind::Type => {
            let text = req.text.as_deref().ok_or("text is required for type")?;
            window_input::type_text(target, bounds, text)?;
        }
        ActionKind::Key => {
            let key_str = req.key.as_deref().ok_or("key is required for key")?;
            let key = PhoneKey::parse(key_str)
                .ok_or_else(|| format!("unsupported phone key: {key_str}"))?;
            // macOS iPhone Mirroring View menu items (⌘1 Home, ⌘2 App Switcher,
            // ⌘3 Spotlight): trigger via AXPress first so they work reliably in
            // the background across all macOS languages, falling back to key_chord.
            match key {
                PhoneKey::Home => {
                    if !window_input::press_menu_shortcut(target.pid, "1", 0) {
                        window_input::key_chord(target, bounds, 18, CGEventFlags::MaskCommand)?;
                    }
                }
                PhoneKey::Recents => {
                    if !window_input::press_menu_shortcut(target.pid, "2", 0) {
                        window_input::key_chord(target, bounds, 19, CGEventFlags::MaskCommand)?;
                    }
                }
                PhoneKey::Menu => {
                    if !window_input::press_menu_shortcut(target.pid, "3", 0) {
                        window_input::key_chord(target, bounds, 20, CGEventFlags::MaskCommand)?;
                    }
                }
                PhoneKey::Enter => {
                    window_input::key_chord(target, bounds, 36, CGEventFlags::empty())?;
                }
                PhoneKey::Backspace => {
                    window_input::key_chord(target, bounds, 51, CGEventFlags::empty())?;
                }
                PhoneKey::Tab => {
                    window_input::key_chord(target, bounds, 48, CGEventFlags::empty())?;
                }
                PhoneKey::Escape => {
                    window_input::key_chord(target, bounds, 53, CGEventFlags::empty())?;
                }
                PhoneKey::Up => {
                    window_input::key_chord(target, bounds, 126, CGEventFlags::empty())?;
                }
                PhoneKey::Down => {
                    window_input::key_chord(target, bounds, 125, CGEventFlags::empty())?;
                }
                PhoneKey::Left => {
                    window_input::key_chord(target, bounds, 123, CGEventFlags::empty())?;
                }
                PhoneKey::Right => {
                    window_input::key_chord(target, bounds, 124, CGEventFlags::empty())?;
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
                    window_input::swipe(target, bounds, p1, p2, 240)?;
                    note = Some("Performed iOS edge-back swipe.".into());
                }
                other => {
                    return Err(format!(
                        "key {} is not supported in macOS iPhone Mirroring",
                        other.as_str()
                    ));
                }
            }
        }
        ActionKind::LaunchApp
        | ActionKind::TerminateApp
        | ActionKind::OpenUrl
        | ActionKind::ListApps => {
            return Err(
                "iPhone Mirroring does not expose app management APIs; use Spotlight (key: menu) or tap the app icon on screen, or use USB WebDriverAgent."
                    .to_string(),
            );
        }
        ActionKind::Wait => {
            let ms = req.duration_ms.unwrap_or(1000).clamp(50, 30_000);
            std::thread::sleep(Duration::from_millis(ms));
        }
    }

    let shot = if req.screenshot {
        if !matches!(req.kind, ActionKind::Screenshot | ActionKind::Wait) {
            std::thread::sleep(Duration::from_millis(140));
        }
        Some(capture()?)
    } else {
        None
    };
    Ok(ActionOutput {
        note,
        apps: None,
        shot,
    })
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
}
