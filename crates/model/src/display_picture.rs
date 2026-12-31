//! Agent Screen's own desktop picture for an Agent Display: drawn by the
//! app at the display's size, with the display's name, so System Settings,
//! which shows each display with its desktop, tells it apart from the
//! user's monitors. The app draws it, so it needs no file in the bundle and
//! keeps working wherever the app runs from.

#[cfg(not(test))]
use crate::prelude::*;
use core::time::Duration;

/// The picture's background, sRGB 0-255: the purple Agent Displays had.
pub const BACKGROUND: (u8, u8, u8) = (69, 61, 111);

/// Where the two lines go on a picture `width` × `height` pixels, in
/// pixels with the origin at the bottom left, as `AppKit` draws.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// The display's name, the big line.
    pub title_size: f64,
    /// Center of the title line, from the bottom.
    pub title_center: f64,
    /// The line under it.
    pub tagline_size: f64,
    pub tagline_center: f64,
    /// Widest a line may be; the app shrinks a line drawn wider.
    pub max_width: f64,
}

/// Sizes that keep "Agent Screen e2e 12" on one line on a wide display and
/// on a 640 × 1600 portrait one: the title is at most a fourteenth of the
/// width and a ninth of the height.
pub fn layout(width: f64, height: f64) -> Layout {
    let title_size = (width / 14.0).min(height / 9.0).max(1.0);
    let tagline_size = title_size * 0.34;
    // Slightly above the middle, as the eye reads a centered pair.
    let title_center = height * 0.55;
    let tagline_center = title_center - title_size * 0.95;
    Layout {
        title_size,
        title_center,
        tagline_size,
        tagline_center,
        max_width: width * 0.86,
    }
}

/// The font size that fits text measured `measured` wide at `size` into
/// `max_width`: `size` when it fits.
pub fn fit(size: f64, measured: f64, max_width: f64) -> f64 {
    if measured <= max_width || measured <= 0.0 {
        size
    } else {
        size * max_width / measured
    }
}

/// The name a picture shows for the screen called `name`: without the random
/// last word each new display's name has. macOS keeps a full-size bitmap of
/// every picture a screen ever showed, 16 MB each, and never drops one, so
/// displays with the same number share a picture.
pub fn label(name: &str) -> &str {
    match name.rsplit_once(' ') {
        Some((rest, last)) if last.len() == 8 && last.bytes().all(|b| b.is_ascii_hexdigit()) => {
            rest
        }
        _ => name,
    }
}

/// The picture's file name for the screen called `name`, `width` ×
/// `height` pixels, in `lang`. Each differs in its name: macOS skips
/// setting a picture whose URL a screen already shows, and a display that
/// changed size or language needs a new one.
pub fn file_name(name: &str, width: u32, height: u32, lang: &str) -> String {
    format!("{} {width}x{height} {lang} v1.png", safe(name))
}

fn safe(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == ' ' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    safe.trim().to_owned()
}

/// How long a picture no screen needs is kept. One named with a display's
/// random word never fits another display. Any other fits the next display
/// of its number and size, and macOS may keep one more bitmap once it is
/// drawn again, so it goes only after a month without use.
const KEEP_RANDOM: Duration = Duration::from_hours(7 * 24);
const KEEP: Duration = Duration::from_hours(30 * 24);

/// A picture Agent Screen drew, as its file name tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Drawn<'a> {
    name: &'a str,
    pub width: u32,
    pub height: u32,
}

impl<'a> Drawn<'a> {
    /// The picture `file` names, if `file_name` made that name for a display
    /// Agent Screen made, in any instance: "Agent Screen", the instance if
    /// any, the number, and the random word if any.
    pub fn parse(file: &'a str) -> Option<Self> {
        let (rest, lang) = file.strip_suffix(" v1.png")?.rsplit_once(' ')?;
        let (name, size) = rest.rsplit_once(' ')?;
        let (width, height) = size.split_once('x')?;
        let (width, height) = (width.parse().ok()?, height.parse().ok()?);
        let mut words = label(name).strip_prefix("Agent Screen ")?.split(' ');
        let number = words.next_back()?;
        let instance = words.next();
        let ours = matches!(lang, "en" | "zh")
            && width > 0
            && height > 0
            && number
                .parse::<u32>()
                .is_ok_and(|n| n > 0 && n.to_string() == number)
            && instance.is_none_or(|i| {
                !i.is_empty() && i.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            && words.next().is_none()
            && !name[label(name).len()..].contains(|c: char| c.is_ascii_lowercase())
            && file_name(name, width, height, lang) == file;
        ours.then_some(Self {
            name,
            width,
            height,
        })
    }

    /// Whether the screen called `screen`, `size` pixels large, may be about
    /// to show this picture: versions before `label` drew the whole name.
    pub fn fits(&self, screen: &str, size: (u32, u32)) -> bool {
        size == (self.width, self.height)
            && (self.name == safe(screen) || self.name == safe(label(screen)))
    }

    /// Whether a picture unused for `unused` may go when no screen needs it.
    pub fn expired(&self, unused: Duration) -> bool {
        let random = label(self.name).len() < self.name.len();
        unused >= if random { KEEP_RANDOM } else { KEEP }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_display_sizes_by_width() {
        let l = layout(1280.0, 1024.0);
        assert!((l.title_size - 1280.0 / 14.0).abs() < 1e-9);
        assert!(l.tagline_size < l.title_size);
        assert!(l.tagline_center < l.title_center);
        assert!(l.tagline_center - l.tagline_size > 0.0);
    }

    #[test]
    fn wide_display_sizes_by_height() {
        let l = layout(2560.0, 1600.0);
        assert!((l.title_size - 1600.0 / 9.0).abs() < 1e-9);
    }

    #[test]
    fn portrait_display_keeps_both_lines_inside() {
        let l = layout(1280.0, 3200.0);
        assert!(l.title_center + l.title_size / 2.0 < 3200.0);
        assert!(l.tagline_center - l.tagline_size / 2.0 > 0.0);
        assert!(l.max_width < 1280.0);
    }

    #[test]
    fn fit_shrinks_only_lines_too_wide() {
        assert_eq!(fit(100.0, 500.0, 800.0), 100.0);
        assert_eq!(fit(100.0, 1600.0, 800.0), 50.0);
        assert_eq!(fit(100.0, 0.0, 800.0), 100.0);
    }

    #[test]
    fn file_names_differ_by_name_size_and_language() {
        let a = file_name("Agent Screen 2", 2560, 1600, "en");
        assert_eq!(a, "Agent Screen 2 2560x1600 en v1.png");
        assert_ne!(a, file_name("Agent Screen 3", 2560, 1600, "en"));
        assert_ne!(a, file_name("Agent Screen 2", 1280, 800, "en"));
        assert_ne!(a, file_name("Agent Screen 2", 2560, 1600, "zh"));
    }

    #[test]
    fn a_label_leaves_out_the_random_word() {
        assert_eq!(label("Agent Screen 1 7C4BE19A"), "Agent Screen 1");
        assert_eq!(label("Agent Screen e2e 12 00000000"), "Agent Screen e2e 12");
        assert_eq!(label("Agent Screen 2"), "Agent Screen 2");
        assert_eq!(label("Agent Screen 1 (2)"), "Agent Screen 1 (2)");
    }

    #[test]
    fn file_names_have_no_path_separators() {
        let n = file_name("../a/b:c", 10, 10, "en");
        assert!(!n.contains('/') && !n.contains(':'));
    }

    const DAY: Duration = Duration::from_hours(24);

    #[test]
    fn pictures_of_every_instance_are_recognized() {
        for name in [
            "Agent Screen 1",
            "Agent Screen 12 109D1397",
            "Agent Screen e2e 1",
            "Agent Screen e2e 1 7C4BE19A",
            "Agent Screen my-test 3 00000000",
        ] {
            for lang in ["en", "zh"] {
                let file = file_name(name, 2560, 1600, lang);
                let drawn = Drawn::parse(&file).unwrap_or_else(|| panic!("{file}"));
                assert_eq!((drawn.width, drawn.height), (2560, 1600));
                assert!(drawn.fits(name, (2560, 1600)), "{file}");
            }
        }
    }

    #[test]
    fn a_name_agent_screen_never_makes_is_not_its_picture() {
        for file in [
            "wallpaper-1735600000000.png",
            "indigo-0123456789abcdef.png",
            "holiday.png",
            "Studio Display 2560x1600 en v1.png",
            "Agent Screen 2560x1600 en v1.png",
            "Agent Screen notes 2560x1600 en v1.png",
            "Agent Screen 0 2560x1600 en v1.png",
            "Agent Screen 01 2560x1600 en v1.png",
            "Agent Screen my own 1 2560x1600 en v1.png",
            "Agent Screen  1 2560x1600 en v1.png",
            "Agent Screen 1 7c4be19a 2560x1600 en v1.png",
            "Agent Screen 1 7C4BE19 2560x1600 en v1.png",
            "Agent Screen 1 _2_ 2560x1600 en v1.png",
            "Agent Screen 1 02560x1600 en v1.png",
            "Agent Screen 1 0x1600 en v1.png",
            "Agent Screen 1 2560x1600 fr v1.png",
            "Agent Screen 1 2560x1600 en v2.png",
            "Agent Screen 1 2560x1600 en v1 copy.png",
            "Agent Screen 1 2560x1600 en v1.PNG",
        ] {
            assert_eq!(Drawn::parse(file), None, "{file}");
        }
    }

    #[test]
    fn a_picture_fits_only_the_screen_it_names() {
        let old = file_name("Agent Screen 1 7C4BE19A", 2560, 1600, "en");
        let old = Drawn::parse(&old).unwrap();
        let size = (2560, 1600);
        assert!(old.fits("Agent Screen 1 7C4BE19A", size));
        assert!(!old.fits("Agent Screen 1 00000000", size));
        let shared = file_name("Agent Screen 1", 2560, 1600, "en");
        let shared = Drawn::parse(&shared).unwrap();
        assert!(shared.fits("Agent Screen 1 7C4BE19A", size));
        assert!(!shared.fits("Agent Screen 1 7C4BE19A", (2560, 1800)));
        assert!(!shared.fits("Agent Screen 2 7C4BE19A", size));
        assert!(!shared.fits("Agent Screen e2e 1 7C4BE19A", size));
    }

    #[test]
    fn a_picture_another_display_can_use_is_kept_longer() {
        let old = file_name("Agent Screen 1 7C4BE19A", 2560, 1600, "en");
        let old = Drawn::parse(&old).unwrap();
        assert!(!old.expired(6 * DAY));
        assert!(old.expired(7 * DAY));
        let shared = file_name("Agent Screen 1", 2560, 1600, "en");
        let shared = Drawn::parse(&shared).unwrap();
        assert!(!shared.expired(29 * DAY));
        assert!(shared.expired(30 * DAY));
    }
}
