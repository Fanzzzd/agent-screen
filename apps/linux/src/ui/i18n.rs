//! Minimal bilingual copy helper (`English` / `中文`) honoring Linux locale variables.

use std::sync::OnceLock;

fn is_chinese() -> bool {
    static ZH: OnceLock<bool> = OnceLock::new();
    *ZH.get_or_init(|| {
        for var in ["LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"] {
            if let Ok(val) = std::env::var(var) {
                let first = val.split(':').next().unwrap_or("").trim();
                if !first.is_empty() {
                    return first.to_ascii_lowercase().starts_with("zh");
                }
            }
        }
        false
    })
}

/// Return `zh` when the Linux locale is Chinese, otherwise `en`.
pub(crate) fn t(en: &'static str, zh: &'static str) -> &'static str {
    if is_chinese() { zh } else { en }
}
