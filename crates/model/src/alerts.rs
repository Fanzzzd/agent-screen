//! macOS's own prompts belong to the user, wherever macOS opens them: an
//! Agent Display, or `AeroSpace`'s closet, where no one sees them. Which
//! processes draw them, in one list: `list_windows` labels their windows,
//! the watcher moves their prompts to the user's main display, an agent's
//! click on one is refused, and Autonomy waits while one shows.

/// A macOS process that opens windows on whichever screen it chooses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Host {
    /// Its bundle id; None for a bare executable, which has none.
    pub bundle_id: Option<&'static str>,
    /// Its process name, as the window server lists a window's owner.
    pub name: &'static str,
    /// Every window it shows is a prompt for the user. The Dock and
    /// `SpringBoard` draw other windows too, so they are only labelled.
    pub prompts: bool,
}

const fn prompt(bundle_id: Option<&'static str>, name: &'static str) -> Host {
    Host {
        bundle_id,
        name,
        prompts: true,
    }
}

/// Every host. A bundle id here is the one its Info.plist names, checked
/// on macOS 26.
pub const HOSTS: &[Host] = &[
    // Keychain and authorization prompts.
    prompt(Some("com.apple.SecurityAgent"), "SecurityAgent"),
    // CFUserNotification alerts, among them the consent an app's web
    // sign-in asks for (#356) and permission prompts.
    prompt(
        Some("com.apple.UserNotificationCenter"),
        "UserNotificationCenter",
    ),
    // "Are you sure you want to open it?" and other file warnings.
    prompt(
        Some("com.apple.coreservices.uiagent"),
        "CoreServicesUIAgent",
    ),
    // Touch ID and password confirmations.
    prompt(Some("com.apple.LocalAuthentication.UIAgent"), "coreautha"),
    // An app's web sign-in, ASWebAuthenticationSession: AuthenticationServices
    // runs it, and SafariLaunchAgent takes it when the default browser
    // declines (#356).
    prompt(
        Some("com.apple.AuthenticationServicesCore.AuthenticationServicesAgent"),
        "AuthenticationServicesAgent",
    ),
    prompt(None, "SafariLaunchAgent"),
    // Sign in with Apple.
    prompt(
        Some("com.apple.AuthKitUI.AKAuthorizationRemoteViewService"),
        "AKAuthorizationRemoteViewService",
    ),
    prompt(Some("com.apple.akd"), "akd"),
    // "… would like to control this computer using accessibility features".
    prompt(
        Some("com.apple.accessibility.universalAccessAuthWarn"),
        "universalAccessAuthWarn",
    ),
    prompt(
        Some("com.apple.CaptiveNetworkAssistant"),
        "Captive Network Assistant",
    ),
    // The Apple Account sign-in alert and its verification code (#22).
    prompt(Some("com.apple.FollowUpUI"), "FollowUpUI"),
    // Crash reports (#342).
    prompt(Some("com.apple.ProblemReporter"), "Problem Reporter"),
    prompt(
        Some("com.apple.DiagnosticsReporter"),
        "Diagnostics Reporter",
    ),
    // Location, USB accessory and network sign-in prompts.
    prompt(Some("com.apple.CoreLocationAgent"), "CoreLocationAgent"),
    prompt(Some("com.apple.IOUIAgent"), "IOUIAgent"),
    prompt(Some("com.apple.NetAuthAgent"), "NetAuthAgent"),
    Host {
        bundle_id: Some("com.apple.dock"),
        name: "Dock",
        prompts: false,
    },
    // #342's Problem Reporter showed as SpringBoard's, with no bundle id.
    Host {
        bundle_id: None,
        name: "SpringBoard",
        prompts: false,
    },
];

/// The host a process is: by its bundle id, which decides over a name that
/// happens to match, or by its name when it has none or an Apple id the
/// list doesn't know. Finder, Keychain Access
/// and Apple's other apps are ordinary apps an agent may use.
pub fn host(bundle_id: Option<&str>, process: &str) -> Option<&'static Host> {
    let by_name = || HOSTS.iter().find(|h| h.name == process);
    match bundle_id {
        // A helper's bundle id differs between macOS versions, and some
        // report none: an Apple process the list doesn't know by its id
        // still counts by its name (#357 review).
        Some(id) => HOSTS
            .iter()
            .find(|h| h.bundle_id == Some(id))
            .or_else(|| id.starts_with("com.apple.").then(by_name).flatten()),
        None => by_name(),
    }
}

/// A window of this process that opened on an Agent Display is macOS's,
/// not part of the agent's task: `list_windows` labels it.
pub fn is_system_window(bundle_id: Option<&str>, process: &str) -> bool {
    host(bundle_id, process).is_some()
}

/// A window of this process is a prompt for the user: it goes to their
/// main display, and an agent's click on it is refused.
pub fn is_prompt(bundle_id: Option<&str>, process: &str) -> bool {
    host(bundle_id, process).is_some_and(|h| h.prompts)
}

/// As `is_prompt`, by the window owner's name alone, for a look at every
/// window on every screen that can't read each one's bundle id.
pub fn is_prompt_owner(owner: &str) -> bool {
    HOSTS.iter().any(|h| h.prompts && h.name == owner)
}

/// Whether the watcher moves a prompt to the user's main display: always
/// from an Agent Display; from `AeroSpace`'s closet or past a screen's edge
/// once per window, as a window manager parks a window of a workspace the
/// user left there, and may do so again with that prompt, which is then the
/// user's choice.
pub fn sends_home(parked: bool, unparked_before: bool) -> bool {
    !parked || !unparked_before
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_host_is_found_by_its_bundle_id_and_by_its_name() {
        for h in HOSTS {
            if let Some(id) = h.bundle_id {
                assert_eq!(host(Some(id), "anything"), Some(h), "{id}");
            }
            assert_eq!(host(None, h.name), Some(h), "{}", h.name);
            assert_eq!(is_prompt_owner(h.name), h.prompts, "{}", h.name);
        }
    }

    /// #357 review: macOS 26 reports bundle ids for the web sign-in
    /// helpers; one the list doesn't know still counts by its name, but
    /// only for an Apple bundle.
    #[test]
    fn web_sign_in_helpers_count_whatever_bundle_id_macos_reports() {
        assert!(is_prompt(
            Some("com.apple.AuthenticationServicesCore.AuthenticationServicesAgent"),
            "AuthenticationServicesAgent"
        ));
        assert!(is_prompt(Some("com.apple.akd"), "akd"));
        assert!(is_prompt(
            Some("com.apple.SafariLaunchAgent"),
            "SafariLaunchAgent"
        ));
        assert!(is_prompt(None, "SafariLaunchAgent"));
        assert!(!is_prompt(Some("com.example.agent"), "SafariLaunchAgent"));
    }

    #[test]
    fn keychain_notification_and_crash_prompts_are_prompts() {
        assert!(is_prompt(Some("com.apple.SecurityAgent"), "SecurityAgent"));
        assert!(is_prompt(
            Some("com.apple.UserNotificationCenter"),
            "UserNotificationCenter"
        ));
        assert!(is_prompt(
            Some("com.apple.ProblemReporter"),
            "Problem Reporter"
        ));
        // The bundle may report no id.
        assert!(is_prompt(None, "SecurityAgent"));
        assert!(is_prompt(None, "Problem Reporter"));
    }

    /// "“Archive” Wants to Use “127.0.0.1” to Sign In": an app's
    /// `ASWebAuthenticationSession`, which `SafariLaunchAgent` took after the
    /// default browser declined it (#356). On macOS 26 the consent is
    /// `UserNotificationCenter`'s window.
    #[test]
    fn web_sign_in_prompts_are_prompts() {
        assert!(is_prompt(None, "SafariLaunchAgent"));
        assert!(is_prompt(None, "AuthenticationServicesAgent"));
        assert!(is_prompt_owner("SafariLaunchAgent"));
    }

    /// `AeroSpace`'s closet held this one for days (#356).
    #[test]
    fn the_accessibility_permission_warning_is_a_prompt() {
        assert!(is_prompt(
            Some("com.apple.accessibility.universalAccessAuthWarn"),
            "universalAccessAuthWarn"
        ));
    }

    /// "Your Apple Account is being used to sign in to a new device", with
    /// Don't Allow and Allow, and the verification code after it: windows of
    /// `CoreFollowUp`'s FollowUpUI.app (#22).
    #[test]
    fn apple_account_sign_in_alert_is_a_prompt() {
        assert!(is_prompt(Some("com.apple.FollowUpUI"), "FollowUpUI"));
        assert!(is_prompt_owner("FollowUpUI"));
    }

    #[test]
    fn a_prompt_leaves_the_closet_once_and_an_agent_display_always() {
        assert!(sends_home(false, false));
        assert!(sends_home(false, true));
        assert!(sends_home(true, false));
        assert!(!sends_home(true, true));
    }

    #[test]
    fn the_dock_and_springboard_are_labelled_but_not_moved() {
        assert!(is_system_window(Some("com.apple.dock"), "Dock"));
        assert!(!is_prompt(Some("com.apple.dock"), "Dock"));
        assert!(is_system_window(None, "SpringBoard"));
        assert!(!is_prompt(None, "SpringBoard"));
        assert!(!is_prompt_owner("Dock"));
    }

    #[test]
    fn apps_are_not_system_windows() {
        // Ordinary apps, under /System/Library or not.
        assert!(!is_system_window(Some("com.apple.finder"), "Finder"));
        assert!(!is_system_window(
            Some("com.apple.keychainaccess"),
            "Keychain Access"
        ));
        assert!(!is_system_window(Some("com.apple.Safari"), "Safari"));
        assert!(!is_system_window(
            Some("com.apple.calculator"),
            "Calculator"
        ));
        assert!(!is_system_window(Some("com.tencent.xinWeChat"), "WeChat"));
        assert!(!is_system_window(None, "Electron"));
        assert!(!is_system_window(None, ""));
        assert!(!is_prompt_owner("Finder"));
        // A bundle id decides over a name that happens to match.
        assert!(!is_system_window(
            Some("com.example.springboard"),
            "SpringBoard"
        ));
        assert!(!is_prompt(Some("com.example.agent"), "SafariLaunchAgent"));
    }
}
