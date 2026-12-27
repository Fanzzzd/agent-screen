//! Minimal bilingual copy helper (`English` / `中文`). `AGENTSCREEN_LANG=en|zh`
//! wins, then the Linux locale variables.

use agent_screen_model::i18n::{Lang, choose, parse};
use std::sync::OnceLock;

fn resolve(var: impl Fn(&str) -> Option<String>) -> Lang {
    if let Some(lang) = var("AGENTSCREEN_LANG").as_deref().and_then(parse) {
        return lang;
    }
    for name in ["LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"] {
        if let Some(val) = var(name) {
            let first = val.split(':').next().unwrap_or("").trim().to_owned();
            if !first.is_empty() {
                return choose(&[first]);
            }
        }
    }
    Lang::En
}

fn lang() -> Lang {
    static LANG: OnceLock<Lang> = OnceLock::new();
    *LANG.get_or_init(|| resolve(|name| std::env::var(name).ok()))
}

/// Return `zh` when the language is Chinese, otherwise `en`.
pub(crate) fn t(en: &'static str, zh: &'static str) -> &'static str {
    lang().t(en, zh)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, val)| (*val).to_owned())
        }
    }

    #[test]
    fn agentscreen_lang_overrides_the_locale() {
        assert_eq!(
            resolve(env(&[("AGENTSCREEN_LANG", "zh"), ("LANG", "en_US.UTF-8")])),
            Lang::ZhHans
        );
        assert_eq!(
            resolve(env(&[
                ("AGENTSCREEN_LANG", "en"),
                ("LC_ALL", "zh_CN.UTF-8")
            ])),
            Lang::En
        );
    }

    #[test]
    fn the_locale_decides_without_an_override() {
        assert_eq!(resolve(env(&[("LANG", "zh_CN.UTF-8")])), Lang::ZhHans);
        assert_eq!(
            resolve(env(&[("LANGUAGE", "zh_CN:en"), ("LANG", "en_US.UTF-8")])),
            Lang::ZhHans
        );
        assert_eq!(resolve(env(&[("LC_ALL", ""), ("LANG", "en_US")])), Lang::En);
        assert_eq!(resolve(env(&[("AGENTSCREEN_LANG", "fr")])), Lang::En);
        assert_eq!(resolve(env(&[])), Lang::En);
    }
}
