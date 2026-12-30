//! A key plus modifiers, parsed from xdotool-style names such as "Return",
//! "ctrl+c" or "cmd+shift+t", the syntax computer-use models already emit.
//! Key codes are macOS virtual key codes (US ANSI).

#[cfg(not(test))]
use crate::prelude::*;
#[expect(clippy::struct_excessive_bools, reason = "one flag per modifier key")]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Modifiers {
    pub control: bool,
    pub shift: bool,
    pub alt: bool,
    pub command: bool,
    pub function: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct KeyChord {
    pub code: u16,
    pub modifiers: Modifiers,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("unknown key \"{0}\"")]
    UnknownKey(String),
    #[error("empty key chord")]
    Empty,
}

impl KeyChord {
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        let parts: Vec<&str> = text
            .split('+')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        let (key, mods) = parts.split_last().ok_or(ParseError::Empty)?;
        let mut modifiers = Modifiers::default();
        for name in mods {
            match modifier(name) {
                Some((set, _)) => set(&mut modifiers),
                None => return Err(ParseError::UnknownKey((*name).into())),
            }
        }
        // A modifier on its own is a key too, e.g. "shift" or "Control_L".
        if let Some((_, code)) = modifier(key) {
            return Ok(Self { code, modifiers });
        }
        // "plus" is Shift and the = key on US ANSI.
        if key.eq_ignore_ascii_case("plus") {
            modifiers.shift = true;
            return Ok(Self {
                code: 24,
                modifiers,
            });
        }
        // Uppercase single letters imply Shift, as in xdotool.
        let mut chars = key.chars();
        if let (Some(c), None) = (chars.next(), chars.next())
            && c.is_uppercase()
        {
            modifiers.shift = true;
        }
        if let Some(code) = key_code(&key.to_lowercase()) {
            return Ok(Self { code, modifiers });
        }
        Err(ParseError::UnknownKey((*key).into()))
    }

    /// Chords separated by spaces, pressed in order, as in xdotool's
    /// "ctrl+a `BackSpace`".
    pub fn parse_sequence(text: &str) -> Result<Vec<Self>, ParseError> {
        let chords = text
            .split_whitespace()
            .map(Self::parse)
            .collect::<Result<Vec<_>, _>>()?;
        if chords.is_empty() {
            return Err(ParseError::Empty);
        }
        Ok(chords)
    }

    /// Modifier names only, as click actions take them: `["shift", "cmd"]`.
    pub fn parse_modifiers(names: &[String]) -> Result<Modifiers, ParseError> {
        if names.is_empty() {
            return Ok(Modifiers::default());
        }
        Ok(Self::parse(&format!("{}+a", names.join("+")))?.modifiers)
    }
}

/// A modifier name, with xdotool's left/right variants: how it sets
/// Modifiers, and its own key code.
type SetModifier = fn(&mut Modifiers);

fn modifier(name: &str) -> Option<(SetModifier, u16)> {
    let name = name.to_lowercase();
    let base = name
        .strip_suffix("_l")
        .or_else(|| name.strip_suffix("_r"))
        .unwrap_or(&name);
    Some(match base {
        "ctrl" | "control" => (|m: &mut Modifiers| m.control = true, 59),
        "shift" => (|m: &mut Modifiers| m.shift = true, 56),
        "alt" | "option" | "opt" => (|m: &mut Modifiers| m.alt = true, 58),
        "cmd" | "command" | "super" | "meta" => (|m: &mut Modifiers| m.command = true, 55),
        "fn" => (|m: &mut Modifiers| m.function = true, 63),
        _ => return None,
    })
}

const FUNCTION_KEYS: [u16; 20] = [
    122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79, 80, 90,
];

/// Whose shortcuts the app under a chord follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Keymap {
    /// macOS: shortcuts on Command, the text system's caret keys on Control.
    Mac,
    /// Linux and Windows: shortcuts on Control, menus and history on Alt,
    /// the desktop's own on Super.
    Pc,
}

/// Whether a chord writes the selection to the Mac's one clipboard, which is
/// the user's: Command-C or Command-X, with or without Option.
pub fn writes_clipboard(chord: KeyChord) -> bool {
    let Modifiers {
        control,
        shift,
        command,
        ..
    } = chord.modifiers;
    // C, X
    command && !control && !shift && matches!(chord.code, 8 | 7)
}

/// The answer to a chord that [`writes_clipboard`].
pub const CLIPBOARD_IS_THE_USERS: &str = "nothing was sent: copy and cut would replace what the user has on their clipboard. Read text with act_on_element read_text, put it in place with insert_text or set_value, and remove it with BackSpace.";

/// Whether a chord may show another view: Return, Escape, Tab, a vertical
/// arrow or page key, a function key, or a shortcut. Typing, deleting,
/// moving the caret along its line and the clipboard keep the view.
pub fn navigates(chord: KeyChord) -> bool {
    navigates_on(chord, Keymap::Mac)
}

/// As [`navigates`], in an app that follows `keymap`.
pub fn navigates_on(chord: KeyChord, keymap: Keymap) -> bool {
    match chord.code {
        // Return, Tab, Escape, keypad Enter, the page keys, Down, Up
        36 | 48 | 53 | 76 | 116 | 121 | 125 | 126 => true,
        // A modifier or Caps Lock by itself
        55..=59 | 63 => false,
        code if FUNCTION_KEYS.contains(&code) => true,
        _ => match keymap {
            Keymap::Mac => mac_shortcut(chord),
            Keymap::Pc => pc_shortcut(chord),
        },
    }
}

fn mac_shortcut(chord: KeyChord) -> bool {
    let Modifiers {
        control,
        shift,
        alt,
        command,
        ..
    } = chord.modifiers;
    match chord.code {
        // Help
        114 => true,
        // Select All, Cut, Copy; Paste, also as plain text
        0 | 7 | 8 if command => control || shift || alt,
        9 if command => control,
        _ if command => true,
        // The text system's caret and delete keys: a, d, f, h, b, e, y, t, k
        0 | 2 | 3 | 4 | 11 | 14 | 16 | 17 | 40 if control => false,
        _ => control,
    }
}

fn pc_shortcut(chord: KeyChord) -> bool {
    let Modifiers {
        control,
        shift,
        alt,
        command,
        ..
    } = chord.modifiers;
    match chord.code {
        _ if command || alt => true,
        // BackSpace, Delete, Left and Right, by word with Control; Insert,
        // which copies with Control and pastes with Shift
        51 | 114 | 117 | 123 | 124 => false,
        // Select All, Cut, Copy; Paste, also as plain text
        0 | 7 | 8 if control => shift,
        9 if control => false,
        _ => control,
    }
}

/// Whether typing `text` presses a key that navigates.
pub fn text_navigates(text: &str) -> bool {
    text.contains(['\n', '\r', '\t', '\u{1b}'])
}

fn key_code(name: &str) -> Option<u16> {
    if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<usize>().ok()) {
        return FUNCTION_KEYS.get(n.checked_sub(1)?).copied();
    }
    Some(match name {
        "a" => 0,
        "s" => 1,
        "d" => 2,
        "f" => 3,
        "h" => 4,
        "g" => 5,
        "z" => 6,
        "x" => 7,
        "c" => 8,
        "v" => 9,
        "b" => 11,
        "q" => 12,
        "w" => 13,
        "e" => 14,
        "r" => 15,
        "y" => 16,
        "t" => 17,
        "1" => 18,
        "2" => 19,
        "3" => 20,
        "4" => 21,
        "6" => 22,
        "5" => 23,
        "=" | "equal" => 24,
        "9" => 25,
        "7" => 26,
        "-" | "minus" => 27,
        "8" => 28,
        "0" => 29,
        "]" | "bracketright" => 30,
        "o" => 31,
        "u" => 32,
        "[" | "bracketleft" => 33,
        "i" => 34,
        "p" => 35,
        "l" => 37,
        "j" => 38,
        "'" | "apostrophe" => 39,
        "k" => 40,
        ";" | "semicolon" => 41,
        "\\" | "backslash" => 42,
        "," | "comma" => 43,
        "/" | "slash" => 44,
        "n" => 45,
        "m" => 46,
        "." | "period" => 47,
        "`" | "grave" => 50,
        "return" | "enter" => 36,
        "kp_enter" => 76,
        "tab" => 48,
        "space" => 49,
        "backspace" => 51,
        "delete" => 117,
        "escape" | "esc" => 53,
        "left" => 123,
        "right" => 124,
        "down" => 125,
        "up" => 126,
        "home" => 115,
        "end" => 119,
        "page_up" | "pageup" | "prior" => 116,
        "page_down" | "pagedown" | "next" => 121,
        "insert" | "help" => 114,
        "caps_lock" | "capslock" => 57,
        _ => return None,
    })
}

/// The key presses that type `text` on a US keyboard, as a hand types it
/// into an input method, which composes from keys, not characters. The
/// first character no key types is the error.
pub fn keys_for_text(text: &str) -> Result<Vec<KeyChord>, char> {
    const SHIFTED: [(char, char); 21] = [
        ('!', '1'),
        ('@', '2'),
        ('#', '3'),
        ('$', '4'),
        ('%', '5'),
        ('^', '6'),
        ('&', '7'),
        ('*', '8'),
        ('(', '9'),
        (')', '0'),
        ('_', '-'),
        ('+', '='),
        ('{', '['),
        ('}', ']'),
        ('|', '\\'),
        (':', ';'),
        ('"', '\''),
        ('<', ','),
        ('>', '.'),
        ('?', '/'),
        ('~', '`'),
    ];
    text.chars()
        .map(|c| {
            let (name, shift) = match c {
                ' ' => ("space".to_string(), false),
                '\n' | '\r' => ("return".to_string(), false),
                '\t' => ("tab".to_string(), false),
                c if c.is_ascii_uppercase() => (c.to_ascii_lowercase().to_string(), true),
                c => match SHIFTED.iter().find(|(s, _)| *s == c) {
                    Some((_, base)) => (base.to_string(), true),
                    None => (c.to_string(), false),
                },
            };
            let code = key_code(&name).ok_or(c)?;
            Ok(KeyChord {
                code,
                modifiers: Modifiers {
                    shift,
                    ..Modifiers::default()
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_copy_and_cut_write_the_clipboard() {
        for (keys, writes) in [
            ("cmd+c", true),
            ("cmd+x", true),
            ("cmd+alt+c", true),
            ("cmd+v", false),
            ("cmd+z", false),
            ("cmd+shift+c", false),
            ("ctrl+c", false),
            ("c", false),
        ] {
            assert_eq!(
                writes_clipboard(KeyChord::parse(keys).unwrap()),
                writes,
                "{keys}"
            );
        }
    }

    #[test]
    fn text_becomes_the_keys_a_hand_presses() {
        let keys = keys_for_text("zH !").unwrap();
        assert_eq!(
            keys.iter()
                .map(|k| (k.code, k.modifiers.shift))
                .collect::<Vec<_>>(),
            [(6, false), (4, true), (49, false), (18, true)]
        );
        assert_eq!(keys_for_text("中"), Err('中'));
    }

    use super::*;

    #[test]
    fn xdotool_names_models_emit() {
        let c = KeyChord::parse("Control_L+a").unwrap();
        assert!(c.modifiers.control && c.code == 0);
        let plus = KeyChord::parse("cmd+plus").unwrap();
        assert!(plus.modifiers.command && plus.modifiers.shift && plus.code == 24);
        assert_eq!(KeyChord::parse("shift").unwrap().code, 56);
        assert_eq!(KeyChord::parse("F13").unwrap().code, 105);
        assert_eq!(KeyChord::parse("Insert").unwrap().code, 114);
        let seq = KeyChord::parse_sequence("ctrl+a BackSpace").unwrap();
        assert_eq!(seq.len(), 2);
        assert_eq!(seq[1].code, 51);
    }

    #[test]
    fn chords() {
        let chord = KeyChord::parse("cmd+shift+t").unwrap();
        assert_eq!(chord.code, 17);
        assert!(chord.modifiers.command && chord.modifiers.shift);
        assert_eq!(KeyChord::parse("Return").unwrap().code, 36);
        assert!(KeyChord::parse("A").unwrap().modifiers.shift);
        assert_eq!(KeyChord::parse("f12").unwrap().code, 111);
        assert_eq!(
            KeyChord::parse("cmd+nope"),
            Err(ParseError::UnknownKey("nope".into()))
        );
        assert_eq!(KeyChord::parse("+"), Err(ParseError::Empty));
        assert_eq!(
            KeyChord::parse("f21"),
            Err(ParseError::UnknownKey("f21".into()))
        );
    }

    #[test]
    fn keys_that_may_show_another_view_navigate() {
        for keys in [
            "Return",
            "kp_enter",
            "shift+Return",
            "alt+Return",
            "Escape",
            "Tab",
            "shift+Tab",
            "ctrl+Tab",
            "Up",
            "Down",
            "alt+Up",
            "shift+Down",
            "Page_Up",
            "Page_Down",
            "F5",
            "F13",
            "Help",
            "cmd+Return",
            "cmd+k",
            "cmd+1",
            "cmd+z",
            "cmd+w",
            "cmd+Left",
            "cmd+BackSpace",
            "cmd+bracketleft",
            "cmd+space",
            "cmd+shift+c",
            "cmd+alt+x",
            "cmd+ctrl+v",
            "cmd+shift+a",
            "ctrl+n",
            "ctrl+p",
            "ctrl+v",
            "ctrl+c",
            "ctrl+Left",
            "ctrl+space",
            "ctrl+cmd+a",
        ] {
            assert!(navigates(KeyChord::parse(keys).unwrap()), "{keys}");
        }
    }

    #[test]
    fn typing_the_caret_and_the_clipboard_keep_the_view() {
        for keys in [
            "a",
            "A",
            "5",
            "space",
            "plus",
            "alt+e",
            "BackSpace",
            "Delete",
            "alt+BackSpace",
            "Left",
            "Right",
            "shift+Right",
            "alt+Left",
            "Home",
            "End",
            "shift+End",
            "cmd+a",
            "cmd+c",
            "cmd+x",
            "cmd+v",
            "cmd+shift+v",
            "cmd+shift+alt+v",
            "ctrl+a",
            "ctrl+e",
            "ctrl+k",
            "ctrl+h",
            "shift",
            "cmd",
            "ctrl+shift",
            "caps_lock",
            "fn",
        ] {
            assert!(!navigates(KeyChord::parse(keys).unwrap()), "{keys}");
        }
    }

    #[test]
    fn on_a_pc_shortcuts_menus_and_history_may_show_another_view() {
        for keys in [
            "Return",
            "KP_Enter",
            "Escape",
            "Tab",
            "shift+Tab",
            "ctrl+Tab",
            "alt+Tab",
            "Up",
            "shift+Down",
            "ctrl+Up",
            "Page_Down",
            "F5",
            "alt+F4",
            "alt+Left",
            "alt+Right",
            "alt+shift+Left",
            "alt+Home",
            "alt+e",
            "alt+1",
            "alt+v",
            "ctrl+f",
            "ctrl+k",
            "ctrl+n",
            "ctrl+t",
            "ctrl+w",
            "ctrl+z",
            "ctrl+1",
            "ctrl+space",
            "ctrl+Home",
            "ctrl+bracketleft",
            "ctrl+shift+a",
            "ctrl+shift+c",
            "ctrl+shift+x",
            "ctrl+shift+t",
            "ctrl+alt+a",
            "ctrl+alt+c",
            "ctrl+alt+v",
            "ctrl+alt+Left",
            "ctrl+shift+alt+v",
            "super+a",
            "super+c",
            "super+v",
            "meta+x",
            "super+Left",
            "super+space",
            "super+shift+v",
            "ctrl+super+v",
            "alt+Insert",
            "super+Insert",
        ] {
            let chord = KeyChord::parse(keys).unwrap();
            assert!(navigates_on(chord, Keymap::Pc), "{keys}");
        }
    }

    #[test]
    fn on_a_pc_typing_the_caret_and_the_clipboard_keep_the_view() {
        for keys in [
            "a",
            "A",
            "5",
            "space",
            "plus",
            "BackSpace",
            "Delete",
            "ctrl+BackSpace",
            "ctrl+Delete",
            "Left",
            "Right",
            "shift+Right",
            "ctrl+Left",
            "ctrl+Right",
            "ctrl+shift+Left",
            "Home",
            "shift+End",
            "ctrl+a",
            "ctrl+c",
            "ctrl+x",
            "ctrl+v",
            "ctrl+shift+v",
            "Insert",
            "ctrl+Insert",
            "shift+Insert",
            "shift+Delete",
            "ctrl",
            "shift",
            "alt",
            "super",
            "ctrl+shift",
            "caps_lock",
        ] {
            let chord = KeyChord::parse(keys).unwrap();
            assert!(!navigates_on(chord, Keymap::Pc), "{keys}");
        }
    }

    #[test]
    fn the_same_chord_means_what_its_keymap_says() {
        for (keys, mac, pc) in [
            ("ctrl+a", false, false),
            ("ctrl+c", true, false),
            ("ctrl+v", true, false),
            ("ctrl+k", false, true),
            ("cmd+c", false, true),
            ("cmd+v", false, true),
            ("alt+Left", false, true),
            ("ctrl+Left", true, false),
        ] {
            let chord = KeyChord::parse(keys).unwrap();
            assert_eq!(navigates(chord), mac, "{keys} on a Mac");
            assert_eq!(navigates_on(chord, Keymap::Mac), mac, "{keys} on a Mac");
            assert_eq!(navigates_on(chord, Keymap::Pc), pc, "{keys} on a PC");
        }
    }

    #[test]
    fn typed_text_navigates_with_return_tab_or_escape() {
        for text in ["hi\n", "hi\r", "a\tb", "\u{1b}"] {
            assert!(text_navigates(text), "{text:?}");
        }
        assert!(!text_navigates("hi there, 你好"));
    }
}
