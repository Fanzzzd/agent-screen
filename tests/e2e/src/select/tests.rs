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
