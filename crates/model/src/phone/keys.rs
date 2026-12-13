//! Logical hardware and navigation keys shared by Android and iOS phones.

/// Unified logical hardware/navigation keys across Android and iOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PhoneKey {
    Home,
    Back,
    Recents,
    Power,
    Lock,
    Unlock,
    Mute,
    VolumeUp,
    VolumeDown,
    Enter,
    Backspace,
    Tab,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Menu,
    Wake,
    Sleep,
}

impl PhoneKey {
    pub const ALL: [Self; 20] = [
        Self::Home,
        Self::Back,
        Self::Recents,
        Self::Power,
        Self::Lock,
        Self::Unlock,
        Self::Mute,
        Self::VolumeUp,
        Self::VolumeDown,
        Self::Enter,
        Self::Backspace,
        Self::Tab,
        Self::Escape,
        Self::Up,
        Self::Down,
        Self::Left,
        Self::Right,
        Self::Menu,
        Self::Wake,
        Self::Sleep,
    ];

    pub const fn index(self) -> u8 {
        match self {
            Self::Home => 0,
            Self::Back => 1,
            Self::Recents => 2,
            Self::Power => 3,
            Self::Lock => 4,
            Self::Unlock => 5,
            Self::Mute => 6,
            Self::VolumeUp => 7,
            Self::VolumeDown => 8,
            Self::Enter => 9,
            Self::Backspace => 10,
            Self::Tab => 11,
            Self::Escape => 12,
            Self::Up => 13,
            Self::Down => 14,
            Self::Left => 15,
            Self::Right => 16,
            Self::Menu => 17,
            Self::Wake => 18,
            Self::Sleep => 19,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "home" => Some(Self::Home),
            "back" => Some(Self::Back),
            "recents" | "app_switcher" | "appswitcher" | "overview" => Some(Self::Recents),
            "power" => Some(Self::Power),
            "lock" => Some(Self::Lock),
            "unlock" => Some(Self::Unlock),
            "mute" | "silent" | "ringer" | "action" => Some(Self::Mute),
            "volume_up" | "volumeup" | "vol_up" => Some(Self::VolumeUp),
            "volume_down" | "volumedown" | "vol_down" => Some(Self::VolumeDown),
            "enter" | "return" => Some(Self::Enter),
            "backspace" | "delete" => Some(Self::Backspace),
            "tab" => Some(Self::Tab),
            "escape" | "esc" => Some(Self::Escape),
            "up" | "arrow_up" => Some(Self::Up),
            "down" | "arrow_down" => Some(Self::Down),
            "left" | "arrow_left" => Some(Self::Left),
            "right" | "arrow_right" => Some(Self::Right),
            "menu" => Some(Self::Menu),
            "wake" | "wakeup" => Some(Self::Wake),
            "sleep" => Some(Self::Sleep),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Back => "back",
            Self::Recents => "recents",
            Self::Power => "power",
            Self::Lock => "lock",
            Self::Unlock => "unlock",
            Self::Mute => "mute",
            Self::VolumeUp => "volume_up",
            Self::VolumeDown => "volume_down",
            Self::Enter => "enter",
            Self::Backspace => "backspace",
            Self::Tab => "tab",
            Self::Escape => "escape",
            Self::Up => "up",
            Self::Down => "down",
            Self::Left => "left",
            Self::Right => "right",
            Self::Menu => "menu",
            Self::Wake => "wake",
            Self::Sleep => "sleep",
        }
    }

    /// Standard Android `KeyEvent` integer keycode (single source of truth in
    /// [`crate::phone_caps::android_keycode`]).
    pub fn android_keycode(self) -> Option<u32> {
        crate::phone_caps::android_keycode(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone::PhoneRoute;

    #[test]
    fn side_keys_are_only_those_the_phone_can_press() {
        use crate::phone_caps::{base_caps, side_keys};
        let keys = |r| {
            side_keys(base_caps(r).keys)
                .into_iter()
                .map(|(k, _)| k)
                .collect::<Vec<_>>()
        };
        assert!(keys(PhoneRoute::IphoneMirroring).is_empty());
        assert_eq!(
            keys(PhoneRoute::Adb),
            [
                PhoneKey::Mute,
                PhoneKey::VolumeUp,
                PhoneKey::VolumeDown,
                PhoneKey::Power
            ]
        );
        assert_eq!(
            keys(PhoneRoute::IosWda),
            [PhoneKey::VolumeUp, PhoneKey::VolumeDown, PhoneKey::Power]
        );
        assert_eq!(
            side_keys(base_caps(PhoneRoute::IosSimulator).keys),
            [(PhoneKey::Power, true)]
        );
    }

    #[test]
    fn key_parsing_and_platform_mappings() {
        use crate::phone_caps::{WdaKey, base_caps, wda_key};
        assert_eq!(PhoneKey::parse("HOME"), Some(PhoneKey::Home));
        assert_eq!(PhoneKey::parse("app_switcher"), Some(PhoneKey::Recents));
        assert_eq!(PhoneKey::parse("mute"), Some(PhoneKey::Mute));
        assert_eq!(PhoneKey::parse("silent"), Some(PhoneKey::Mute));
        assert_eq!(PhoneKey::Home.android_keycode(), Some(3));
        assert_eq!(PhoneKey::Back.android_keycode(), Some(4));
        assert_eq!(PhoneKey::Mute.android_keycode(), Some(164));
        assert_eq!(wda_key(PhoneKey::Home), Some(WdaKey::Button("home")));

        let android = base_caps(PhoneRoute::Adb).keys;
        assert!(android.contains(PhoneKey::Mute));
        assert!(android.contains(PhoneKey::VolumeUp));
        assert!(android.contains(PhoneKey::Power));

        let wda = base_caps(PhoneRoute::IosWda).keys;
        assert!(!wda.contains(PhoneKey::Mute));
        assert!(wda.contains(PhoneKey::VolumeUp));
        assert!(wda.contains(PhoneKey::VolumeDown));
        assert!(wda.contains(PhoneKey::Lock));
        assert!(wda.contains(PhoneKey::Escape));
        assert!(wda.contains(PhoneKey::Tab));
        assert!(wda.contains(PhoneKey::Back));

        let sim = base_caps(PhoneRoute::IosSimulator).keys;
        assert!(!sim.contains(PhoneKey::VolumeUp));
        assert!(sim.contains(PhoneKey::Lock));

        let mirror = base_caps(PhoneRoute::IphoneMirroring).keys;
        assert!(!mirror.contains(PhoneKey::VolumeUp));
        assert!(!mirror.contains(PhoneKey::Lock));
        assert!(mirror.contains(PhoneKey::Home));
    }
}
