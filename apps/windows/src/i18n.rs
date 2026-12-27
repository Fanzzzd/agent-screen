//! Bilingual UI copy for the Windows desktop app (`en` / `zh-Hans`).
//!
//! Mirrors `apps/macos/src/i18n.rs`: every UI string carries both English and
//! Simplified Chinese forms at the call site via `t("English", "中文")` or
//! `tf!(...)`. Agent wire responses and logs remain English only.

use std::sync::atomic::{AtomicU8, Ordering};

pub(crate) use agent_screen_model::i18n::{Lang, choose, parse};

static LANG: AtomicU8 = AtomicU8::new(0);

/// Resolve the active UI language (`AGENTSCREEN_LANG` overrides OS locale).
pub(crate) fn lang() -> Lang {
    if let Some(lang) = Lang::from_bits(LANG.load(Ordering::Relaxed)) {
        return lang;
    }
    let first = std::env::var("AGENTSCREEN_LANG")
        .ok()
        .as_deref()
        .and_then(parse)
        .unwrap_or_else(|| choose(&preferred_languages()));
    LANG.compare_exchange(0, first.bits(), Ordering::Relaxed, Ordering::Relaxed)
        .ok();
    Lang::from_bits(LANG.load(Ordering::Relaxed)).unwrap_or(first)
}

#[cfg(test)]
pub(crate) fn set_for_test(lang: Lang) {
    use parking_lot::{Mutex, MutexGuard};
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
            *pin = Some(Pin(PINNED.lock()));
        }
    });
    LANG.store(lang.bits(), Ordering::Relaxed);
}

#[cfg(windows)]
fn preferred_languages() -> Vec<String> {
    let ui_langs = preferred_ui_languages();
    if !ui_langs.is_empty() {
        return ui_langs;
    }
    if let Some(locale) = default_locale_name() {
        return vec![locale];
    }
    env_languages()
}

#[cfg(windows)]
fn preferred_ui_languages() -> Vec<String> {
    use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
    let mut num_langs: u32 = 0;
    let mut buf_len: u32 = 0;
    // SAFETY: Querying required UTF-16 buffer length with a null output buffer.
    let ok = unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &raw mut num_langs,
            std::ptr::null_mut(),
            &raw mut buf_len,
        )
    };
    if ok == 0 || buf_len == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u16; buf_len as usize];
    // SAFETY: `buf` has space for `buf_len` UTF-16 code units as returned above.
    let ok = unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &raw mut num_langs,
            buf.as_mut_ptr(),
            &raw mut buf_len,
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    let valid_len = (buf_len as usize).min(buf.len());
    parse_multi_sz_utf16(&buf[..valid_len])
}

#[cfg(windows)]
fn default_locale_name() -> Option<String> {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    // LOCALE_NAME_MAX_LENGTH is 85 UTF-16 code units including NUL.
    let mut buf = [0u16; 85];
    // SAFETY: `buf` is valid writable memory for `buf.len()` UTF-16 units.
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), 85) };
    if len > 1 {
        let end = usize::try_from(len - 1).unwrap_or(0).min(buf.len());
        let name = String::from_utf16_lossy(&buf[..end]);
        if !name.is_empty() {
            return Some(name);
        }
    }
    None
}

#[cfg(any(windows, test))]
fn parse_multi_sz_utf16(buf: &[u16]) -> Vec<String> {
    buf.split(|&unit| unit == 0)
        .filter(|slice| !slice.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

#[cfg(not(windows))]
fn preferred_languages() -> Vec<String> {
    env_languages()
}

fn env_languages() -> Vec<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .filter(|val| !val.trim().is_empty())
        .collect()
}

/// Select the localized form of a fixed UI string.
pub(crate) fn t(en: &'static str, zh: &'static str) -> &'static str {
    lang().t(en, zh)
}

/// Format a localized UI string with identical arguments in both forms.
#[macro_export]
macro_rules! tf {
    ($en:literal, $zh:literal $(, $($arg:tt)*)?) => {
        match $crate::i18n::lang() {
            $crate::i18n::Lang::En => format!($en $(, $($arg)*)?),
            $crate::i18n::Lang::ZhHans => format!($zh $(, $($arg)*)?),
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bilingual_copy_switches_with_locale() {
        set_for_test(Lang::En);
        assert_eq!(t("Peek", "预览"), "Peek");
        assert_eq!(tf!("Display {}", "显示器 {}", 2), "Display 2");

        set_for_test(Lang::ZhHans);
        assert_eq!(t("Peek", "预览"), "预览");
        assert_eq!(tf!("Display {}", "显示器 {}", 2), "显示器 2");
    }

    #[test]
    fn multi_sz_utf16_parses_preferred_ui_language_lists() {
        let mut raw: Vec<u16> = "zh-Hans-CN".encode_utf16().collect();
        raw.push(0);
        raw.extend("en-US".encode_utf16());
        raw.push(0);
        raw.push(0);
        let parsed = parse_multi_sz_utf16(&raw);
        assert_eq!(parsed, vec!["zh-Hans-CN", "en-US"]);
        assert_eq!(choose(&parsed), Lang::ZhHans);
    }
}
