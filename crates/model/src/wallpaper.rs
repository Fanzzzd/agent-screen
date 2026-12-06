//! Which picture Agent Displays wear: Agent Screen's own, which names each
//! display (`display_picture`), one of the built-in pictures, or the
//! user's. The choice is kept apart from the user's picture, so picking a
//! built-in one and going back keeps the user's picture.

/// A picture that ships inside the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltIn {
    /// Lowercase, the file's stem and Settings' debug surface suffix.
    pub id: &'static str,
    pub en: &'static str,
    pub zh: &'static str,
}

/// In Settings' order.
pub const BUILT_IN: [BuiltIn; 5] = [
    BuiltIn {
        id: "indigo",
        en: "Indigo",
        zh: "靛蓝",
    },
    BuiltIn {
        id: "paper",
        en: "Paper",
        zh: "素纸",
    },
    BuiltIn {
        id: "mist",
        en: "Mist",
        zh: "雾蓝",
    },
    BuiltIn {
        id: "amber",
        en: "Amber",
        zh: "暖杏",
    },
    BuiltIn {
        id: "sky",
        en: "Sky",
        zh: "彩霞",
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Choice {
    /// Agent Screen's own, with the display's name.
    #[default]
    Default,
    /// A `BUILT_IN` id.
    BuiltIn(&'static str),
    /// The picture the user chose with Choose….
    Custom,
}

impl Choice {
    /// The choice as stored, from the stored text, if any, and whether the
    /// user's picture is there. Before the choice was stored, having a
    /// picture meant it was in use, so no text means Custom then. A choice
    /// whose picture is gone falls back to Default.
    pub fn load(stored: Option<&str>, has_custom: bool) -> Choice {
        match stored.map(str::trim) {
            None => {
                if has_custom {
                    Choice::Custom
                } else {
                    Choice::Default
                }
            }
            Some("custom") if has_custom => Choice::Custom,
            Some(text) => Choice::parse(text)
                .filter(|c| *c != Choice::Custom)
                .unwrap_or_default(),
        }
    }

    /// `default`, `custom` or a built-in id.
    pub fn parse(text: &str) -> Option<Choice> {
        match text {
            "default" => Some(Choice::Default),
            "custom" => Some(Choice::Custom),
            id => BUILT_IN
                .iter()
                .find(|b| b.id == id)
                .map(|b| Choice::BuiltIn(b.id)),
        }
    }

    /// What `load` and `parse` read back.
    pub fn as_str(self) -> &'static str {
        match self {
            Choice::Default => "default",
            Choice::Custom => "custom",
            Choice::BuiltIn(id) => id,
        }
    }

    /// Every choice Settings shows, in its order; Custom only when the
    /// user has a picture.
    pub fn all(has_custom: bool) -> Vec<Choice> {
        std::iter::once(Choice::Default)
            .chain(BUILT_IN.iter().map(|b| Choice::BuiltIn(b.id)))
            .chain(has_custom.then_some(Choice::Custom))
            .collect()
    }
}

/// The name of the copy of built-in picture `id` with content `bytes`:
/// new artwork gets a new name, as macOS skips setting a picture whose
/// URL a display already shows.
pub fn file_name(id: &str, bytes: &[u8]) -> String {
    format!("{id}-{:016x}.png", fnv1a(bytes))
}

/// Whether `file` is a copy of built-in picture `id`, current or not.
pub fn is_copy_of(file: &str, id: &str) -> bool {
    file.strip_prefix(id)
        .and_then(|rest| rest.strip_prefix('-'))
        .and_then(|rest| rest.strip_suffix(".png"))
        .is_some_and(|hash| hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// 64-bit FNV-1a: stable across builds and platforms, unlike `std`'s
/// hasher.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &b| {
        (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_stored_means_the_picture_in_use_before_choices_were_kept() {
        assert_eq!(Choice::load(None, true), Choice::Custom);
        assert_eq!(Choice::load(None, false), Choice::Default);
    }

    #[test]
    fn a_stored_choice_round_trips() {
        for choice in Choice::all(true) {
            assert_eq!(Choice::load(Some(choice.as_str()), true), choice);
        }
        assert_eq!(
            Choice::load(Some("paper\n"), false),
            Choice::BuiltIn("paper")
        );
    }

    #[test]
    fn a_built_in_choice_keeps_the_users_picture_for_later() {
        // Choosing Paper with a picture of one's own leaves Custom offered.
        assert_eq!(Choice::load(Some("paper"), true), Choice::BuiltIn("paper"));
        assert!(Choice::all(true).contains(&Choice::Custom));
    }

    #[test]
    fn a_choice_whose_picture_is_gone_falls_back_to_default() {
        assert_eq!(Choice::load(Some("custom"), false), Choice::Default);
        assert_eq!(Choice::load(Some("removed-in-1.0"), true), Choice::Default);
        assert_eq!(Choice::load(Some(""), true), Choice::Default);
    }

    #[test]
    fn settings_offers_custom_only_with_a_picture() {
        assert_eq!(Choice::all(false).len(), 1 + BUILT_IN.len());
        assert_eq!(Choice::all(true).last(), Some(&Choice::Custom));
        assert_eq!(Choice::all(true)[0], Choice::Default);
    }

    #[test]
    fn built_in_ids_are_unique_and_parse_back() {
        for (i, b) in BUILT_IN.iter().enumerate() {
            assert_eq!(Choice::parse(b.id), Some(Choice::BuiltIn(b.id)));
            assert!(BUILT_IN[i + 1..].iter().all(|o| o.id != b.id));
            assert!(b.id.bytes().all(|c| c.is_ascii_lowercase()));
        }
    }

    #[test]
    fn new_artwork_gets_a_new_file_name() {
        let old = file_name("paper", b"old artwork");
        assert_eq!(old, file_name("paper", b"old artwork"));
        assert_ne!(old, file_name("paper", b"new artwork"));
        assert_ne!(old, file_name("mist", b"old artwork"));
    }

    #[test]
    fn file_names_are_recognized_as_copies() {
        let name = file_name("sky", b"x");
        assert!(is_copy_of(&name, "sky"));
        assert!(!is_copy_of(&name, "paper"));
        assert!(!is_copy_of("sky-notahash.png", "sky"));
        assert!(!is_copy_of("skyline-0123456789abcdef.png", "sky"));
    }

    #[test]
    fn the_hash_is_fnv1a() {
        // Published test vectors.
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }
}
