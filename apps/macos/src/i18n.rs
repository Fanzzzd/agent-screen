//! The language of the app's own words: Simplified Chinese when the user's
//! most preferred macOS language is Chinese, English otherwise.
//! `AGENTSCREEN_LANG=en|zh` overrides it, and so does `set`, which unit
//! tests and the e2e instance's `debugLocale` call while the app runs.
//!
//! Each string keeps its two forms at the call site:
//! `t("New Display", "新建显示器")`, or with arguments
//! `tf!("Let {agent} Continue", "让 {agent} 继续")`. Words sent to agents
//! and log lines stay English and don't go through here.

use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En,
    ZhHans,
}

impl Lang {
    #[cfg(any(debug_assertions, test))]
    /// `en` or `zh`, as `AGENTSCREEN_LANG` and `debugLocale` take them.
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::ZhHans => "zh",
        }
    }

    fn bits(self) -> u8 {
        match self {
            Lang::En => 1,
            Lang::ZhHans => 2,
        }
    }

    fn from_bits(bits: u8) -> Option<Lang> {
        match bits {
            1 => Some(Lang::En),
            2 => Some(Lang::ZhHans),
            _ => None,
        }
    }
}

/// The one language every string reads: 0 until first use, which reads
/// `AGENTSCREEN_LANG` or the system's languages.
static LANG: AtomicU8 = AtomicU8::new(0);

/// The app's language.
pub fn lang() -> Lang {
    if let Some(lang) = Lang::from_bits(LANG.load(Ordering::Relaxed)) {
        return lang;
    }
    let first = std::env::var("AGENTSCREEN_LANG")
        .ok()
        .as_deref()
        .and_then(parse)
        .unwrap_or_else(|| choose(&preferred_languages()));
    // Another thread may have set it meanwhile: its choice stands.
    let _ = LANG.compare_exchange(0, first.bits(), Ordering::Relaxed, Ordering::Relaxed);
    Lang::from_bits(LANG.load(Ordering::Relaxed)).unwrap_or(first)
}

#[cfg(any(debug_assertions, test))]
/// Switch the language from here on; whether it changed. Text already
/// drawn keeps its words until it draws again, and windows keep their
/// titles: `debugLocale` closes them first.
pub fn set(lang: Lang) -> bool {
    LANG.swap(lang.bits(), Ordering::Relaxed) != lang.bits()
}

/// Tests pin the language. The tests that pin one run one at a time:
/// the first pin on a test's thread waits for the last test that pinned
/// to end, and the language goes back to the default when this one ends.
#[cfg(test)]
pub fn set_for_test(lang: Lang) {
    use std::sync::{Mutex, MutexGuard};
    static PINNED: Mutex<()> = Mutex::new(());
    struct Pin(
        #[expect(
            dead_code,
            reason = "field holds the MutexGuard solely for its Drop unlock"
        )]
        MutexGuard<'static, ()>,
    );
    impl Drop for Pin {
        fn drop(&mut self) {
            LANG.store(0, Ordering::Relaxed);
        }
    }
    thread_local! {
        static PIN: std::cell::RefCell<Option<Pin>> = const { std::cell::RefCell::new(None) };
    }
    PIN.with(|pin| {
        let mut pin = pin.borrow_mut();
        if pin.is_none() {
            *pin = Some(Pin(PINNED.lock().unwrap_or_else(|e| e.into_inner())));
        }
    });
    set(lang);
}

/// `AGENTSCREEN_LANG` and `debugLocale`: `en` or `zh`.
pub fn parse(value: &str) -> Option<Lang> {
    match value.trim().to_ascii_lowercase().as_str() {
        "en" => Some(Lang::En),
        "zh" | "zh-hans" => Some(Lang::ZhHans),
        _ => None,
    }
}

/// The language for a preferred-languages list, most preferred first:
/// Chinese if that is the first entry, English otherwise.
pub fn choose<S: AsRef<str>>(preferred: &[S]) -> Lang {
    match preferred.first() {
        Some(first) if first.as_ref().to_ascii_lowercase().starts_with("zh") => Lang::ZhHans,
        _ => Lang::En,
    }
}

#[cfg(target_os = "macos")]
fn preferred_languages() -> Vec<String> {
    objc2_foundation::NSLocale::preferredLanguages()
        .iter()
        .map(|l| l.to_string())
        .collect()
}

#[cfg(not(target_os = "macos"))]
fn preferred_languages() -> Vec<String> {
    Vec::new()
}

/// One of the two forms of a fixed string.
pub fn t(en: &'static str, zh: &'static str) -> &'static str {
    match lang() {
        Lang::En => en,
        Lang::ZhHans => zh,
    }
}

/// `format!` in the app's language. Both forms take the same arguments:
/// `tf!("{n} windows", "{n} 个窗口")` captures `n` from scope, and
/// `tf!("{} needs help", "{} 需要帮助", name)` passes it.
macro_rules! tf {
    ($en:literal, $zh:literal $(, $($arg:tt)*)?) => {
        match $crate::i18n::lang() {
            $crate::i18n::Lang::En => format!($en $(, $($arg)*)?),
            $crate::i18n::Lang::ZhHans => format!($zh $(, $($arg)*)?),
        }
    };
}

/// A local calendar day, given in seconds since 1970: "Nov 18" or
/// "11月18日".
pub fn day(seconds: f64) -> String {
    let seconds = seconds as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&seconds, &mut tm) };
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = tm.tm_mon.clamp(0, 11) as usize;
    match lang() {
        Lang::En => format!("{} {}", MONTHS[month], tm.tm_mday),
        Lang::ZhHans => format!("{}月{}日", month + 1, tm.tm_mday),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_preferred_language_decides() {
        assert_eq!(choose(&["zh-Hans-CN", "en-US"]), Lang::ZhHans);
        assert_eq!(choose(&["zh-Hant-TW"]), Lang::ZhHans);
        assert_eq!(choose(&["en-US", "zh-Hans-CN"]), Lang::En);
        assert_eq!(choose(&["ja-JP", "zh-Hans"]), Lang::En);
        assert_eq!(choose::<&str>(&[]), Lang::En);
    }

    #[test]
    fn the_override_takes_en_or_zh() {
        assert_eq!(parse("en"), Some(Lang::En));
        assert_eq!(parse("ZH"), Some(Lang::ZhHans));
        assert_eq!(parse("fr"), None);
        assert_eq!(parse(Lang::ZhHans.code()), Some(Lang::ZhHans));
    }

    #[test]
    fn set_switches_every_string_and_says_whether_it_changed() {
        set_for_test(Lang::En);
        assert!(!set(Lang::En));
        assert!(set(Lang::ZhHans));
        assert_eq!(lang(), Lang::ZhHans);
        assert_eq!(t("Take Over", "接手操作"), "接手操作");
        assert!(set(Lang::En));
        assert_eq!(t("Take Over", "接手操作"), "Take Over");
    }

    #[test]
    fn strings_follow_the_language() {
        set_for_test(Lang::En);
        let agent = "Codex";
        assert_eq!(t("Take Over", "接手操作"), "Take Over");
        assert_eq!(
            tf!("Let {agent} Continue", "让 {agent} 继续"),
            "Let Codex Continue"
        );
        set_for_test(Lang::ZhHans);
        assert_eq!(
            tf!("Let {agent} Continue", "让 {agent} 继续"),
            "让 Codex 继续"
        );
    }
}
