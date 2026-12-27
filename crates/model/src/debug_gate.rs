//! Which test-only control methods (`debug*`) a build answers (ADR 0036).
//!
//! A release build answers none, unless `AGENTSCREEN_DEBUG=1` asks for
//! the measuring ones: methods that only read state, and the update
//! checks `selfupdate` drives. Nothing that stands in for the user's
//! consent, changes the Autonomy Mode, moves windows or sends input runs
//! in a release build, whatever its environment. A debug build answers
//! those only on an instance beside the user's (`AGENTSCREEN_INSTANCE`, or
//! the `dev` bundle), and some only on the `e2e` instance.

#[cfg(not(test))]
use crate::prelude::*;
/// How far a method reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// Reads state only: any build with debug methods on.
    Inspect,
    /// Changes what tests watch, never the user's consent or windows:
    /// debug builds.
    Test,
    /// Plays the user's consent or input, or moves windows: debug builds,
    /// on an instance beside the user's.
    Consent,
    /// Changes the Autonomy Mode, its grants or the user's real screen:
    /// debug builds, on the `e2e` instance.
    E2e,
}

/// Every debug method and how far it reaches; `debugShow` by surface.
pub const METHODS: &[(&str, Reach)] = &[
    // Read only.
    ("debugActivationHold", Reach::Inspect),
    ("debugAgentReady", Reach::Inspect),
    ("debugCard", Reach::Inspect),
    ("debugCheckForUpdates", Reach::Inspect),
    ("debugDisplaysState", Reach::Inspect),
    ("debugIcon", Reach::Inspect),
    ("debugKeyHold", Reach::Inspect),
    ("debugPanels", Reach::Inspect),
    ("debugPhones", Reach::Inspect),
    ("debugRegather", Reach::Inspect),
    ("debugSpaces", Reach::Inspect),
    ("debugStreams", Reach::Inspect),
    ("debugUpdateState", Reach::Inspect),
    ("debugViewer", Reach::Inspect),
    ("debugWebPreview", Reach::Inspect),
    ("debugWindowSpaces", Reach::Inspect),
    // Test switches.
    ("debugAgentsActivated", Reach::Test),
    ("debugDisplaysArrange", Reach::Test),
    ("debugGlow", Reach::Test),
    ("debugPanic", Reach::Test),
    ("debugPhoneActions", Reach::Test),
    ("debugPressCheck", Reach::Test),
    ("debugQuit", Reach::Test),
    ("debugShow", Reach::Test),
    ("debugSpaceChanged", Reach::Test),
    ("debugUpdateReady", Reach::Test),
    // The user's consent, input or windows.
    ("debugActivated", Reach::Consent),
    ("debugAlert", Reach::Consent),
    ("debugAnswerHelp", Reach::Consent),
    ("debugAnswerPhone", Reach::Consent),
    ("debugAnswerWindow", Reach::Consent),
    ("debugDevtools", Reach::Consent),
    ("debugDoneSignal", Reach::Consent),
    ("debugFront", Reach::Consent),
    ("debugHandOver", Reach::Consent),
    ("debugLoanFocus", Reach::Consent),
    ("debugMoveToSpace", Reach::Consent),
    ("debugMoveWindow", Reach::Consent),
    ("debugPhoneTakeover", Reach::Consent),
    ("debugPhoneViewerClick", Reach::Consent),
    ("debugRegisterPhone", Reach::Consent),
    ("debugRemovePhone", Reach::Consent),
    ("debugTakeBack", Reach::Consent),
    ("debugTakeover", Reach::Consent),
    ("debugUserClick", Reach::Consent),
    ("debugUserKey", Reach::Consent),
    ("debugUserWindow", Reach::Consent),
    ("debugViewerInput", Reach::Consent),
    // The Autonomy Mode, its grants, the user's screen and files.
    ("debugActivity", Reach::E2e),
    ("debugAppearance", Reach::E2e),
    ("debugAutonomy", Reach::E2e),
    ("debugEnhancedUi", Reach::E2e),
    ("debugFocusUnknown", Reach::E2e),
    ("debugFrontWait", Reach::E2e),
    ("debugInputObserver", Reach::E2e),
    ("debugIosCd", Reach::E2e),
    ("debugLocale", Reach::E2e),
    ("debugMenuWait", Reach::E2e),
    ("debugMoveApp", Reach::E2e),
    ("debugPhoneViewerPointer", Reach::E2e),
    ("debugPressDelay", Reach::E2e),
    ("debugResetHelper", Reach::E2e),
    ("debugSnapshot", Reach::E2e),
    ("debugTransit", Reach::E2e),
    ("debugTurn", Reach::E2e),
    ("debugViewerPick", Reach::E2e),
    ("debugViewerResize", Reach::E2e),
];

/// `debugShow` surfaces that only show something, as the user opening
/// it would: previews, panes, menus and cards nobody answers yet.
const PREVIEW_SURFACES: &[&str] = &[
    "access",
    "add-device",
    "add-device-mirror",
    "add-device-network",
    "add-device-remove",
    "add-device-routes",
    "add-device-switch",
    "assist-hide",
    "assist-preview",
    "assist-preview-duplicate",
    "assist-preview-still-off",
    "assist-preview-unlisted",
    "card-hover",
    "click",
    "crash-card",
    "display-menu",
    "displays",
    "displays-close",
    "hide",
    "icon-hover",
    "marked",
    "menu",
    "peek",
    "phone-card",
    "phone-peek",
    "phone-request",
    "phone-setup-ios-ddi",
    "phone-setup-ios-ddi-cache",
    "phone-setup-ios-ddi-download",
    "phone-setup-ios-ddi-hash",
    "phone-setup-ios-ddi-install",
    "phone-setup-ios-ddi-tss-offline",
    "phone-setup-ios-ddi-tss-rejected",
    "phone-setup-ios-ddi-xcode-loop",
    "phone-setup-ios-devmode",
    "phone-setup-ios-locked",
    "phone-setup-ios-no-services",
    "phone-setup-ios-trust",
    "phone-setup-ios-usb-lost",
    "phone-setup-ios-usb-needs-27",
    "phone-viewer",
    "pretend-ax-off",
    "pretend-clear",
    "pretend-screen-off",
    "recordings",
    "recordings-close",
    "report-card",
    "report-card-more",
    "resumed-card",
    "select",
    "settings",
    "setup",
    "setup-agents-mixed",
    "setup-agents-prompt",
    "setup-agents-prompt-done",
    "setup-attention",
    "setup-close",
    "setup-confirm-unrestricted",
    "setup-confirm-userdisplays",
    "setup-confirm-yolo",
    "setup-duplicate",
    "setup-escape",
    "setup-pane-agents",
    "setup-pane-app-notes",
    "setup-pane-autonomy",
    "setup-pane-displays",
    "setup-pane-overview",
    "setup-pane-permissions",
    "setup-pane-updates",
    "setup-reset-confirm",
    "setup-reset-failed",
    "setup-scroll-end",
    "setup-still-off",
    "setup-tab",
    "setup-temp-location",
    "setup-temp-location-copying",
    "setup-temp-location-failed",
    "setup-temp-location-replace",
    "setup-update-pending",
    "setup-waiting",
    "setup-window-close",
    "setup-wizard-1",
    "setup-wizard-2",
    "setup-wizard-3",
    "transitSetting",
    "transitTile",
    "turn-line",
    "update-available",
    "update-card",
    "update-checking",
    "update-current",
    "update-downloading",
    "update-failed",
    "update-preparing",
    "update-restarting",
    "viewer",
    "waiting-line",
];

/// `debugShow` surfaces that answer a card or a button for the user, or
/// change what an agent holds: Agent Screen's own consent controls.
const CONSENT_SURFACES: &[&str] = &[
    "access-revoke",
    "add-device-close",
    "answer",
    "card-continue",
    "card-give",
    "card-give-window",
    "card-help-continue",
    "card-keep",
    "card-keep-control",
    "card-later",
    "card-open",
    "card-reply",
    "card-reply-cancel",
    "card-reply-long",
    "card-take-over",
    "collapse",
    "collapse-card",
    "create",
    "dismiss",
    "dismiss-confirm",
    "focus",
    "give",
    "give-close",
    "help",
    "phone-control-continue",
    "phone-control-keep",
    "phone-help-continue",
    "phone-help-later",
    "phone-help-take-over",
    "primary",
    // Quits the app: never the user's own.
    "quit",
    "reopen",
    "resumed-ok",
    "resumed-take-over",
    "stage",
    "take-back",
    "update-card-later",
    "userStage",
    "window-request",
    "window-wait",
    "window-wait-give",
    "window-wait-keep",
];

/// The rows `setup-jump:` scrolls Settings to: navigation only.
const JUMP_ROWS: &[&str] = &["aerospace", "colorsync", "notifications", "omniwm", "park"];

/// Whether `row` is a Settings row `setup-jump:` may scroll to: a listed
/// row, or a client's, `client-<id>` with a lowercase id.
fn jump_row(row: &str) -> bool {
    JUMP_ROWS.contains(&row)
        || row.strip_prefix("client-").is_some_and(|id| {
            !id.is_empty()
                && id.len() <= 32
                && id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// How far a `debugShow` surface reaches. Only the listed previews and
/// Settings jumps are `Test` and the listed consent controls `Consent`;
/// everything else, a surface added later included, is `E2e`: the
/// Autonomy Mode and its grants, Input Queue and hands-off cards, saved
/// settings, permission helpers, client configs, updates and the user's
/// real screens.
fn surface_reach(surface: &str) -> Reach {
    if PREVIEW_SURFACES.contains(&surface)
        || surface.strip_prefix("setup-jump:").is_some_and(jump_row)
    {
        Reach::Test
    } else if CONSENT_SURFACES.contains(&surface) {
        Reach::Consent
    } else {
        Reach::E2e
    }
}

/// Whether `resetPermissions` may skip Settings' confirmation: a debug
/// build on an instance beside the user's, never a release build, even
/// with `AGENTSCREEN_DEBUG=1`.
pub fn allow_socket_reset(debug_build: bool, instance: Option<&str>) -> bool {
    debug_build && instance.is_some()
}

/// Whether the permission reset may run the test's stand-ins for
/// `tccutil` and `open` (`AGENTSCREEN_TCCUTIL`, `AGENTSCREEN_OPEN`): as
/// `allow_socket_reset`.
pub fn allow_reset_tools(debug_build: bool, instance: Option<&str>) -> bool {
    debug_build && instance.is_some()
}

/// How far `method` reaches, with its `surface` for `debugShow`; None for
/// a method that isn't a debug method.
pub fn reach(method: &str, surface: Option<&str>) -> Option<Reach> {
    let reach = METHODS
        .iter()
        .find(|(name, _)| *name == method)
        .map(|(_, reach)| *reach)?;
    Some(match (method, surface) {
        ("debugShow", Some(surface)) => surface_reach(surface),
        _ => reach,
    })
}

/// Whether the app answers `method` (`surface` for `debugShow`):
/// `debug_build` for `cfg!(debug_assertions)`, `env_debug` for
/// `AGENTSCREEN_DEBUG=1`, `instance` for `AGENTSCREEN_INSTANCE` (None for
/// the user's own app).
pub fn allowed(
    method: &str,
    surface: Option<&str>,
    debug_build: bool,
    env_debug: bool,
    instance: Option<&str>,
) -> bool {
    if !debug_build && !env_debug {
        return false;
    }
    let Some(reach) = reach(method, surface) else {
        return false;
    };
    if !debug_build {
        return reach == Reach::Inspect;
    }
    match reach {
        Reach::Inspect | Reach::Test => true,
        Reach::Consent => instance.is_some(),
        Reach::E2e => instance == Some("e2e"),
    }
}

/// Why `method` was refused, for its error.
pub fn refusal(method: &str, surface: Option<&str>, debug_build: bool) -> String {
    let what = match surface {
        Some(surface) => format!("{method} {surface}"),
        None => method.to_string(),
    };
    match reach(method, surface) {
        _ if !debug_build => format!("{what} requires a debug build"),
        Some(Reach::E2e) => format!("{what} requires the isolated e2e instance"),
        Some(Reach::Consent) => format!("{what} requires an isolated test instance"),
        _ => format!("{what} is not available"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALLOWED_IN_RELEASE: &[&str] = &[
        "debugActivationHold",
        "debugAgentReady",
        "debugCard",
        "debugCheckForUpdates",
        "debugDisplaysState",
        "debugIcon",
        "debugKeyHold",
        "debugPanels",
        "debugPhones",
        "debugRegather",
        "debugSpaces",
        "debugStreams",
        "debugUpdateState",
        "debugViewer",
        "debugWebPreview",
        "debugWindowSpaces",
    ];

    #[test]
    fn only_the_e2e_instance_adds_or_removes_phones() {
        for surface in ["add-device-add", "add-device-drop"] {
            for (instance, answers) in [(None, false), (Some("dev"), false), (Some("e2e"), true)] {
                assert_eq!(
                    allowed("debugShow", Some(surface), true, true, instance),
                    answers,
                    "{surface} on {instance:?}"
                );
            }
        }
    }

    #[test]
    fn every_method_is_listed_once() {
        let mut names: Vec<&str> = METHODS.iter().map(|(n, _)| *n).collect();
        let len = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), len);
        assert!(names.iter().all(|n| n.starts_with("debug")));
    }

    #[test]
    fn a_release_build_answers_only_reads_and_only_when_asked() {
        for (method, _) in METHODS {
            for instance in [None, Some("e2e"), Some("dev"), Some("default")] {
                assert!(
                    !allowed(method, None, false, false, instance),
                    "{method} without AGENTSCREEN_DEBUG"
                );
                assert_eq!(
                    allowed(method, None, false, true, instance),
                    ALLOWED_IN_RELEASE.contains(method),
                    "{method} on {instance:?}"
                );
            }
        }
        // selfupdate's two, on its own instance.
        assert!(allowed(
            "debugCheckForUpdates",
            None,
            false,
            true,
            Some("updtest")
        ));
        assert!(allowed(
            "debugUpdateState",
            None,
            false,
            true,
            Some("updtest")
        ));
    }

    #[test]
    fn a_release_build_never_plays_consent_or_changes_the_mode() {
        let consent = [
            "debugAutonomy",
            "debugActivity",
            "debugAnswerWindow",
            "debugHandOver",
            "debugUserWindow",
            "debugAlert",
            "debugAnswerPhone",
            "debugPhoneViewerClick",
            "debugTakeover",
            "debugDoneSignal",
            "debugMoveWindow",
            "debugViewerInput",
            "debugPhoneTakeover",
            "debugRegisterPhone",
            "debugRemovePhone",
            "debugLocale",
            "debugAppearance",
            "debugSnapshot",
            "debugFrontWait",
            "debugPressCheck",
        ];
        for method in consent {
            assert!(reach(method, None).is_some(), "{method} is listed");
            assert!(!allowed(method, None, false, true, Some("e2e")), "{method}");
        }
        for surface in [
            "autonomy-auto",
            "autonomy-unrestricted-confirm",
            "input-queue-allow",
            "input-queue-approved",
            "input-queue-running",
            "setup-pane-autonomy",
            "viewer",
        ] {
            assert!(!allowed(
                "debugShow",
                Some(surface),
                false,
                true,
                Some("e2e")
            ));
        }
    }

    #[test]
    fn a_debug_build_keeps_consent_to_test_instances() {
        for (method, reach) in METHODS {
            let on = |instance| allowed(method, None, true, false, instance);
            match reach {
                Reach::Inspect | Reach::Test => {
                    assert!(on(None) && on(Some("dev")) && on(Some("e2e")), "{method}");
                }
                Reach::Consent => {
                    assert!(!on(None) && on(Some("dev")) && on(Some("e2e")), "{method}");
                }
                Reach::E2e => {
                    assert!(!on(None) && !on(Some("dev")) && on(Some("e2e")), "{method}");
                }
            }
        }
    }

    #[test]
    fn debug_show_surfaces_reach_by_what_they_change() {
        let show = |surface, instance| allowed("debugShow", Some(surface), true, false, instance);
        for surface in [
            "autonomy-auto",
            "autonomy-yolo",
            "autonomy-unrestricted-confirm",
            "autonomy-user-displays-on",
            "input-queue-allow",
            "input-queue-approved",
            "input-queue-running",
            "input-bar-stop",
            "input-bar-keyboard",
            "input-bar-locked",
            "glow-live",
            "parking-edge",
            "displays-left",
            "update-nightly",
            "setup-autonomy",
            "setup-pane-autonomy-seal-reset",
            "setup-pane-autonomy-seal-update",
        ] {
            assert!(!show(surface, Some("dev")), "{surface}");
            assert!(show(surface, Some("e2e")), "{surface}");
        }
        assert!(!show("userStage", None));
        assert!(show("userStage", Some("dev")));
        for surface in ["viewer", "peek", "setup-pane-autonomy", "update-card"] {
            assert!(show(surface, None), "{surface}");
        }
    }

    #[test]
    fn debug_show_answers_for_the_user_only_on_test_instances() {
        let show = |surface, instance| allowed("debugShow", Some(surface), true, false, instance);
        // Cards and buttons that answer for the user: beside the user's app.
        for surface in [
            "card-give",
            "card-keep",
            "window-wait-give",
            "window-wait",
            "answer",
            "dismiss-confirm",
            "resumed-take-over",
            "phone-help-continue",
            "phone-control-keep",
            "card-reply",
            "quit",
            "reopen",
        ] {
            assert_eq!(reach("debugShow", Some(surface)), Some(Reach::Consent));
            assert!(!show(surface, None), "{surface}");
            assert!(show(surface, Some("dev")), "{surface}");
        }
        // Real grants, permission helpers, configs, saved settings and
        // anything not listed: the e2e instance alone.
        for surface in [
            "hands-wait-continue",
            "hands-wait",
            "grant-ax",
            "grant-screen",
            "assist-ax",
            "setup-agents-connect-all",
            "setup-agents-connect:codex",
            "connect",
            "wallpaper",
            "wallpaper-default",
            "update-card-restart",
            "update-card-accept",
            "update-card-cancel",
            "update-menu-check",
            "report-card-off",
            "crash-card-report",
            "allow-displays",
            "setup-pane-autonomy-seal-reset",
            "a-surface-added-later",
            "give-search:dia",
            "",
        ] {
            assert_eq!(reach("debugShow", Some(surface)), Some(Reach::E2e));
            assert!(!show(surface, None), "{surface}");
            assert!(!show(surface, Some("dev")), "{surface}");
            assert!(show(surface, Some("e2e")), "{surface}");
        }
        for surface in [
            "setup-pane-displays",
            "setup-pane-app-notes",
            "setup-jump:client-codex",
            "transitTile",
        ] {
            assert_eq!(reach("debugShow", Some(surface)), Some(Reach::Test));
        }
    }

    #[test]
    fn phone_setup_previews_are_test_surfaces() {
        let codes = [
            "ios-ddi",
            "ios-ddi-download",
            "ios-ddi-hash",
            "ios-ddi-install",
            "ios-ddi-cache",
            "ios-ddi-tss-offline",
            "ios-ddi-tss-rejected",
            "ios-ddi-xcode-loop",
            "ios-devmode",
            "ios-locked",
            "ios-no-services",
            "ios-trust",
            "ios-usb-lost",
            "ios-usb-needs-27",
        ];
        for code in codes {
            let surface = format!("phone-setup-{code}");
            assert_eq!(reach("debugShow", Some(&surface)), Some(Reach::Test));
            assert!(allowed("debugShow", Some(&surface), true, false, None));
        }
        assert_eq!(
            reach("debugShow", Some("phone-setup-future")),
            Some(Reach::E2e)
        );
    }

    #[test]
    fn only_exact_surfaces_reach_past_e2e() {
        // Surfaces that quit, answer for the user or don't exist yet never
        // reach Test, so the user's own debug app never runs them.
        for surface in [
            "quit",
            "reopen",
            "setup-pane-future-mutator",
            "setup-pane-autonomy-future",
            "displays-future",
            "card-future",
            "card-give",
            "hands-wait-continue",
            "window-wait-future",
            "phone-help-future",
            "phone-control-future",
            "setup-jump:",
            "setup-jump:future-row",
            "setup-jump:client-",
            "setup-jump:client-Codex",
            "setup-jump:client-codex/../x",
        ] {
            assert_ne!(
                reach("debugShow", Some(surface)),
                Some(Reach::Test),
                "{surface}"
            );
            for instance in [None, Some("e2e"), Some("dev")] {
                assert!(
                    !allowed("debugShow", Some(surface), false, true, instance),
                    "{surface} in a release build on {instance:?}"
                );
            }
            assert!(
                !allowed("debugShow", Some(surface), true, false, None),
                "{surface} on the user's own debug app"
            );
        }
        for surface in [
            "setup-pane-future-mutator",
            "displays-future",
            "card-future",
            "setup-jump:future-row",
        ] {
            assert_eq!(
                reach("debugShow", Some(surface)),
                Some(Reach::E2e),
                "{surface}"
            );
        }
        for surface in [
            "setup-pane-overview",
            "setup-pane-autonomy",
            "setup-jump:notifications",
            "setup-jump:aerospace",
            "setup-jump:omniwm",
            "setup-jump:park",
            "setup-jump:client-claude-code",
        ] {
            assert_eq!(
                reach("debugShow", Some(surface)),
                Some(Reach::Test),
                "{surface}"
            );
        }
    }

    #[test]
    fn resetting_permissions_from_a_test_needs_a_debug_build_and_an_instance() {
        for allow in [allow_socket_reset, allow_reset_tools] {
            assert!(!allow(false, None));
            assert!(!allow(false, Some("e2e")));
            assert!(!allow(true, None));
            assert!(allow(true, Some("e2e")));
            assert!(allow(true, Some("dev")));
        }
    }

    #[test]
    fn unknown_methods_are_never_answered() {
        assert_eq!(reach("debugNothing", None), None);
        assert!(!allowed("debugNothing", None, true, true, Some("e2e")));
        assert!(!allowed("createDisplay", None, true, true, Some("e2e")));
    }

    #[test]
    fn refusals_say_what_is_missing() {
        assert_eq!(
            refusal("debugAutonomy", None, false),
            "debugAutonomy requires a debug build"
        );
        assert_eq!(
            refusal("debugAutonomy", None, true),
            "debugAutonomy requires the isolated e2e instance"
        );
        assert_eq!(
            refusal("debugTakeover", None, true),
            "debugTakeover requires an isolated test instance"
        );
    }
}
