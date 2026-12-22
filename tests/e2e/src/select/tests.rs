//! Unit tests for e2e path-to-area mapping and script selection.

use super::*;
use crate::manifest::Area::*;

fn names(scripts: &[&'static Script]) -> Vec<&'static str> {
    scripts.iter().map(|s| s.name).collect()
}

fn for_change(files: &[&str]) -> Selection {
    select(&Wanted {
        changed: Some(files.iter().map(ToString::to_string).collect()),
        ..Wanted::default()
    })
}

fn core() -> Vec<&'static str> {
    SCRIPTS
        .iter()
        .filter(|s| s.tier == Tier::Core)
        .map(|s| s.name)
        .collect()
}

#[test]
fn globs() {
    assert!(matches("crates/mcp/**", "crates/mcp/src/tools/mod.rs"));
    assert!(matches("apps/macos/src/*.rs", "apps/macos/src/state.rs"));
    assert!(!matches(
        "apps/macos/src/*.rs",
        "apps/macos/src/mac/ime/mod.rs"
    ));
    assert!(matches("Cargo.toml", "Cargo.toml"));
    assert!(!matches("Cargo.toml", "apps/macos/Cargo.toml"));
    assert!(!matches("crates/mcp/**", "crates/mcpx"));
    assert!(matches("a/**/c.rs", "a/b/b/c.rs"));
}

#[test]
fn a_file_lands_in_its_areas() {
    assert_eq!(
        place("apps/macos/src/mac/viewer_input/mod.rs"),
        Place::Areas(vec![ViewerInput, InputMethod])
    );
    assert_eq!(
        place("crates/model/src/arrangement/mod.rs"),
        Place::Areas(vec![Displays])
    );
    assert_eq!(place("apps/macos/src/ui/shell/mod.rs"), Place::Everywhere);
    assert_eq!(place("crates/mcp/src/tools/mod.rs"), Place::Everywhere);
    assert_eq!(place("apps/macos/src/mac/brand_new.rs"), Place::Unmapped);
    assert_eq!(place("tests/e2e/src/lib.rs"), Place::Everywhere);
    assert_eq!(place("Cargo.lock"), Place::Everywhere);
    // A glob with areas wins over the folder's empty one.
    assert_eq!(
        place("apps/macos/assets/status/idle.svg"),
        Place::Areas(vec![Peek])
    );
    assert_eq!(place("crates/ui/assets/icons/give.svg"), Place::Everywhere);
    assert_eq!(place("crates/ui/src/button.rs"), Place::Everywhere);
    assert_eq!(place("crates/model/Cargo.toml"), Place::Everywhere);
    assert_eq!(
        place("tests/e2e/src/bin/viewerime.rs"),
        Place::Script("viewerime")
    );
    assert_eq!(place("apps/website/public/index.html"), Place::Elsewhere);
    assert_eq!(place("docs/DEVELOPMENT.md"), Place::Elsewhere);
}

/// A glob that matches no file is a rename the map missed: the file's
/// changes would run the core tier instead of its own scripts.
#[test]
fn every_glob_matches_a_file() {
    fn walk(dir: &std::path::Path, root: &std::path::Path, files: &mut Vec<String>) {
        for entry in fs_err::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, root, files);
            } else if let Ok(rel) = path.strip_prefix(root) {
                files.push(rel.to_string_lossy().into_owned());
            }
        }
    }
    let root = crate::root();
    let mut files = Vec::new();
    for dir in ["apps/macos", "crates", "tests/e2e", "vendor"] {
        walk(&root.join(dir), root, &mut files);
    }
    for file in [
        "Cargo.toml",
        "Cargo.lock",
        "rust-toolchain.toml",
        ".cargo/config.toml",
    ] {
        if root.join(file).exists() {
            files.push(file.into());
        }
    }
    for (glob, _) in PATHS {
        assert!(
            files.iter().any(|f| matches(glob, f)),
            "{glob} in select/paths.rs matches no file"
        );
    }
}

/// Every Rust and Objective-C source file in the app and workspace crates
/// must map in `PATHS` so `--changed` picks the right areas instead of
/// silently falling back to the full core tier.
#[test]
fn every_source_file_is_mapped() {
    fn walk_sources(dir: &std::path::Path, root: &std::path::Path, files: &mut Vec<String>) {
        for entry in fs_err::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with('.'))
            {
                continue;
            }
            if path.is_dir() {
                walk_sources(&path, root, files);
            } else if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| matches!(ext, "rs" | "m" | "h"))
                && let Ok(rel) = path.strip_prefix(root)
            {
                files.push(rel.to_string_lossy().into_owned());
            }
        }
    }
    let root = crate::root();
    let mut files = Vec::new();
    for dir in [
        "apps/macos/src",
        "apps/macos/native",
        "apps/macos/tests",
        "crates/model/src",
        "crates/model/tests",
        "crates/mcp/src",
        "crates/colorsync/src",
        "crates/ui/src",
    ] {
        let path = root.join(dir);
        if path.is_dir() {
            walk_sources(&path, root, &mut files);
        }
    }
    files.sort();
    let unmapped: Vec<String> = files
        .into_iter()
        .filter(|f| place(f) == Place::Unmapped)
        .collect();
    assert!(
        unmapped.is_empty(),
        "unmapped source files in select/paths.rs (add them to PATHS): {unmapped:?}"
    );
}

#[test]
fn a_viewer_input_change_runs_the_viewer_and_input_method_scripts() {
    let picked = for_change(&["apps/macos/src/mac/viewer_input/mod.rs"]);
    assert_eq!(
        names(&picked.scripts),
        [
            "glow",
            "ime",
            "launchhere",
            "nativeclick",
            "oneclick",
            "reviewtyping",
            "takeover",
            "viewerchatlist",
            "viewerdrag",
            "viewerime",
            "viewerkey",
            "viewerpopup",
            "viewerqt",
            "viewerwetype"
        ]
    );
    assert_eq!(names(&picked.by_hand), ["run"]);
    assert_eq!(picked.notes, ["Areas changed: viewer-input, input-method."]);
}

#[test]
fn a_model_change_runs_its_area() {
    let picked = for_change(&["crates/model/src/arrangement/mod.rs"]);
    let displays: Vec<_> = SCRIPTS
        .iter()
        .filter(|s| s.covers(Displays) && s.tier != Tier::Manual)
        .map(|s| s.name)
        .collect();
    assert_eq!(names(&picked.scripts), displays);
    assert!(displays.contains(&"arrangement") && displays.contains(&"parksafe"));
    assert_eq!(names(&picked.by_hand), ["changecost", "timing"]);
}

#[test]
fn shared_claim_changes_cover_displays_and_windows() {
    for file in [
        "apps/macos/src/mac/claims.rs",
        "apps/macos/src/mac/claims/providers.rs",
        "crates/model/src/claims.rs",
    ] {
        assert_eq!(place(file), Place::Areas(vec![Displays, Windows]), "{file}");
    }
}

#[test]
fn a_change_outside_the_code_runs_nothing_and_says_so() {
    let picked = for_change(&["apps/website/public/index.html", "README.md"]);
    assert!(picked.scripts.is_empty() && picked.by_hand.is_empty());
    assert_eq!(
        picked.notes,
        [
            "2 changed files are not app or test code and need no script.",
            "No app or test code changed: nothing to run."
        ]
    );
}

#[test]
fn an_unmapped_app_file_runs_the_core_tier_and_says_so() {
    let picked = for_change(&["apps/macos/src/mac/brand_new.rs"]);
    assert_eq!(names(&picked.scripts), core());
    assert_eq!(
        picked.notes,
        ["apps/macos/src/mac/brand_new.rs maps to no area in select.rs: adding the core tier."]
    );
}

#[test]
fn code_that_cuts_across_areas_adds_the_core_tier_to_the_areas_scripts() {
    let picked = for_change(&[
        "apps/macos/src/ui/shell/mod.rs",
        "apps/macos/src/mac/update.rs",
    ]);
    assert_eq!(names(&picked.scripts), core());
    assert_eq!(names(&picked.by_hand), ["selfupdate"]);
    assert!(picked.notes.iter().any(|n| n.contains("cuts across areas")));

    let picked = for_change(&[
        "apps/macos/src/ui/shell/mod.rs",
        "apps/macos/src/ui/peek/mod.rs",
    ]);
    let got = names(&picked.scripts);
    assert!(got.contains(&"peekanim"), "an area's full script");
    assert!(got.contains(&"spares"), "a core script of another area");
}

/// The release area has only a manual script: the change still runs
/// something.
#[test]
fn an_area_the_suite_has_no_script_for_runs_the_core_tier() {
    let picked = for_change(&["apps/macos/scripts/bundle.sh"]);
    assert_eq!(names(&picked.scripts), core());
    assert_eq!(names(&picked.by_hand), ["selfupdate"]);
    assert!(picked.notes.iter().any(|n| n.contains("no script")));
}

#[test]
fn a_changed_script_runs_itself() {
    let picked = for_change(&["tests/e2e/src/bin/serials.rs"]);
    assert_eq!(names(&picked.scripts), ["serials"]);
    let picked = for_change(&["tests/e2e/src/bin/perf.rs"]);
    assert_eq!(names(&picked.scripts), core(), "a manual script alone");
    assert_eq!(names(&picked.by_hand), ["perf"]);
}

#[test]
fn an_area_and_a_tier_narrow_the_choice() {
    let all = select(&Wanted::default());
    assert_eq!(
        all.scripts.len(),
        SCRIPTS.iter().filter(|s| s.tier != Tier::Manual).count()
    );
    assert_eq!(all.scripts.len() + all.by_hand.len(), SCRIPTS.len());

    let peek = select(&Wanted {
        areas: vec![Peek],
        ..Wanted::default()
    });
    assert!(peek.scripts.iter().all(|s| s.covers(Peek)));
    assert_eq!(names(&peek.by_hand), ["run"]);

    let core_peek = select(&Wanted {
        areas: vec![Peek],
        tier: Some(Tier::Core),
        ..Wanted::default()
    });
    assert_eq!(
        names(&core_peek.scripts),
        ["peekhover", "phonesetup", "panelshadow"]
    );
    assert!(core_peek.by_hand.is_empty());

    let narrowed = select(&Wanted {
        changed: Some(vec!["apps/macos/src/mac/viewer_input/mod.rs".into()]),
        tier: Some(Tier::Core),
        ..Wanted::default()
    });
    assert_eq!(
        names(&narrowed.scripts),
        [
            "ime",
            "oneclick",
            "reviewtyping",
            "takeover",
            "viewerchatlist",
            "viewerime",
            "viewerpopup",
            "viewerqt",
            "viewerwetype"
        ]
    );
}

#[test]
fn hands_off_scripts_run_last_and_together() {
    let all = select(&Wanted::default());
    let order = ordered(&all.scripts);
    let first_hands_off = order.iter().position(|s| s.hands_off).unwrap();
    assert!(order[..first_hands_off].iter().all(|s| !s.hands_off));
    assert!(order[first_hands_off..].iter().all(|s| s.hands_off));
    // Within each group, 0-display scripts precede display-making scripts.
    let first_quiet_display = order[..first_hands_off]
        .iter()
        .position(|s| s.displays > 0)
        .unwrap();
    assert!(order[..first_quiet_display].iter().all(|s| s.displays == 0));
    assert!(
        order[first_quiet_display..first_hands_off]
            .iter()
            .all(|s| s.displays > 0)
    );
    let first_ho_display = order[first_hands_off..]
        .iter()
        .position(|s| s.displays > 0)
        .unwrap();
    assert!(
        order[first_hands_off..first_hands_off + first_ho_display]
            .iter()
            .all(|s| s.displays == 0)
    );
    assert!(
        order[first_hands_off + first_ho_display..]
            .iter()
            .all(|s| s.displays > 0)
    );
    assert_eq!(order.len(), all.scripts.len());
}

#[test]
fn while_you_work_keeps_only_quiet_scripts_and_reports_omitted_hands_off() {
    let picked = select(&Wanted {
        changed: Some(vec!["apps/macos/src/mac/viewer_input/mod.rs".into()]),
        while_you_work: true,
        ..Wanted::default()
    });
    assert!(picked.scripts.iter().all(|s| !s.hands_off));
    assert!(!picked.skipped_hands_off.is_empty());
    assert!(picked.skipped_hands_off.iter().all(|s| s.hands_off));
    assert!(
        picked
            .notes
            .iter()
            .any(|n| n.contains("--while-you-work") && n.contains("hands-off"))
    );

    // An area with only hands-off scripts reports them and leaves 0 to run.
    let ime_only = select(&Wanted {
        changed: Some(vec!["crates/model/src/ime.rs".into()]),
        while_you_work: true,
        ..Wanted::default()
    });
    assert!(ime_only.scripts.is_empty());
    assert_eq!(
        names(&ime_only.skipped_hands_off),
        ["glow", "ime", "viewerime", "viewerwetype"]
    );
}

fn walk_rust_files(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<String>) {
    for entry in fs_err::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'))
        {
            continue;
        }
        if path.is_dir() {
            walk_rust_files(&path, root, out);
        } else if path.extension().is_some_and(|ext| ext == "rs")
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// Reverse coverage contracts: critical runtime source files must resolve to
/// explicit areas (never silently falling back to `Everywhere`, which runs
/// only the Core tier) and select the Full-tier e2e scripts that exercise them.
const REVERSE_COVERAGE_CONTRACTS: &[(&str, &[&str])] = &[
    // Handover & transit return paths -> endhandover, endpanel.
    (
        "apps/macos/src/core/handover.rs",
        &[
            "endhandover",
            "endpanel",
            "handoverfront",
            "windowaccess",
            "transit",
            "requestcontrol",
            "helpanswers",
        ],
    ),
    (
        "apps/macos/src/core/handover/park.rs",
        &["endhandover", "transit", "windowaccess"],
    ),
    (
        "apps/macos/src/core/handover/panels.rs",
        &["endhandover", "endpanel", "transit"],
    ),
    ("crates/model/src/hosted_panel.rs", &["endpanel"]),
    (
        "apps/macos/src/control/agent/access/handover.rs",
        &[
            "endhandover",
            "handoverfront",
            "windowaccess",
            "requestwindow",
        ],
    ),
    (
        "apps/macos/src/ui/shell/handover.rs",
        &["endhandover", "handoverfront", "windowaccess"],
    ),
    (
        "apps/macos/src/ui/shell/transit.rs",
        &["endhandover", "transit", "transitdock"],
    ),
    (
        "crates/model/src/model/displays_handover.rs",
        &["endhandover", "handoverfront", "windowaccess"],
    ),
    (
        "crates/model/src/model/displays_transit.rs",
        &["endhandover", "transit", "transitdock"],
    ),
    // Launch settle & sibling launch paths -> launchagain, launchfront.
    (
        "apps/macos/src/control/agent/launch/settle.rs",
        &[
            "launchagain",
            "launchfront",
            "launchflash",
            "latewindow",
            "hiddenrecovery",
        ],
    ),
    (
        "apps/macos/src/control/agent/launch/execute.rs",
        &["launchagain", "launchfront", "webdrag"],
    ),
    (
        "apps/macos/src/control/agent/launch/open_window.rs",
        &["launchagain", "launchfront"],
    ),
    (
        "apps/macos/src/control/agent/launch/running.rs",
        &["launchagain", "launchfront", "webdrag"],
    ),
    (
        "apps/macos/src/control/agent/launch/watch.rs",
        &["launchagain", "launchfront", "latewindow"],
    ),
    (
        "apps/macos/src/control/agent/launch/shared_retry.rs",
        &[
            "launchagain",
            "launchfront",
            "agentbrowser",
            "sharedbrowser",
        ],
    ),
    (
        "apps/macos/src/mac/launch_front.rs",
        &["launchagain", "launchfront"],
    ),
    (
        "crates/model/src/launch/mod.rs",
        &["launchagain", "launchfront"],
    ),
    // Takeover, control-request & help-answer paths -> requestcontrol, helpanswers.
    (
        "apps/macos/src/control/agent/takeover.rs",
        &[
            "requestcontrol",
            "helpanswers",
            "helpcard",
            "takeover",
            "takeoverend",
            "reportissue",
        ],
    ),
    (
        "apps/macos/src/control/agent/wire/takeover.rs",
        &["requestcontrol", "helpanswers", "takeover"],
    ),
    (
        "apps/macos/src/control/agent/access/mod.rs",
        &[
            "requestcontrol",
            "helpanswers",
            "windowaccess",
            "endhandover",
        ],
    ),
    (
        "apps/macos/src/core/autonomy.rs",
        &[
            "requestcontrol",
            "helpanswers",
            "takeover",
            "takeoverend",
            "autowindow",
            "autoinput",
            "userscreens",
        ],
    ),
    (
        "apps/macos/src/ui/shell/requests.rs",
        &["requestcontrol", "helpanswers", "helpcard", "requestwindow"],
    ),
    (
        "apps/macos/src/control/phone/takeover.rs",
        &["phonescreen", "requestcontrol", "helpanswers"],
    ),
    // Adjacent split core, agent control, shell, and AX placement modules.
    (
        "apps/macos/src/core/phones.rs",
        &[
            "phonescreen",
            "phonesetup",
            "phoneviewer",
            "androidstream",
            "requestcontrol",
        ],
    ),
    (
        "apps/macos/src/core/lifecycle.rs",
        &[
            "endhandover",
            "endedreason",
            "endedaway",
            "takeover",
            "recording",
        ],
    ),
    (
        "apps/macos/src/core/repark.rs",
        &["parksafe", "parkside", "arrangement", "reopened"],
    ),
    (
        "apps/macos/src/core/spares.rs",
        &["spares", "sparewindow", "claims"],
    ),
    (
        "apps/macos/src/control/agent/windows/place.rs",
        &["placeheld", "placefront", "placesize", "endhandover"],
    ),
    (
        "apps/macos/src/control/agent/elements/act.rs",
        &["compactstate", "menuchoice", "selectvalue", "waitchange"],
    ),
    (
        "apps/macos/src/control/agent/input/keyboard_borrow.rs",
        &["ime", "viewerime", "keys", "inputqueue"],
    ),
    (
        "apps/macos/src/control/agent/queue/gestures.rs",
        &["inputqueue", "realdrag", "filedrag"],
    ),
    (
        "apps/macos/src/control/agent/screenshot.rs",
        &["agentshots", "barleak", "recording", "sound"],
    ),
    (
        "apps/macos/src/control/agent/user_display.rs",
        &["userscreens", "autonomysettings"],
    ),
    (
        "apps/macos/src/ui/shell/regather.rs",
        &["arrangement", "parksafe", "placeheld", "reopened"],
    ),
    (
        "apps/macos/src/ui/shell/regather/window.rs",
        &["arrangement", "parksafe", "placeheld", "reopened"],
    ),
    (
        "apps/macos/src/ui/shell/viewer_ops.rs",
        &["takeoverend", "viewerpicture", "oneclick"],
    ),
    (
        "apps/macos/src/ui/cards/help/phone.rs",
        &["phonescreen", "phonesetup", "helpanswers"],
    ),
    (
        "apps/macos/src/mac/ax/placement.rs",
        &["placesize", "placeheld", "launchfront", "compactstate"],
    ),
    (
        "apps/macos/src/mac/ax/placement/batch.rs",
        &["placesize", "placeheld", "launchfront", "compactstate"],
    ),
];

#[test]
fn reverse_coverage_contracts_hold() {
    let root = crate::root();
    for &(file, required) in REVERSE_COVERAGE_CONTRACTS {
        assert!(
            root.join(file).is_file(),
            "reverse-coverage contract file does not exist (update tests.rs if renamed): {file}"
        );
        assert!(
            matches!(place(file), Place::Areas(_)),
            "{file} must map to explicit areas in select/paths.rs, got {:?}",
            place(file)
        );
        let selected = names(&for_change(&[file]).scripts);
        for &script in required {
            let entry = find(script).unwrap_or_else(|| {
                panic!("reverse-coverage contract names unknown script {script:?} for {file}")
            });
            assert_ne!(
                entry.tier,
                Tier::Manual,
                "reverse-coverage contract for {file} requires manual script {script:?}"
            );
            assert!(
                selected.contains(&script),
                "{file} must select e2e script {script:?} (mapped to {:?})",
                place(file)
            );
        }
    }
}

/// Every file under critical split runtime directories keeps its required
/// reverse-coverage scripts even when new submodules are added later.
#[test]
fn critical_subdirectories_keep_reverse_coverage() {
    const DIR_CONTRACTS: &[(&str, &[&str])] = &[
        ("apps/macos/src/core/handover", &["endhandover"]),
        (
            "apps/macos/src/control/agent/launch",
            &["launchagain", "launchfront"],
        ),
        (
            "apps/macos/src/control/agent/access",
            &["endhandover", "requestcontrol", "helpanswers"],
        ),
    ];

    let root = crate::root();
    for &(dir, required) in DIR_CONTRACTS {
        let mut files = Vec::new();
        walk_rust_files(&root.join(dir), root, &mut files);
        assert!(!files.is_empty(), "expected Rust files under {dir}");
        for file in files {
            let selected = names(&for_change(&[&file]).scripts);
            for &script in required {
                assert!(
                    selected.contains(&script),
                    "{file} must select {script:?} (mapped to {:?})",
                    place(&file)
                );
            }
        }
    }
}

/// Splitting `foo.rs` into `foo.rs` + `foo/...` must not leave either side
/// falling back to `Everywhere`/`Unmapped` or disconnected from its sibling's areas.
#[test]
fn split_modules_do_not_drift_from_their_directory_globs() {
    let root = crate::root();
    for &(glob, areas) in PATHS {
        if areas.is_empty() {
            continue;
        }
        if let Some(stem) = glob.strip_suffix("/**") {
            let sibling = format!("{stem}.rs");
            if root.join(&sibling).is_file() {
                match place(&sibling) {
                    Place::Areas(got) => {
                        assert!(
                            areas.iter().any(|a| got.contains(a)),
                            "{sibling} shares no areas with {glob} ({areas:?}); got {got:?}"
                        );
                    }
                    other => panic!(
                        "{sibling} drifted from directory glob {glob} ({areas:?}): got {other:?}"
                    ),
                }
            }
        } else if let Some(stem) = glob.strip_suffix(".rs")
            && root.join(stem).is_dir()
        {
            let mut children = Vec::new();
            walk_rust_files(&root.join(stem), root, &mut children);
            for child in children {
                match place(&child) {
                    Place::Areas(got) => {
                        assert!(
                            areas.iter().any(|a| got.contains(a)),
                            "{child} shares no areas with {glob} ({areas:?}); got {got:?}"
                        );
                    }
                    other => panic!(
                        "{child} drifted from module file glob {glob} ({areas:?}): got {other:?}"
                    ),
                }
            }
        }
    }
}
