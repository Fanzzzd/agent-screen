//! Canonical SVG icon set embedded once for macOS, Windows, and Linux.

use gpui::{AssetSource, Result, SharedString};
use std::borrow::Cow;

/// Every shared icon path served by [`Assets`].
pub const ICON_PATHS: &[&str] = &[
    "icons/plus.svg",
    "icons/close.svg",
    "icons/chevron-up.svg",
    "icons/play.svg",
    "icons/hand.svg",
    "icons/phone.svg",
    "icons/tray.svg",
    "icons/alert.svg",
    "icons/clipboard-in.svg",
    "icons/clipboard-out.svg",
    "icons/give.svg",
    "icons/search.svg",
    "icons/take-back.svg",
    "icons/display.svg",
    "icons/pointer.svg",
    "icons/check.svg",
    "icons/bell.svg",
    "icons/image.svg",
    "icons/tiles.svg",
    "icons/lock.svg",
    "icons/stop.svg",
    "icons/overview.svg",
    "icons/autonomy.svg",
    "icons/clients.svg",
    "icons/update.svg",
    "icons/note.svg",
    "icons/chevron-right.svg",
];

/// Compiled-in SVG icons shared by every GPUI desktop shell.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let bytes: &'static [u8] = match path {
            "icons/plus.svg" => include_bytes!("../assets/icons/plus.svg"),
            "icons/close.svg" => include_bytes!("../assets/icons/close.svg"),
            "icons/chevron-up.svg" => include_bytes!("../assets/icons/chevron-up.svg"),
            "icons/play.svg" => include_bytes!("../assets/icons/play.svg"),
            "icons/hand.svg" => include_bytes!("../assets/icons/hand.svg"),
            "icons/phone.svg" => include_bytes!("../assets/icons/phone.svg"),
            "icons/tray.svg" => include_bytes!("../assets/icons/tray.svg"),
            "icons/alert.svg" => include_bytes!("../assets/icons/alert.svg"),
            "icons/clipboard-in.svg" => include_bytes!("../assets/icons/clipboard-in.svg"),
            "icons/clipboard-out.svg" => include_bytes!("../assets/icons/clipboard-out.svg"),
            "icons/give.svg" => include_bytes!("../assets/icons/give.svg"),
            "icons/search.svg" => include_bytes!("../assets/icons/search.svg"),
            "icons/take-back.svg" => include_bytes!("../assets/icons/take-back.svg"),
            "icons/display.svg" => include_bytes!("../assets/icons/display.svg"),
            "icons/pointer.svg" => include_bytes!("../assets/icons/pointer.svg"),
            "icons/check.svg" => include_bytes!("../assets/icons/check.svg"),
            "icons/bell.svg" => include_bytes!("../assets/icons/bell.svg"),
            "icons/image.svg" => include_bytes!("../assets/icons/image.svg"),
            "icons/tiles.svg" => include_bytes!("../assets/icons/tiles.svg"),
            "icons/lock.svg" => include_bytes!("../assets/icons/lock.svg"),
            "icons/stop.svg" => include_bytes!("../assets/icons/stop.svg"),
            "icons/overview.svg" => include_bytes!("../assets/icons/overview.svg"),
            "icons/autonomy.svg" => include_bytes!("../assets/icons/autonomy.svg"),
            "icons/clients.svg" => include_bytes!("../assets/icons/clients.svg"),
            "icons/update.svg" => include_bytes!("../assets/icons/update.svg"),
            "icons/note.svg" => include_bytes!("../assets/icons/note.svg"),
            "icons/chevron-right.svg" => include_bytes!("../assets/icons/chevron-right.svg"),
            _ => return Ok(None),
        };
        Ok(Some(Cow::Borrowed(bytes)))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_declared_icon_loads_as_svg() {
        for path in ICON_PATHS {
            let bytes = Assets
                .load(path)
                .expect("asset load should succeed")
                .unwrap_or_else(|| panic!("missing icon asset {path}"));
            let text = std::str::from_utf8(&bytes).expect("svg must be UTF-8");
            assert!(text.contains("<svg"), "{path} must contain <svg");
        }
        assert!(Assets.load("icons/nonexistent.svg").unwrap().is_none());
    }
}
