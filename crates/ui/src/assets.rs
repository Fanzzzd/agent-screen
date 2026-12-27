//! Canonical SVG icon set embedded once for macOS, Windows, and Linux.

use gpui::{AssetSource, Result, SharedString};
use std::borrow::Cow;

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
            "icons/sidebar.svg" => include_bytes!("../assets/icons/sidebar.svg"),
            "icons/sidebar-shown.svg" => include_bytes!("../assets/icons/sidebar-shown.svg"),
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
    fn every_icon_file_loads_as_svg() {
        let icons = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/icons");
        for file in fs_err::read_dir(icons).unwrap() {
            let name = file.unwrap().file_name().into_string().unwrap();
            let bytes = Assets.load(&format!("icons/{name}")).unwrap();
            let bytes = bytes.unwrap_or_else(|| panic!("{name} isn't embedded"));
            let text = std::str::from_utf8(&bytes).expect("svg must be UTF-8");
            assert!(text.contains("<svg"), "{name}");
        }
        assert!(Assets.load("icons/nonexistent.svg").unwrap().is_none());
    }
}
