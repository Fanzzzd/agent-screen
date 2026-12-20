//! Pure Viewer Pointer Portal coordinate projection and keystroke translation.
//!
//! Compiled on all targets in tests so geometry and key-chord rules are verified
//! on both macOS and Linux CI.

use agent_screen_model::keychord::{KeyChord, Modifiers};

/// Letterboxed content rectangle inside the Viewer's screen container (window points).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ContentRect {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

/// Action produced by translating a GPUI `KeyDownEvent` into isolated display input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PortalKeyAction {
    Chord(KeyChord),
    Text(String),
}

/// Platform-neutral snapshot of a GPUI keystroke for deterministic unit testing.
#[derive(Clone, Copy, Debug)]
pub(crate) struct KeyInput<'a> {
    pub key: &'a str,
    pub key_char: Option<&'a str>,
    pub modifiers: Modifiers,
}

/// Compute the aspect-preserving rectangle of `(display_w, display_h)` inside
/// `(container_w, container_h)` matching `ObjectFit::Contain`.
pub(crate) fn fit_aspect(
    container_w: f64,
    container_h: f64,
    display_w: u32,
    display_h: u32,
) -> Option<ContentRect> {
    if container_w <= 0.0 || container_h <= 0.0 || display_w == 0 || display_h == 0 {
        return None;
    }
    let dw = f64::from(display_w);
    let dh = f64::from(display_h);
    let scale = (container_w / dw).min(container_h / dh);
    let width = dw * scale;
    let height = dh * scale;
    Some(ContentRect {
        left: (container_w - width) * 0.5,
        top: (container_h - height) * 0.5,
        width,
        height,
    })
}

/// Project a container-local pointer position onto native display pixels.
/// Returns `None` when the pointer lies in the letterbox margin outside the image.
pub(crate) fn map_point(
    container_w: f64,
    container_h: f64,
    local_x: f64,
    local_y: f64,
    display_w: u32,
    display_h: u32,
) -> Option<(f64, f64)> {
    let rect = fit_aspect(container_w, container_h, display_w, display_h)?;
    if local_x < rect.left
        || local_x > rect.left + rect.width
        || local_y < rect.top
        || local_y > rect.top + rect.height
    {
        return None;
    }
    let rx = ((local_x - rect.left) / rect.width).clamp(0.0, 1.0);
    let ry = ((local_y - rect.top) / rect.height).clamp(0.0, 1.0);
    let max_x = f64::from(display_w.saturating_sub(1));
    let max_y = f64::from(display_h.saturating_sub(1));
    Some((
        (rx * max_x).clamp(0.0, max_x),
        (ry * max_y).clamp(0.0, max_y),
    ))
}

/// Project a container-local pointer position onto native display pixels, clamping
/// coordinates that fall in the letterbox margin or outside the container (used for
/// mouse-up releases that end a drag outside the image).
pub(crate) fn map_point_clamped(
    container_w: f64,
    container_h: f64,
    local_x: f64,
    local_y: f64,
    display_w: u32,
    display_h: u32,
) -> Option<(f64, f64)> {
    let rect = fit_aspect(container_w, container_h, display_w, display_h)?;
    let rx = ((local_x - rect.left) / rect.width).clamp(0.0, 1.0);
    let ry = ((local_y - rect.top) / rect.height).clamp(0.0, 1.0);
    let max_x = f64::from(display_w.saturating_sub(1));
    let max_y = f64::from(display_h.saturating_sub(1));
    Some((
        (rx * max_x).clamp(0.0, max_x),
        (ry * max_y).clamp(0.0, max_y),
    ))
}

/// Translate one GPUI keystroke into a `KeyChord` or UTF-8 text payload.
/// Never logs key characters so password fields remain private.
pub(crate) fn translate_key(input: KeyInput<'_>) -> Option<PortalKeyAction> {
    let normalized = normalize_gpui_key_name(input.key);
    let mods = input.modifiers;
    let has_shortcut_mod = mods.control || mods.alt || mods.command;
    let is_special = is_special_key(normalized);

    if has_shortcut_mod || is_special {
        let mut parts: Vec<&str> = Vec::with_capacity(5);
        if mods.control {
            parts.push("ctrl");
        }
        if mods.alt {
            parts.push("alt");
        }
        if mods.shift {
            parts.push("shift");
        }
        if mods.command {
            parts.push("super");
        }
        parts.push(normalized);
        let chord_str = parts.join("+");
        if let Ok(chord) = KeyChord::parse(&chord_str) {
            return Some(PortalKeyAction::Chord(chord));
        }
    }

    if let Some(ch) = input.key_char
        && !ch.is_empty()
        && !ch.chars().all(char::is_control)
    {
        return Some(PortalKeyAction::Text(ch.to_string()));
    }

    // Fallback for ASCII single-char keys without `key_char` populated.
    if !has_shortcut_mod
        && input.key.chars().count() == 1
        && let Some(c) = input.key.chars().next()
        && !c.is_control()
    {
        let out = if mods.shift {
            c.to_uppercase().collect::<String>()
        } else {
            c.to_string()
        };
        return Some(PortalKeyAction::Text(out));
    }

    None
}

fn normalize_gpui_key_name(key: &str) -> &str {
    match key {
        "enter" => "return",
        "escape" => "escape",
        "backspace" => "backspace",
        "tab" => "tab",
        "delete" => "delete",
        "space" | " " => "space",
        "up" => "up",
        "down" => "down",
        "left" => "left",
        "right" => "right",
        "home" => "home",
        "end" => "end",
        "pageup" => "pageup",
        "pagedown" => "pagedown",
        other => other,
    }
}

fn is_special_key(name: &str) -> bool {
    matches!(
        name,
        "return"
            | "escape"
            | "backspace"
            | "tab"
            | "delete"
            | "up"
            | "down"
            | "left"
            | "right"
            | "home"
            | "end"
            | "pageup"
            | "pagedown"
            | "f1"
            | "f2"
            | "f3"
            | "f4"
            | "f5"
            | "f6"
            | "f7"
            | "f8"
            | "f9"
            | "f10"
            | "f11"
            | "f12"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_projection_rejects_margins_and_maps_corners() {
        // 1280x800 (1.6 aspect) inside 1000x1000 -> fitted width=1000, height=625, top=187.5
        assert!(map_point(1000.0, 1000.0, 500.0, 100.0, 1280, 800).is_none());
        assert!(map_point(1000.0, 1000.0, 500.0, 900.0, 1280, 800).is_none());

        let (x0, y0) = map_point(1000.0, 1000.0, 0.0, 187.5, 1280, 800).unwrap();
        assert!(x0.abs() < 0.01 && y0.abs() < 0.01);

        let (xc, yc) = map_point(1000.0, 1000.0, 500.0, 500.0, 1280, 800).unwrap();
        assert!((xc - 639.5).abs() < 0.5 && (yc - 399.5).abs() < 0.5);

        let (clamped_x, clamped_y) =
            map_point_clamped(1000.0, 1000.0, -50.0, 999.0, 1280, 800).unwrap();
        assert!(clamped_x.abs() < 0.01 && (clamped_y - 799.0).abs() < 0.01);
    }

    #[test]
    fn key_translation_distinguishes_shortcuts_special_keys_and_unicode_text() {
        let ctrl_c = translate_key(KeyInput {
            key: "c",
            key_char: None,
            modifiers: Modifiers {
                control: true,
                ..Default::default()
            },
        });
        assert!(matches!(ctrl_c, Some(PortalKeyAction::Chord(_))));

        let enter = translate_key(KeyInput {
            key: "enter",
            key_char: Some("\n"),
            modifiers: Modifiers::default(),
        });
        assert!(matches!(enter, Some(PortalKeyAction::Chord(_))));

        let zh = translate_key(KeyInput {
            key: "a",
            key_char: Some("你"),
            modifiers: Modifiers::default(),
        });
        assert_eq!(zh, Some(PortalKeyAction::Text("你".into())));
    }
}
