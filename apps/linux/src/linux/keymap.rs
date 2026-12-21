//! Pure Rust XKB keymap builders and macOS-to-Linux keycode translation.
//!
//! `zwp_virtual_keyboard_v1` accepts an XKB keymap file descriptor and evdev
//! keycodes (where XKB keycode = evdev keycode + 8). Building both a static US
//! ANSI keymap (for `KeyChord` chords and `hold_key`) and a dynamic Unicode
//! keymap (for arbitrary UTF-8 / CJK `type` text) avoids any `libxkbcommon` C
//! dependency and works without borrowing the user's host IME.

use agent_screen_model::keychord::{KeyChord, Modifiers};
use std::collections::HashMap;
use std::fmt::Write as _;

/// XKB modifier mask bits matching standard `xkb_compatibility "complete"`.
pub(crate) const MOD_SHIFT: u32 = 1 << 0;
pub(crate) const MOD_CTRL: u32 = 1 << 2;
pub(crate) const MOD_ALT: u32 = 1 << 3;
pub(crate) const MOD_LOGO: u32 = 1 << 6;

/// Convert `agent_screen_model::keychord::Modifiers` into XKB `depressed` mask.
pub(crate) const fn xkb_mod_mask(mods: Modifiers) -> u32 {
    let mut mask = 0u32;
    if mods.shift {
        mask |= MOD_SHIFT;
    }
    if mods.control {
        mask |= MOD_CTRL;
    }
    if mods.alt {
        mask |= MOD_ALT;
    }
    if mods.command {
        mask |= MOD_LOGO;
    }
    mask
}

/// Map a macOS virtual key code from `agent_screen_model::keychord::KeyChord`
/// to a Linux evdev key code (`<linux/input-event-codes.h>`).
pub(crate) const fn mac_code_to_evdev(mac_code: u16) -> Option<u32> {
    let ev = match mac_code {
        // Letters
        0 => 30,  // A -> KEY_A
        1 => 31,  // S -> KEY_S
        2 => 32,  // D -> KEY_D
        3 => 33,  // F -> KEY_F
        4 => 35,  // H -> KEY_H
        5 => 34,  // G -> KEY_G
        6 => 44,  // Z -> KEY_Z
        7 => 45,  // X -> KEY_X
        8 => 46,  // C -> KEY_C
        9 => 47,  // V -> KEY_V
        11 => 48, // B -> KEY_B
        12 => 16, // Q -> KEY_Q
        13 => 17, // W -> KEY_W
        14 => 18, // E -> KEY_E
        15 => 19, // R -> KEY_R
        16 => 21, // Y -> KEY_Y
        17 => 20, // T -> KEY_T
        // Numbers & symbols
        18 => 2,  // 1 -> KEY_1
        19 => 3,  // 2 -> KEY_2
        20 => 4,  // 3 -> KEY_3
        21 => 5,  // 4 -> KEY_4
        22 => 7,  // 6 -> KEY_6
        23 => 6,  // 5 -> KEY_5
        24 => 13, // = -> KEY_EQUAL
        25 => 10, // 9 -> KEY_9
        26 => 8,  // 7 -> KEY_7
        27 => 12, // - -> KEY_MINUS
        28 => 9,  // 8 -> KEY_8
        29 => 11, // 0 -> KEY_0
        30 => 27, // ] -> KEY_RIGHTBRACE
        31 => 24, // O -> KEY_O
        32 => 22, // U -> KEY_U
        33 => 26, // [ -> KEY_LEFTBRACE
        34 => 23, // I -> KEY_I
        35 => 25, // P -> KEY_P
        36 => 28, // Return -> KEY_ENTER
        37 => 38, // L -> KEY_L
        38 => 36, // J -> KEY_J
        39 => 40, // ' -> KEY_APOSTROPHE
        40 => 37, // K -> KEY_K
        41 => 39, // ; -> KEY_SEMICOLON
        42 => 43, // \ -> KEY_BACKSLASH
        43 => 51, // , -> KEY_COMMA
        44 => 53, // / -> KEY_SLASH
        45 => 49, // N -> KEY_N
        46 => 50, // M -> KEY_M
        47 => 52, // . -> KEY_DOT
        48 => 15, // Tab -> KEY_TAB
        49 => 57, // Space -> KEY_SPACE
        50 => 41, // ` -> KEY_GRAVE
        51 => 14, // BackSpace -> KEY_BACKSPACE
        53 => 1,  // Escape -> KEY_ESC
        // Modifiers
        55 => 125, // Cmd/Super -> KEY_LEFTMETA
        56 => 42,  // Shift -> KEY_LEFTSHIFT
        57 => 58,  // CapsLock -> KEY_CAPSLOCK
        58 => 56,  // Alt -> KEY_LEFTALT
        59 => 29,  // Ctrl -> KEY_LEFTCTRL
        // Keypad Enter & navigation
        76 => 96,   // KP_Enter -> KEY_KPENTER
        114 => 110, // Insert -> KEY_INSERT
        115 => 102, // Home -> KEY_HOME
        116 => 104, // PageUp -> KEY_PAGEUP
        117 => 111, // Delete -> KEY_DELETE
        119 => 107, // End -> KEY_END
        121 => 109, // PageDown -> KEY_PAGEDOWN
        123 => 105, // Left -> KEY_LEFT
        124 => 106, // Right -> KEY_RIGHT
        125 => 108, // Down -> KEY_DOWN
        126 => 103, // Up -> KEY_UP
        // Function keys F1..F20
        122 => 59,  // F1
        120 => 60,  // F2
        99 => 61,   // F3
        118 => 62,  // F4
        96 => 63,   // F5
        97 => 64,   // F6
        98 => 65,   // F7
        100 => 66,  // F8
        101 => 67,  // F9
        109 => 68,  // F10
        103 => 87,  // F11
        111 => 88,  // F12
        105 => 183, // F13
        107 => 184, // F14
        113 => 185, // F15
        106 => 186, // F16
        64 => 187,  // F17
        79 => 188,  // F18
        80 => 189,  // F19
        90 => 190,  // F20
        _ => return None,
    };
    Some(ev)
}

/// Convert a parsed `KeyChord` into `(evdev_keycode, xkb_modifier_mask)`.
pub(crate) fn chord_to_evdev(chord: KeyChord) -> anyhow::Result<(u32, u32)> {
    let evdev = mac_code_to_evdev(chord.code)
        .ok_or_else(|| anyhow::anyhow!("unsupported key code {}", chord.code))?;
    Ok((evdev, xkb_mod_mask(chord.modifiers)))
}

/// Standard US ANSI XKB keymap covering every evdev key used by `KeyChord`.
pub(crate) fn standard_us_keymap() -> String {
    // Explicit minimal self-contained XKB keymap that compiles cleanly with libxkbcommon
    // inside Sway/wlroots without relying on external xkeyboard-config include files
    // beyond standard evdev/us rules. Wait: wlroots compiles this string via
    // `xkb_keymap_new_from_string`, which resolves system `include` directives from
    // `/usr/share/X11/xkb` (installed with sway/xkb-data).
    r#"xkb_keymap {
    xkb_keycodes  { include "evdev+aliases(qwerty)" };
    xkb_types     { include "complete" };
    xkb_compat    { include "complete" };
    xkb_symbols   { include "pc+us+inet(evdev)" };
    xkb_geometry  { include "pc(pc105)" };
};
"#
    .to_string()
}

/// One batch of Unicode characters mapped into a custom XKB keymap.
#[derive(Debug, Clone)]
pub(crate) struct UnicodeBatch {
    pub keymap: String,
    /// Evdev keycodes to press and release in order.
    pub evdev_keys: Vec<u32>,
}

/// Split arbitrary UTF-8 text into one or more custom XKB keymap batches.
///
/// Each batch maps up to 200 distinct characters to evdev keycodes `1..=200`
/// (XKB keycodes `9..=208`) using `UXXXX` keysyms (and named keysyms for
/// `\n`, `\r`, `\t`, and space).
pub(crate) fn build_unicode_batches(text: &str) -> Vec<UnicodeBatch> {
    const MAX_DISTINCT: usize = 200;
    let mut batches = Vec::new();
    let mut distinct: Vec<char> = Vec::new();
    let mut index: HashMap<char, u32> = HashMap::new();
    let mut seq: Vec<u32> = Vec::new();

    for ch in text.chars() {
        let normalized = if ch == '\r' { '\n' } else { ch };
        if let Some(&evdev) = index.get(&normalized) {
            seq.push(evdev);
            continue;
        }
        if distinct.len() >= MAX_DISTINCT {
            batches.push(UnicodeBatch {
                keymap: render_unicode_keymap(&distinct),
                evdev_keys: std::mem::take(&mut seq),
            });
            distinct.clear();
            index.clear();
        }
        let slot = u32::try_from(distinct.len() + 1).unwrap_or(1);
        distinct.push(normalized);
        index.insert(normalized, slot);
        seq.push(slot);
    }

    if !seq.is_empty() {
        batches.push(UnicodeBatch {
            keymap: render_unicode_keymap(&distinct),
            evdev_keys: seq,
        });
    }
    batches
}

fn char_to_xkb_keysym(ch: char) -> String {
    match ch {
        '\n' => "Return".to_string(),
        '\t' => "Tab".to_string(),
        ' ' => "space".to_string(),
        '\x08' => "BackSpace".to_string(),
        '\x1b' => "Escape".to_string(),
        c => format!("U{:04X}", u32::from(c)),
    }
}

fn render_unicode_keymap(chars: &[char]) -> String {
    let mut out = String::from(
        "xkb_keymap {\n\
         xkb_keycodes \"(unnamed)\" {\n\
         minimum = 8;\n\
         maximum = 255;\n",
    );
    for idx in 1..=chars.len() {
        let xkb_code = idx + 8;
        writeln!(out, "<K{idx}> = {xkb_code};").ok();
    }
    out.push_str(
        "};\n\
         xkb_types \"(unnamed)\" { include \"complete\" };\n\
         xkb_compatibility \"(unnamed)\" { include \"complete\" };\n\
         xkb_symbols \"(unnamed)\" {\n",
    );
    for (i, &ch) in chars.iter().enumerate() {
        let idx = i + 1;
        let sym = char_to_xkb_keysym(ch);
        writeln!(out, "key <K{idx}> {{ [ {sym} ] }};").ok();
    }
    out.push_str("};\n};\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_common_chords() {
        let chord = KeyChord::parse("ctrl+shift+c").expect("parse");
        let (evdev, mask) = chord_to_evdev(chord).expect("map");
        assert_eq!(evdev, 46); // KEY_C
        assert_eq!(mask, MOD_CTRL | MOD_SHIFT);

        let ret = KeyChord::parse("Return").expect("parse");
        assert_eq!(chord_to_evdev(ret).expect("map"), (28, 0));
    }

    #[test]
    fn builds_unicode_keymap_for_ascii_and_cjk() {
        let batches = build_unicode_batches("Hi 你好\n");
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].evdev_keys, vec![1, 2, 3, 4, 5, 6]);
        assert!(batches[0].keymap.contains("U4F60")); // 你
        assert!(batches[0].keymap.contains("U597D")); // 好
        assert!(batches[0].keymap.contains("Return"));
        assert!(standard_us_keymap().contains("xkb_keymap"));
    }
}
