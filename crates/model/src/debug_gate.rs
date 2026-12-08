//! Which test-only control methods (`debug*`) a build answers (ADR 0036).
//!
//! A release build answers none, unless `AGENTSCREEN_DEBUG=1` asks for
//! the measuring ones: methods that only read state, and the update
//! checks `selfupdate` drives. Nothing that stands in for the user's
//! consent, changes the Autonomy Mode, moves windows or sends input runs
//! in a release build, whatever its environment. A debug build answers
//! those only on an instance beside the user's (`AGENTSCREEN_INSTANCE`, or
//! the `dev` bundle), and some only on the `e2e` instance.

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
    ("debugLocale", Reach::E2e),
    ("debugMoveApp", Reach::E2e),
    ("debugPressDelay", Reach::E2e),
    ("debugResetHelper", Reach::E2e),
    ("debugSnapshot", Reach::E2e),
    ("debugTransit", Reach::E2e),
    ("debugTurn", Reach::E2e),
];

/// `debugShow` surfaces that reach further than a preview: the Autonomy
/// Mode as the user changes it, Input Queue cards that answer for the
/// user, previews on the user's real screens, and saved settings.
fn surface_reach(surface: &str) -> Reach {
    let e2e = surface.starts_with("autonomy-")
        || surface.starts_with("input-queue")
        || surface.starts_with("input-bar-")
        || surface.starts_with("glow-")
        || surface.starts_with("setup-pane-autonomy-seal")
        || matches!(
            surface,
            "setup-autonomy"
                | "setup-displays"
                | "displays-auto"
                | "displays-left"
                | "displays-right"
                | "setup-updates"
                | "update-stable"
                | "update-nightly"
        );
    if e2e {
        Reach::E2e
    } else if surface == "userStage" {
        Reach::Consent
    } else {
        Reach::Test
    }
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
    fn every_method_is_listed_once() {
        let mut names: Vec<&str> = METHODS.iter().map(|(n, _)| *n).collect();
        let len = names.len();
        names.sort();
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
                    assert!(on(None) && on(Some("dev")) && on(Some("e2e")), "{method}")
                }
                Reach::Consent => {
                    assert!(!on(None) && on(Some("dev")) && on(Some("e2e")), "{method}")
                }
                Reach::E2e => {
                    assert!(!on(None) && !on(Some("dev")) && on(Some("e2e")), "{method}")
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
            "glow-live",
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
        for surface in ["viewer", "peek", "setup-pane-autonomy", "spaces-card"] {
            assert!(show(surface, None), "{surface}");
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
