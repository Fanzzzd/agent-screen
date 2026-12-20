//! Language selection shared by the app and its interactive tests.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En,
    ZhHans,
}

impl Lang {
    /// `en` or `zh`, as `AGENTSCREEN_LANG` and `debugLocale` take them.
    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::ZhHans => "zh",
        }
    }

    pub fn bits(self) -> u8 {
        match self {
            Self::En => 1,
            Self::ZhHans => 2,
        }
    }

    pub fn from_bits(bits: u8) -> Option<Self> {
        match bits {
            1 => Some(Self::En),
            2 => Some(Self::ZhHans),
            _ => None,
        }
    }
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

impl Lang {
    /// Select one of two translations for the same UI string.
    pub const fn t<'a>(self, en: &'a str, zh: &'a str) -> &'a str {
        match self {
            Self::En => en,
            Self::ZhHans => zh,
        }
    }
}
