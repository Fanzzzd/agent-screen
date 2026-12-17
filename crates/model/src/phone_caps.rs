//! Per-route phone capabilities and key maps computed from one source of truth
//! per backend so validation, Viewer controls, and backend execution never
//! drift apart. Nothing here touches the OS.

use crate::phone::{PhoneKey, PhonePlatform, PhoneRoute};
#[cfg(not(test))]
use crate::prelude::*;

/// Bitset of supported [`PhoneKey`]s for a phone route or live connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct KeySet(u32);

impl KeySet {
    pub const EMPTY: Self = Self(0);

    pub const ALL: Self = {
        let mut bits = 0u32;
        let mut i = 0;
        while i < PhoneKey::ALL.len() {
            bits |= 1u32 << (PhoneKey::ALL[i].index() as u32);
            i += 1;
        }
        Self(bits)
    };

    const fn bit(key: PhoneKey) -> u32 {
        1u32 << (key.index() as u32)
    }

    pub const fn contains(self, key: PhoneKey) -> bool {
        (self.0 & Self::bit(key)) != 0
    }

    #[must_use]
    pub const fn with(self, key: PhoneKey) -> Self {
        Self(self.0 | Self::bit(key))
    }

    pub fn insert(&mut self, key: PhoneKey) {
        self.0 |= Self::bit(key);
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Build a [`KeySet`] directly from a backend's key-mapping function so
    /// capabilities and execution cannot drift apart.
    pub fn from_map<T>(map: impl Fn(PhoneKey) -> Option<T>) -> Self {
        let mut set = Self::EMPTY;
        for key in PhoneKey::ALL {
            if map(key).is_some() {
                set.insert(key);
            }
        }
        set
    }

    /// Iterate over every supported [`PhoneKey`] in canonical order.
    pub fn iter(self) -> impl Iterator<Item = PhoneKey> {
        PhoneKey::ALL
            .into_iter()
            .filter(move |key| self.contains(*key))
    }

    /// Canonical names of every supported key, for actionable error messages.
    pub fn names(self) -> Vec<&'static str> {
        self.iter().map(PhoneKey::as_str).collect()
    }
}

/// How Viewer mouse presses and drags reach a phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerMode {
    /// Stream pointer down/drag/up events in real time.
    Live,
    /// Classify press..release locally into a discrete tap, long press, or
    /// swipe whose duration is clamped to `swipe_ms = (min_ms, max_ms)`.
    Gesture { swipe_ms: (u32, u32) },
}

/// How Viewer scroll-wheel and trackpad events reach a phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelMode {
    /// Stream wheel/trackpad events to the backend in real time.
    Live,
    /// Coalesce wheel ticks into discrete touch swipes.
    Swipe,
}

/// Capabilities of a connected phone connection, computed from one source of
/// truth per route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhoneCaps {
    pub keys: KeySet,
    pub pointer: PointerMode,
    pub wheel: WheelMode,
    pub element_tree: bool,
    pub unlock_hint: bool,
    /// The route connects inside `capture()` rather than before it, so an
    /// unavailable phone still takes `use_display` and display operations
    /// and the capture reports what the user must do.
    pub prepares_on_capture: bool,
}

/// `WebDriverAgent` key execution target for `IosWda` and `IosWdaEndpoint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WdaKey {
    Button(&'static str),
    Lock,
    Unlock,
    ToggleLock,
    Keys(&'static str),
    EdgeBack,
}

/// `CoreDevice` HID key execution target for `IosCoreDevice` (iOS 27+).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CdKey {
    Button { page: u16, usage: u16 },
    Keyboard(u8),
    EdgeBack,
    DoubleHome,
}

/// macOS iPhone Mirroring key execution target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MirrorKey {
    /// View menu shortcut (`⌘1` Home, `⌘2` App Switcher, `⌘3` Spotlight),
    /// with fallback virtual keycode under Command.
    MenuShortcut {
        shortcut: &'static str,
        keycode: u16,
    },
    /// Plain macOS virtual keycode with no modifiers.
    KeyCode(u16),
    /// Left-edge swipe using [`ios_edge_back_path`].
    EdgeBack,
}

/// Xcode iOS Simulator key execution target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimKey {
    /// macOS virtual keycode with optional Command and Shift modifiers.
    Chord {
        keycode: u16,
        command: bool,
        shift: bool,
    },
    /// Left-edge swipe using [`ios_edge_back_path`].
    EdgeBack,
}

/// Standard Android `KeyEvent` integer keycode.
pub fn android_keycode(key: PhoneKey) -> Option<u32> {
    Some(match key {
        PhoneKey::Home => 3,
        PhoneKey::Back => 4,
        PhoneKey::Up => 19,
        PhoneKey::Down => 20,
        PhoneKey::Left => 21,
        PhoneKey::Right => 22,
        PhoneKey::VolumeUp => 24,
        PhoneKey::VolumeDown => 25,
        PhoneKey::Power | PhoneKey::Lock => 26,
        PhoneKey::Tab => 61,
        PhoneKey::Enter => 66,
        PhoneKey::Backspace => 67,
        PhoneKey::Menu => 82,
        PhoneKey::Escape => 111,
        PhoneKey::Mute => 164,
        PhoneKey::Recents => 187,
        PhoneKey::Sleep => 223,
        PhoneKey::Wake | PhoneKey::Unlock => 224,
    })
}

/// `WebDriverAgent` key mapping (`IosWda` and `IosWdaEndpoint`).
pub fn wda_key(key: PhoneKey) -> Option<WdaKey> {
    match key {
        PhoneKey::Home => Some(WdaKey::Button("home")),
        PhoneKey::VolumeUp => Some(WdaKey::Button("volumeUp")),
        PhoneKey::VolumeDown => Some(WdaKey::Button("volumeDown")),
        PhoneKey::Lock | PhoneKey::Power => Some(WdaKey::ToggleLock),
        PhoneKey::Sleep => Some(WdaKey::Lock),
        PhoneKey::Unlock | PhoneKey::Wake => Some(WdaKey::Unlock),
        PhoneKey::Enter => Some(WdaKey::Keys("\n")),
        PhoneKey::Backspace => Some(WdaKey::Keys("\u{0008}")),
        PhoneKey::Escape => Some(WdaKey::Keys("\u{001b}")),
        PhoneKey::Tab => Some(WdaKey::Keys("\t")),
        PhoneKey::Back => Some(WdaKey::EdgeBack),
        PhoneKey::Recents
        | PhoneKey::Mute
        | PhoneKey::Up
        | PhoneKey::Down
        | PhoneKey::Left
        | PhoneKey::Right
        | PhoneKey::Menu => None,
    }
}

/// `CoreDevice` HID key mapping (`IosCoreDevice`, iOS 27+), containing only
/// hardware-verified Consumer page (`0x0C`), USB HID Keyboard page (`0x07`),
/// and edge-back swipe mappings.
pub fn coredevice_key(key: PhoneKey) -> Option<CdKey> {
    const CONSUMER_PAGE: u16 = 0x0C;
    match key {
        PhoneKey::Home => Some(CdKey::Button {
            page: CONSUMER_PAGE,
            usage: 0x40,
        }),
        PhoneKey::Power | PhoneKey::Lock => Some(CdKey::Button {
            page: CONSUMER_PAGE,
            usage: 0x30,
        }),
        PhoneKey::VolumeUp => Some(CdKey::Button {
            page: CONSUMER_PAGE,
            usage: 0xE9,
        }),
        PhoneKey::VolumeDown => Some(CdKey::Button {
            page: CONSUMER_PAGE,
            usage: 0xEA,
        }),
        PhoneKey::Mute => Some(CdKey::Button {
            page: CONSUMER_PAGE,
            usage: 0xE2,
        }),
        PhoneKey::Enter => Some(CdKey::Keyboard(0x28)),
        PhoneKey::Escape => Some(CdKey::Keyboard(0x29)),
        PhoneKey::Backspace => Some(CdKey::Keyboard(0x2A)),
        PhoneKey::Tab => Some(CdKey::Keyboard(0x2B)),
        PhoneKey::Right => Some(CdKey::Keyboard(0x4F)),
        PhoneKey::Left => Some(CdKey::Keyboard(0x50)),
        PhoneKey::Down => Some(CdKey::Keyboard(0x51)),
        PhoneKey::Up => Some(CdKey::Keyboard(0x52)),
        PhoneKey::Back => Some(CdKey::EdgeBack),
        PhoneKey::Recents
        | PhoneKey::Unlock
        | PhoneKey::Menu
        | PhoneKey::Wake
        | PhoneKey::Sleep => None,
    }
}

/// macOS iPhone Mirroring key mapping.
pub fn mirroring_key(key: PhoneKey) -> Option<MirrorKey> {
    match key {
        PhoneKey::Home => Some(MirrorKey::MenuShortcut {
            shortcut: "1",
            keycode: 18,
        }),
        PhoneKey::Recents => Some(MirrorKey::MenuShortcut {
            shortcut: "2",
            keycode: 19,
        }),
        PhoneKey::Menu => Some(MirrorKey::MenuShortcut {
            shortcut: "3",
            keycode: 20,
        }),
        PhoneKey::Enter => Some(MirrorKey::KeyCode(36)),
        PhoneKey::Backspace => Some(MirrorKey::KeyCode(51)),
        PhoneKey::Tab => Some(MirrorKey::KeyCode(48)),
        PhoneKey::Escape => Some(MirrorKey::KeyCode(53)),
        PhoneKey::Up => Some(MirrorKey::KeyCode(126)),
        PhoneKey::Down => Some(MirrorKey::KeyCode(125)),
        PhoneKey::Left => Some(MirrorKey::KeyCode(123)),
        PhoneKey::Right => Some(MirrorKey::KeyCode(124)),
        PhoneKey::Back => Some(MirrorKey::EdgeBack),
        PhoneKey::Power
        | PhoneKey::Lock
        | PhoneKey::Unlock
        | PhoneKey::Mute
        | PhoneKey::VolumeUp
        | PhoneKey::VolumeDown
        | PhoneKey::Wake
        | PhoneKey::Sleep => None,
    }
}

/// Xcode iOS Simulator key mapping.
pub fn simulator_key(key: PhoneKey) -> Option<SimKey> {
    match key {
        // ⇧⌘H: Home in Simulator.app
        PhoneKey::Home => Some(SimKey::Chord {
            keycode: 4,
            command: true,
            shift: true,
        }),
        // ⌘L: Lock Screen in Simulator.app
        PhoneKey::Lock | PhoneKey::Power => Some(SimKey::Chord {
            keycode: 37,
            command: true,
            shift: false,
        }),
        PhoneKey::Enter => Some(SimKey::Chord {
            keycode: 36,
            command: false,
            shift: false,
        }),
        PhoneKey::Backspace => Some(SimKey::Chord {
            keycode: 51,
            command: false,
            shift: false,
        }),
        PhoneKey::Escape => Some(SimKey::Chord {
            keycode: 53,
            command: false,
            shift: false,
        }),
        PhoneKey::Back => Some(SimKey::EdgeBack),
        PhoneKey::Recents
        | PhoneKey::Unlock
        | PhoneKey::Mute
        | PhoneKey::VolumeUp
        | PhoneKey::VolumeDown
        | PhoneKey::Tab
        | PhoneKey::Up
        | PhoneKey::Down
        | PhoneKey::Left
        | PhoneKey::Right
        | PhoneKey::Menu
        | PhoneKey::Wake
        | PhoneKey::Sleep => None,
    }
}

/// Static baseline capabilities for `route`. Drivers may refine dynamic fields
/// (for example Android upgrading to [`PointerMode::Live`] + [`WheelMode::Live`]
/// while scrcpy is active).
pub fn base_caps(route: PhoneRoute) -> PhoneCaps {
    match route {
        PhoneRoute::Adb | PhoneRoute::AdbEndpoint => PhoneCaps {
            keys: KeySet::from_map(android_keycode),
            pointer: PointerMode::Gesture {
                swipe_ms: (80, 2000),
            },
            wheel: WheelMode::Swipe,
            element_tree: true,
            unlock_hint: false,
            prepares_on_capture: false,
        },
        PhoneRoute::IosCoreDevice => PhoneCaps {
            keys: KeySet::from_map(coredevice_key),
            pointer: PointerMode::Live,
            wheel: WheelMode::Live,
            element_tree: false,
            unlock_hint: true,
            prepares_on_capture: true,
        },
        PhoneRoute::IosWda | PhoneRoute::IosWdaEndpoint => PhoneCaps {
            keys: KeySet::from_map(wda_key),
            pointer: PointerMode::Gesture {
                swipe_ms: (60, 150),
            },
            wheel: WheelMode::Swipe,
            element_tree: true,
            unlock_hint: true,
            prepares_on_capture: false,
        },
        PhoneRoute::IosUsbPending => PhoneCaps {
            keys: KeySet::EMPTY,
            pointer: PointerMode::Gesture {
                swipe_ms: (60, 150),
            },
            wheel: WheelMode::Swipe,
            element_tree: false,
            unlock_hint: true,
            prepares_on_capture: false,
        },
        PhoneRoute::IphoneMirroring => PhoneCaps {
            keys: KeySet::from_map(mirroring_key),
            pointer: PointerMode::Live,
            wheel: WheelMode::Live,
            element_tree: false,
            unlock_hint: false,
            prepares_on_capture: false,
        },
        PhoneRoute::IosSimulator => PhoneCaps {
            keys: KeySet::from_map(simulator_key),
            pointer: PointerMode::Live,
            wheel: WheelMode::Live,
            element_tree: false,
            unlock_hint: false,
            prepares_on_capture: false,
        },
        PhoneRoute::Synthetic => PhoneCaps {
            keys: KeySet::ALL,
            pointer: PointerMode::Gesture {
                swipe_ms: (80, 2000),
            },
            wheel: WheelMode::Swipe,
            element_tree: true,
            unlock_hint: false,
            prepares_on_capture: false,
        },
    }
}

/// Side keys the Viewer draws beside a portrait phone card, paired with
/// `right = true` for the right edge (Power / Lock) and `false` for the left
/// edge (Mute, Volume Up, Volume Down). Only keys present in `keys` appear.
pub fn side_keys(keys: KeySet) -> Vec<(PhoneKey, bool)> {
    let mut out = Vec::with_capacity(4);
    for (key, right) in [
        (PhoneKey::Mute, false),
        (PhoneKey::VolumeUp, false),
        (PhoneKey::VolumeDown, false),
    ] {
        if keys.contains(key) {
            out.push((key, right));
        }
    }
    if keys.contains(PhoneKey::Power) {
        out.push((PhoneKey::Power, true));
    } else if keys.contains(PhoneKey::Lock) {
        out.push((PhoneKey::Lock, true));
    }
    out
}

/// Bottom dock navigation keys the Viewer draws for a phone, filtered by the
/// connection's supported [`KeySet`].
pub fn dock_keys(keys: KeySet, platform: PhonePlatform) -> Vec<PhoneKey> {
    let candidates: &[PhoneKey] = match platform {
        PhonePlatform::Android => &[PhoneKey::Back, PhoneKey::Home, PhoneKey::Recents],
        PhonePlatform::IphoneMirroring => &[PhoneKey::Home, PhoneKey::Recents, PhoneKey::Menu],
        PhonePlatform::IosUsb | PhonePlatform::IosSimulator => &[PhoneKey::Home],
    };
    candidates
        .iter()
        .copied()
        .filter(|key| keys.contains(*key))
        .collect()
}

/// Standard iOS left-edge back swipe path `((start_x, start_y), (end_x, end_y))`
/// in screenshot pixels, shared by WDA, `CoreDevice`, iPhone Mirroring, and iOS
/// Simulator.
pub fn ios_edge_back_path(size: (u32, u32)) -> ((f64, f64), (f64, f64)) {
    let w = f64::from(size.0.max(1));
    let h = f64::from(size.1.max(1));
    let start_x = 6.0_f64.min(w * 0.1);
    let end_x = (w * 0.72).max(start_x);
    let y = h * 0.5;
    ((start_x, y), (end_x, y))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route_map_has_key(route: PhoneRoute, key: PhoneKey) -> bool {
        match route {
            PhoneRoute::Adb | PhoneRoute::AdbEndpoint => android_keycode(key).is_some(),
            PhoneRoute::IosCoreDevice => coredevice_key(key).is_some(),
            PhoneRoute::IosWda | PhoneRoute::IosWdaEndpoint => wda_key(key).is_some(),
            PhoneRoute::IosUsbPending => false,
            PhoneRoute::IphoneMirroring => mirroring_key(key).is_some(),
            PhoneRoute::IosSimulator => simulator_key(key).is_some(),
            PhoneRoute::Synthetic => true,
        }
    }

    #[test]
    fn caps_keys_matches_backend_key_map_for_every_route_and_key() {
        for route in PhoneRoute::ALL {
            let caps = base_caps(route);
            for key in PhoneKey::ALL {
                assert_eq!(
                    caps.keys.contains(key),
                    route_map_has_key(route, key),
                    "key capability drift for route={route:?}, key={key:?}"
                );
            }
        }
    }

    #[test]
    fn wda_key_table_fixes_escape_tab_back_drift() {
        assert_eq!(wda_key(PhoneKey::Home), Some(WdaKey::Button("home")));
        assert_eq!(
            wda_key(PhoneKey::VolumeUp),
            Some(WdaKey::Button("volumeUp"))
        );
        assert_eq!(
            wda_key(PhoneKey::VolumeDown),
            Some(WdaKey::Button("volumeDown"))
        );
        assert_eq!(wda_key(PhoneKey::Lock), Some(WdaKey::ToggleLock));
        assert_eq!(wda_key(PhoneKey::Power), Some(WdaKey::ToggleLock));
        assert_eq!(wda_key(PhoneKey::Sleep), Some(WdaKey::Lock));
        assert_eq!(wda_key(PhoneKey::Unlock), Some(WdaKey::Unlock));
        assert_eq!(wda_key(PhoneKey::Wake), Some(WdaKey::Unlock));
        assert_eq!(wda_key(PhoneKey::Enter), Some(WdaKey::Keys("\n")));
        assert_eq!(wda_key(PhoneKey::Backspace), Some(WdaKey::Keys("\u{0008}")));
        assert_eq!(wda_key(PhoneKey::Escape), Some(WdaKey::Keys("\u{001b}")));
        assert_eq!(wda_key(PhoneKey::Tab), Some(WdaKey::Keys("\t")));
        assert_eq!(wda_key(PhoneKey::Back), Some(WdaKey::EdgeBack));
        assert_eq!(wda_key(PhoneKey::Mute), None);
        assert_eq!(wda_key(PhoneKey::Recents), None);
        assert_eq!(wda_key(PhoneKey::Menu), None);
    }

    #[test]
    fn wda_routes_advertise_escape_tab_back() {
        for route in [PhoneRoute::IosWda, PhoneRoute::IosWdaEndpoint] {
            let caps = base_caps(route);
            assert!(caps.keys.contains(PhoneKey::Escape));
            assert!(caps.keys.contains(PhoneKey::Tab));
            assert!(caps.keys.contains(PhoneKey::Back));
            assert!(!caps.keys.contains(PhoneKey::Mute));
            assert_eq!(
                caps.pointer,
                PointerMode::Gesture {
                    swipe_ms: (60, 150)
                }
            );
            assert_eq!(caps.wheel, WheelMode::Swipe);
            assert!(caps.element_tree);
            assert!(caps.unlock_hint);
        }
    }

    #[test]
    fn coredevice_key_table_pins_phase1_verified_hid_usages() {
        assert_eq!(
            coredevice_key(PhoneKey::Home),
            Some(CdKey::Button {
                page: 0x0C,
                usage: 0x40
            })
        );
        assert_eq!(
            coredevice_key(PhoneKey::Power),
            Some(CdKey::Button {
                page: 0x0C,
                usage: 0x30
            })
        );
        assert_eq!(
            coredevice_key(PhoneKey::Lock),
            Some(CdKey::Button {
                page: 0x0C,
                usage: 0x30
            })
        );
        assert_eq!(
            coredevice_key(PhoneKey::VolumeUp),
            Some(CdKey::Button {
                page: 0x0C,
                usage: 0xE9
            })
        );
        assert_eq!(
            coredevice_key(PhoneKey::VolumeDown),
            Some(CdKey::Button {
                page: 0x0C,
                usage: 0xEA
            })
        );
        assert_eq!(
            coredevice_key(PhoneKey::Mute),
            Some(CdKey::Button {
                page: 0x0C,
                usage: 0xE2
            })
        );
        assert_eq!(coredevice_key(PhoneKey::Enter), Some(CdKey::Keyboard(0x28)));
        assert_eq!(
            coredevice_key(PhoneKey::Escape),
            Some(CdKey::Keyboard(0x29))
        );
        assert_eq!(
            coredevice_key(PhoneKey::Backspace),
            Some(CdKey::Keyboard(0x2A))
        );
        assert_eq!(coredevice_key(PhoneKey::Tab), Some(CdKey::Keyboard(0x2B)));
        assert_eq!(coredevice_key(PhoneKey::Right), Some(CdKey::Keyboard(0x4F)));
        assert_eq!(coredevice_key(PhoneKey::Left), Some(CdKey::Keyboard(0x50)));
        assert_eq!(coredevice_key(PhoneKey::Down), Some(CdKey::Keyboard(0x51)));
        assert_eq!(coredevice_key(PhoneKey::Up), Some(CdKey::Keyboard(0x52)));
        assert_eq!(coredevice_key(PhoneKey::Back), Some(CdKey::EdgeBack));
        assert_eq!(coredevice_key(PhoneKey::Recents), None);
        assert_eq!(coredevice_key(PhoneKey::Menu), None);

        let caps = base_caps(PhoneRoute::IosCoreDevice);
        assert_eq!(caps.pointer, PointerMode::Live);
        assert_eq!(caps.wheel, WheelMode::Live);
        assert!(!caps.element_tree);
        assert!(caps.unlock_hint);
    }

    #[test]
    fn android_mirroring_and_simulator_key_tables_are_pinned() {
        assert_eq!(android_keycode(PhoneKey::Home), Some(3));
        assert_eq!(android_keycode(PhoneKey::Back), Some(4));
        assert_eq!(android_keycode(PhoneKey::Mute), Some(164));
        assert_eq!(android_keycode(PhoneKey::Recents), Some(187));
        assert!(PhoneKey::ALL.iter().all(|k| android_keycode(*k).is_some()));

        assert_eq!(
            mirroring_key(PhoneKey::Home),
            Some(MirrorKey::MenuShortcut {
                shortcut: "1",
                keycode: 18
            })
        );
        assert_eq!(
            mirroring_key(PhoneKey::Recents),
            Some(MirrorKey::MenuShortcut {
                shortcut: "2",
                keycode: 19
            })
        );
        assert_eq!(
            mirroring_key(PhoneKey::Menu),
            Some(MirrorKey::MenuShortcut {
                shortcut: "3",
                keycode: 20
            })
        );
        assert_eq!(mirroring_key(PhoneKey::Back), Some(MirrorKey::EdgeBack));
        assert_eq!(mirroring_key(PhoneKey::VolumeUp), None);
        assert_eq!(mirroring_key(PhoneKey::Power), None);

        assert_eq!(
            simulator_key(PhoneKey::Home),
            Some(SimKey::Chord {
                keycode: 4,
                command: true,
                shift: true
            })
        );
        assert_eq!(
            simulator_key(PhoneKey::Lock),
            Some(SimKey::Chord {
                keycode: 37,
                command: true,
                shift: false
            })
        );
        assert_eq!(simulator_key(PhoneKey::Back), Some(SimKey::EdgeBack));
        assert_eq!(simulator_key(PhoneKey::VolumeUp), None);
        assert_eq!(simulator_key(PhoneKey::Tab), None);
    }

    #[test]
    fn side_keys_and_dock_keys_follow_route_caps() {
        assert!(side_keys(base_caps(PhoneRoute::IphoneMirroring).keys).is_empty());
        assert_eq!(
            side_keys(base_caps(PhoneRoute::Adb).keys),
            vec![
                (PhoneKey::Mute, false),
                (PhoneKey::VolumeUp, false),
                (PhoneKey::VolumeDown, false),
                (PhoneKey::Power, true),
            ]
        );
        assert_eq!(
            side_keys(base_caps(PhoneRoute::IosWda).keys),
            vec![
                (PhoneKey::VolumeUp, false),
                (PhoneKey::VolumeDown, false),
                (PhoneKey::Power, true),
            ]
        );
        assert_eq!(
            side_keys(base_caps(PhoneRoute::IosCoreDevice).keys),
            vec![
                (PhoneKey::Mute, false),
                (PhoneKey::VolumeUp, false),
                (PhoneKey::VolumeDown, false),
                (PhoneKey::Power, true),
            ]
        );
        assert_eq!(
            side_keys(base_caps(PhoneRoute::IosSimulator).keys),
            vec![(PhoneKey::Power, true)]
        );
        assert!(side_keys(base_caps(PhoneRoute::IosUsbPending).keys).is_empty());

        assert_eq!(
            dock_keys(base_caps(PhoneRoute::Adb).keys, PhonePlatform::Android),
            vec![PhoneKey::Back, PhoneKey::Home, PhoneKey::Recents]
        );
        assert_eq!(
            dock_keys(
                base_caps(PhoneRoute::IphoneMirroring).keys,
                PhonePlatform::IphoneMirroring
            ),
            vec![PhoneKey::Home, PhoneKey::Recents, PhoneKey::Menu]
        );
        assert_eq!(
            dock_keys(base_caps(PhoneRoute::IosWda).keys, PhonePlatform::IosUsb),
            vec![PhoneKey::Home]
        );
        assert_eq!(
            dock_keys(
                base_caps(PhoneRoute::IosCoreDevice).keys,
                PhonePlatform::IosUsb
            ),
            vec![PhoneKey::Home]
        );
        assert_eq!(
            dock_keys(
                base_caps(PhoneRoute::IosSimulator).keys,
                PhonePlatform::IosSimulator
            ),
            vec![PhoneKey::Home]
        );
    }

    #[test]
    #[expect(
        clippy::float_cmp,
        reason = "exact pixel coordinates and input deltas are part of this test"
    )]
    fn ios_edge_back_path_swipes_from_left_edge_at_vertical_midpoint() {
        let ((x1, y1), (x2, y2)) = ios_edge_back_path((1179, 2556));
        assert_eq!(x1, 6.0);
        assert_eq!(y1, 1278.0);
        assert!((x2 - 1179.0 * 0.72).abs() < 1e-6);
        assert_eq!(y2, 1278.0);

        // Degenerate tiny screen stays inside bounds.
        let ((sx, _), (ex, _)) = ios_edge_back_path((20, 40));
        assert!(sx <= ex && sx <= 2.0);
    }

    #[test]
    fn only_coredevice_prepares_inside_capture() {
        for route in PhoneRoute::ALL {
            assert_eq!(
                base_caps(route).prepares_on_capture,
                route == PhoneRoute::IosCoreDevice,
                "{route:?}"
            );
        }
    }
}
