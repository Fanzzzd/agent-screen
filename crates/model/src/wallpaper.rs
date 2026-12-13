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

/// The picture each Agent Display was last given, or found wearing, by
/// path. Asking macOS which picture a display shows goes to the Dock and
/// can block for a second with ten displays, so a display already labelled
/// with the picture it should wear is left alone: a screen change asks
/// macOS only about displays that need another picture. A new display is
/// labelled by its own retries once macOS has settled its screens, so the
/// screen change it causes leaves it alone too: asked mid-change, the Dock
/// is slowest.
///
/// Each `note` gets a new stamp, so a labelling that asked macOS off the
/// main thread can tell whether the display got another picture meanwhile
/// (`stamp`), as when the user picks one in Settings.
#[derive(Clone, Debug, Default)]
pub struct Labels {
    shown: std::collections::HashMap<crate::model::DisplayId, (String, u64)>,
    new: std::collections::HashSet<crate::model::DisplayId>,
    notes: u64,
}

impl Labels {
    /// Whether a screen change should label `display` with `picture`:
    /// not while its first labelling runs, nor once it wears it.
    pub fn due(&self, display: crate::model::DisplayId, picture: &str) -> bool {
        !self.new.contains(&display) && !self.wears(display, picture)
    }

    /// `display` is new and its first labelling runs (`true`) or ended
    /// (`false`), labelled or not.
    pub fn set_new(&mut self, display: crate::model::DisplayId, new: bool) {
        if new {
            self.new.insert(display);
        } else {
            self.new.remove(&display);
        }
    }

    /// Whether `display` already wears `picture`, so labelling it again
    /// would only ask macOS what it knows.
    pub fn wears(&self, display: crate::model::DisplayId, picture: &str) -> bool {
        self.shown.get(&display).is_some_and(|(p, _)| p == picture)
    }

    /// Whether to ask macOS which picture `display` shows before setting
    /// one: only while Agent Screen has given it none, as asking costs
    /// what it saves when the picture is new to the display.
    pub fn look_first(&self, display: crate::model::DisplayId) -> bool {
        !self.shown.contains_key(&display)
    }

    /// `display` now wears `picture`: set, or found already set.
    pub fn note(&mut self, display: crate::model::DisplayId, picture: &str) {
        self.notes += 1;
        self.shown.insert(display, (picture.to_owned(), self.notes));
    }

    /// Changes whenever `display` is noted with a picture or forgotten.
    /// A labelling takes it before asking macOS and drops what it found
    /// when the stamp has changed since: its picture may be stale.
    pub fn stamp(&self, display: crate::model::DisplayId) -> u64 {
        self.shown.get(&display).map_or(0, |(_, stamp)| *stamp)
    }

    /// Forget displays not in `live`, so a display that ends and an id
    /// that comes back are asked about again.
    pub fn keep_only(&mut self, live: &[crate::model::DisplayId]) {
        self.shown.retain(|id, _| live.contains(id));
        self.new.retain(|id| live.contains(id));
    }
}

/// 64-bit FNV-1a: stable across builds and platforms, unlike `std`'s
/// hasher.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &b| {
        (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// The names Agent Screen gave the displays it made, each fixed by
/// `setName`, so a display's name needn't be asked of macOS on the main
/// thread (#478). A unit-twin retry is made with the name of a display
/// still online, and macOS may tell two screens of one name apart with a
/// suffix, so a name two live displays share answers nothing: the caller
/// asks macOS, as before.
#[derive(Clone, Debug, Default)]
pub struct MadeNames {
    names: std::collections::HashMap<crate::model::DisplayId, String>,
}

impl MadeNames {
    /// `display` was made with `name`.
    pub fn remember(&mut self, display: crate::model::DisplayId, name: &str) {
        self.names.insert(display, name.to_owned());
    }

    /// `display` is gone.
    pub fn forget(&mut self, display: crate::model::DisplayId) {
        self.names.remove(&display);
    }

    /// The name `display` was made with, unless another live display has
    /// it too.
    pub fn name(&self, display: crate::model::DisplayId) -> Option<&str> {
        let name = self.names.get(&display)?;
        let shared = self
            .names
            .iter()
            .any(|(&other, n)| other != display && n == name);
        (!shared).then_some(name.as_str())
    }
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
    fn a_labelled_display_is_asked_about_once() {
        let mut labels = Labels::default();
        assert!(!labels.wears(7, "/p/indigo.png"));
        labels.note(7, "/p/indigo.png");
        // Every later screen change finds it labelled.
        assert!(labels.wears(7, "/p/indigo.png"));
        assert!(!labels.wears(8, "/p/indigo.png"));
    }

    #[test]
    fn a_new_picture_labels_the_display_again() {
        let mut labels = Labels::default();
        labels.note(7, "/p/indigo.png");
        assert!(!labels.wears(7, "/p/paper.png"));
        labels.note(7, "/p/paper.png");
        assert!(labels.wears(7, "/p/paper.png"));
        assert!(!labels.wears(7, "/p/indigo.png"));
    }

    #[test]
    fn an_ended_display_is_forgotten() {
        let mut labels = Labels::default();
        labels.note(7, "/p/a.png");
        labels.note(8, "/p/a.png");
        labels.keep_only(&[8]);
        assert!(!labels.wears(7, "/p/a.png"));
        assert!(labels.wears(8, "/p/a.png"));
    }

    #[test]
    fn a_screen_change_leaves_a_new_display_to_its_own_labelling() {
        let mut labels = Labels::default();
        labels.set_new(9, true);
        assert!(!labels.due(9, "/p/a.png"));
        // Its retries gave up unlabelled: the next screen change tries.
        labels.set_new(9, false);
        assert!(labels.due(9, "/p/a.png"));
        labels.note(9, "/p/a.png");
        assert!(!labels.due(9, "/p/a.png"));
        assert!(labels.due(9, "/p/b.png"));
    }

    #[test]
    fn macos_is_asked_only_about_a_display_given_no_picture() {
        let mut labels = Labels::default();
        assert!(labels.look_first(7));
        labels.note(7, "/p/a.png");
        // Going to another picture sets it straight away.
        assert!(!labels.look_first(7));
        labels.keep_only(&[]);
        assert!(labels.look_first(7));
    }

    #[test]
    fn a_picture_picked_while_macos_is_asked_wins() {
        let mut labels = Labels::default();
        // A new display's labelling takes its stamp, then asks macOS.
        let seen = labels.stamp(9);
        // Meanwhile the user picks Paper in Settings, which is set.
        labels.note(9, "/p/paper.png");
        // The labelling finds its stamp stale and starts over.
        assert_ne!(labels.stamp(9), seen);
        assert!(labels.wears(9, "/p/paper.png"));
        // Another display's picture leaves this one's stamp alone.
        let seen = labels.stamp(9);
        labels.note(10, "/p/paper.png");
        assert_eq!(labels.stamp(9), seen);
        // Noting the same picture again still counts as a change.
        labels.note(9, "/p/paper.png");
        assert_ne!(labels.stamp(9), seen);
    }

    #[test]
    fn an_ended_new_display_is_forgotten() {
        let mut labels = Labels::default();
        labels.set_new(9, true);
        labels.keep_only(&[]);
        assert!(labels.due(9, "/p/a.png"));
    }

    #[test]
    fn the_hash_is_fnv1a() {
        // Published test vectors.
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    /// A unit-twin retry shares its twin's name while both are online:
    /// neither answers, so macOS is asked for the real names.
    #[test]
    fn a_name_two_live_displays_share_answers_nothing() {
        let mut names = MadeNames::default();
        names.remember(10, "Agent Screen 3");
        assert_eq!(names.name(10), Some("Agent Screen 3"));
        names.remember(11, "Agent Screen 3");
        assert_eq!(names.name(10), None);
        assert_eq!(names.name(11), None);
        // A third of that name while the retry lives answers nothing either.
        names.forget(10);
        names.remember(12, "Agent Screen 3");
        assert_eq!(names.name(12), None);
        // Once the twins are gone, the name is the display's alone again.
        names.forget(11);
        assert_eq!(names.name(12), Some("Agent Screen 3"));
        names.remember(13, "Agent Screen 4");
        assert_eq!(names.name(13), Some("Agent Screen 4"));
        assert_eq!(names.name(99), None);
    }
}
