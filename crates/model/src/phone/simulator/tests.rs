use super::*;

#[test]
fn simulator_title_matches_only_the_named_device() {
    assert!(simulator_title_matches(
        "iPhone 16",
        "iPhone 16 (Simulator)"
    ));
    assert!(simulator_title_matches("iPhone 16 – iOS 18.2", "iPhone 16"));
    assert!(simulator_title_matches("iPhone 16 - iOS 18.2", "iPhone 16"));
    assert!(!simulator_title_matches(
        "iPhone 16 Pro",
        "iPhone 16 (Simulator)"
    ));
    assert!(!simulator_title_matches(
        "iPhone 16 Pro – iOS 18.2",
        "iPhone 16"
    ));
    assert!(!simulator_title_matches("Simulator", "iPhone 16"));
    assert!(!simulator_title_matches("iPhone 16", " (Simulator)"));
}

#[test]
#[expect(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    reason = "a table of title and runtime cases"
)]
fn simulator_title_matches_os_enforces_runtime_version_when_present() {
    assert!(simulator_title_matches_os(
        "iPhone 16",
        "iPhone 16 (Simulator)",
        Some("iOS 18.2")
    ));
    assert!(simulator_title_matches_os(
        "iPhone 16 – iOS 18.2",
        "iPhone 16",
        Some("iOS 18.2")
    ));
    assert!(simulator_title_matches_os(
        "iPhone 16 — ios 18.2",
        "iPhone 16",
        Some("iOS 18.2")
    ));
    assert!(simulator_title_matches_os(
        "iPhone 16 - iOS 18.2",
        "iPhone 16",
        Some("iOS 18.2")
    ));
    assert!(!simulator_title_matches_os(
        "iPhone 16 – iOS 17.5",
        "iPhone 16",
        Some("iOS 18.2")
    ));
    assert!(!simulator_title_matches_os(
        "iPhone 16 – ",
        "iPhone 16",
        Some("iOS 18.2")
    ));
    assert!(!simulator_title_matches_os(
        "iPhone 16 Pro – iOS 18.2",
        "iPhone 16",
        Some("iOS 18.2")
    ));
    // iPadOS / localized / build-annotated suffixes carrying the same OS version match.
    assert!(simulator_title_matches_os(
        "iPad Pro – iPadOS 18.2",
        "iPad Pro (Simulator)",
        Some("iOS 18.2")
    ));
    assert!(simulator_title_matches_os(
        "iPad Pro – iOS 18.2",
        "iPad Pro",
        Some("iPadOS 18.2")
    ));
    assert!(simulator_title_matches_os(
        "iPhone 16 – iOS 18.2 (22C150)",
        "iPhone 16",
        Some("iOS 18.2")
    ));
    assert!(simulator_title_matches_os(
        "iPhone 16 – (22C150) iOS 18.2",
        "iPhone 16",
        Some("iOS 18.2")
    ));
    assert!(simulator_title_matches_os(
        "iPhone 16 – Beta 2 (22C150) iOS 18.2",
        "iPhone 16",
        Some("iOS 18.2")
    ));
    assert!(simulator_title_matches_os(
        "iPhone 16 – 系统 18.2",
        "iPhone 16",
        Some("iOS 18.2")
    ));
    assert!(simulator_title_matches_os(
        "iPhone 16 – iOS18",
        "iPhone 16",
        Some("iOS 18.0")
    ));
    assert!(simulator_title_matches_os(
        "iPad Pro – iPadOS18",
        "iPad Pro",
        Some("iOS 18.0")
    ));
    assert!(simulator_title_matches_os(
        "iPhone 16 – Beta 2 (22C150) iOS18",
        "iPhone 16",
        Some("iOS 18.0")
    ));
    assert!(!simulator_title_matches_os(
        "iPhone 16 – Beta 2 (22C150) iOS18",
        "iPhone 16",
        Some("iOS 2")
    ));
    // A localized annotation carrying a trailing digit ("测试版2") must
    // NOT outrank an earlier valid major OS version ("iOS 18").
    assert!(simulator_title_matches_os(
        "iPhone 16 – iOS 18 测试版2",
        "iPhone 16",
        Some("iOS 18.0")
    ));
    assert!(!simulator_title_matches_os(
        "iPhone 16 – iOS 18 测试版2",
        "iPhone 16",
        Some("iOS 2")
    ));
    assert!(simulator_title_matches_os(
        "iPhone 16 – 系统18",
        "iPhone 16",
        Some("iOS 18.0")
    ));
    assert!(simulator_title_matches_os(
        "iPhone 16 – Beta 2 (22C150) 系统18",
        "iPhone 16",
        Some("iOS 18.0")
    ));
    assert!(!simulator_title_matches_os(
        "iPhone 16 – Beta 2 (22C150) 系统18",
        "iPhone 16",
        Some("iOS 2")
    ));
    assert!(!simulator_title_matches_os(
        "iPhone 16 – (22C150) iOS 17.5",
        "iPhone 16",
        Some("iOS 18.2")
    ));
    assert!(!simulator_title_matches_os(
        "iPhone 16 – C150",
        "iPhone 16",
        Some("iOS 150")
    ));
    // Mismatched patch version or incompatible Apple OS family is rejected.
    assert!(!simulator_title_matches_os(
        "iPhone 16 – iOS 18.2.1",
        "iPhone 16",
        Some("iOS 18.2")
    ));
    assert!(!simulator_title_matches_os(
        "iPhone 16 – watchOS 18.2",
        "iPhone 16",
        Some("iOS 18.2")
    ));
    assert!(!simulator_title_matches_os(
        "iPhone 16 – tvOS 18.2",
        "iPhone 16",
        Some("iOS 18.2")
    ));
    assert!(!simulator_title_matches_os(
        "iPhone 16 – visionOS 18.2",
        "iPhone 16",
        Some("iOS 18.2")
    ));
    assert!(!simulator_title_matches_os(
        "iPhone 16 – 22C150",
        "iPhone 16",
        Some("iOS 18.2")
    ));
}

#[test]
#[expect(clippy::too_many_lines, reason = "a table of booted-peer cases")]
fn lookup_simulator_window_for_device_checks_booted_peers_for_bare_and_duplicate_runtimes() {
    let booted_diff_os = vec![
        BootedSimulator {
            udid: "udid-18".into(),
            name: "iPhone 16".into(),
            os_version: Some("iOS 18.2".into()),
        },
        BootedSimulator {
            udid: "udid-17".into(),
            name: "iPhone 16".into(),
            os_version: Some("iOS 17.5".into()),
        },
    ];
    // Only a bare window is open while two same-name simulators are booted:
    // neither UDID may route to the lone bare window.
    let bare_only = [("iPhone 16", 10u32)];
    assert_eq!(
        lookup_simulator_window_for_device(
            &bare_only,
            "udid-18",
            "iPhone 16 (Simulator)",
            Some("iOS 18.2"),
            &booted_diff_os,
        ),
        SimulatorWindowLookup::Ambiguous(2)
    );
    assert_eq!(
        lookup_simulator_window_for_device(
            &bare_only,
            "udid-17",
            "iPhone 16 (Simulator)",
            Some("iOS 17.5"),
            &booted_diff_os,
        ),
        SimulatorWindowLookup::Ambiguous(2)
    );

    // An explicit OS suffix still uniquely identifies the matching booted UDID.
    let with_exact = [("iPhone 16", 10u32), ("iPhone 16 – iOS 18.2", 11u32)];
    assert_eq!(
        lookup_simulator_window_for_device(
            &with_exact,
            "udid-18",
            "iPhone 16",
            Some("iOS 18.2"),
            &booted_diff_os,
        ),
        SimulatorWindowLookup::Unique(&11)
    );
    // Meanwhile 17.5 has only the bare window available -> still Ambiguous!
    assert_eq!(
        lookup_simulator_window_for_device(
            &with_exact,
            "udid-17",
            "iPhone 16",
            Some("iOS 17.5"),
            &booted_diff_os,
        ),
        SimulatorWindowLookup::Ambiguous(2)
    );

    // When only ONE simulator of that name is booted, a bare title matches uniquely.
    let single_booted = vec![booted_diff_os[0].clone()];
    assert_eq!(
        lookup_simulator_window_for_device(
            &bare_only,
            "udid-18",
            "iPhone 16 (Simulator)",
            Some("iOS 18.2"),
            &single_booted,
        ),
        SimulatorWindowLookup::Unique(&10)
    );

    // Two booted simulators with the SAME name AND SAME runtime refuse even
    // a lone exact-OS window because we cannot tell which UDID owns it.
    let booted_same_os = vec![
        BootedSimulator {
            udid: "udid-a".into(),
            name: "iPhone 16".into(),
            os_version: Some("iOS 18.2".into()),
        },
        BootedSimulator {
            udid: "udid-b".into(),
            name: "iPhone 16".into(),
            os_version: Some("iOS 18.2".into()),
        },
    ];
    let exact_only = [("iPhone 16 – iOS 18.2", 20u32)];
    assert_eq!(
        lookup_simulator_window_for_device(
            &exact_only,
            "udid-a",
            "iPhone 16",
            Some("iOS 18.2"),
            &booted_same_os,
        ),
        SimulatorWindowLookup::Ambiguous(2)
    );

    // No matching windows still returns NotFound even with booted peers.
    let unrelated = [("iPhone 16 Pro – iOS 18.2", 30u32)];
    assert_eq!(
        lookup_simulator_window_for_device(
            &unrelated,
            "udid-a",
            "iPhone 16",
            Some("iOS 18.2"),
            &booted_same_os,
        ),
        SimulatorWindowLookup::NotFound
    );

    // If the requested UDID is NOT in the booted list (e.g. simulator just
    // shut down), never authorize a lone window that happens to match.
    let other_booted = vec![BootedSimulator {
        udid: "udid-other".into(),
        name: "iPhone 15".into(),
        os_version: Some("iOS 17.5".into()),
    }];
    assert_eq!(
        lookup_simulator_window_for_device(
            &bare_only,
            "udid-shutdown",
            "iPhone 16",
            Some("iOS 18.2"),
            &other_booted,
        ),
        SimulatorWindowLookup::NotFound
    );
    assert_eq!(
        lookup_simulator_window_for_device(
            &exact_only,
            "udid-shutdown",
            "iPhone 16",
            Some("iOS 18.2"),
            &other_booted,
        ),
        SimulatorWindowLookup::NotFound
    );

    // If the target UDID was renamed and another booted simulator took its
    // old cached name, matching uses the live UDID record and never routes
    // to the other device's window.
    let renamed_booted = vec![
        BootedSimulator {
            udid: "udid-target".into(),
            name: "iPhone Work".into(),
            os_version: Some("iOS 18.2".into()),
        },
        BootedSimulator {
            udid: "udid-impostor".into(),
            name: "iPhone 16".into(),
            os_version: Some("iOS 18.2".into()),
        },
    ];
    let impostor_only = [("iPhone 16 – iOS 18.2", 40u32)];
    assert_eq!(
        lookup_simulator_window_for_device(
            &impostor_only,
            "udid-target",
            "iPhone 16 (Simulator)",
            Some("iOS 18.2"),
            &renamed_booted,
        ),
        SimulatorWindowLookup::NotFound
    );
    let both_open = [
        ("iPhone 16 – iOS 18.2", 40u32),
        ("iPhone Work – iOS 18.2", 41u32),
    ];
    assert_eq!(
        lookup_simulator_window_for_device(
            &both_open,
            "udid-target",
            "iPhone 16 (Simulator)",
            Some("iOS 18.2"),
            &renamed_booted,
        ),
        SimulatorWindowLookup::Unique(&41)
    );
}

#[test]
fn select_simulator_window_prefers_exact_os_and_refuses_ambiguous_matches() {
    let different_os = [
        ("iPhone 16 – iOS 17.5", 101u32),
        ("iPhone 16 – iOS 18.2", 102u32),
    ];
    assert_eq!(
        select_simulator_window(&different_os, "iPhone 16", Some("iOS 18.2")),
        Some(&102)
    );
    assert_eq!(
        select_simulator_window(&different_os, "iPhone 16", Some("iOS 17.5")),
        Some(&101)
    );
    assert_eq!(
        select_simulator_window(&different_os, "iPhone 16", Some("iOS 16.4")),
        None
    );
    // Without os_version, two matching suffixed windows are ambiguous.
    assert_eq!(
        lookup_simulator_window(&different_os, "iPhone 16", None),
        SimulatorWindowLookup::Ambiguous(2)
    );

    // Two bare windows with the same device name are refused as ambiguous.
    let duplicate_bare = [("iPhone 16", 201u32), ("iPhone 16", 202u32)];
    assert_eq!(
        lookup_simulator_window(&duplicate_bare, "iPhone 16", Some("iOS 18.2")),
        SimulatorWindowLookup::Ambiguous(2)
    );
    assert_eq!(
        select_simulator_window(&duplicate_bare, "iPhone 16", Some("iOS 18.2")),
        None
    );

    // Duplicate exact-OS windows are also refused as ambiguous.
    let duplicate_exact = [
        ("iPhone 16 – iOS 18.2", 301u32),
        ("iPhone 16 – iOS 18.2", 302u32),
    ];
    assert_eq!(
        lookup_simulator_window(&duplicate_exact, "iPhone 16", Some("iOS 18.2")),
        SimulatorWindowLookup::Ambiguous(2)
    );

    // Explicit OS match beats an unsuffixed bare window.
    let mixed = [("iPhone 16", 401u32), ("iPhone 16 – iOS 18.2", 402u32)];
    assert_eq!(
        select_simulator_window(&mixed, "iPhone 16", Some("iOS 18.2")),
        Some(&402)
    );

    // Prefix collision does not create false ambiguity.
    let with_pro = [("iPhone 16 Pro", 501u32), ("iPhone 16", 502u32)];
    assert_eq!(
        select_simulator_window(&with_pro, "iPhone 16", Some("iOS 18.2")),
        Some(&502)
    );
}
