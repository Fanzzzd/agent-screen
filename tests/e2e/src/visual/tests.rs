use super::*;

fn image(width: u32, height: u32, fill: [u8; 4]) -> Image {
    Image {
        width,
        height,
        rgba: fill.repeat((width * height) as usize),
    }
}

#[test]
fn the_catalog_has_sixteen_or_more_unique_shots() {
    let all = catalog();
    assert!(all.len() >= 16, "{}", all.len());
    let mut ids: Vec<&str> = all.iter().map(|s| s.id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), all.len(), "an id is listed twice");
    for s in &all {
        assert!(!s.steps.is_empty(), "{} has no steps", s.id);
        assert!(
            !s.id.contains('.'),
            "{}: a dot would break file names",
            s.id
        );
    }
}

#[test]
fn only_picks_in_catalog_order_and_refuses_unknown_ids() {
    let picked = select(Some("displays-ok, update-card")).unwrap();
    let ids: Vec<&str> = picked.iter().map(|s| s.id).collect();
    assert_eq!(ids, ["update-card", "displays-ok"]);
    assert!(select(Some("peek")).is_err());
    assert_eq!(select(None).unwrap().len(), catalog().len());
}

#[test]
fn file_names_carry_the_variant_and_give_back_the_id() {
    let name = file_name("setup-wizard-1", "zh", "dark");
    assert_eq!(name, "setup-wizard-1.zh.dark.png");
    assert_eq!(shot_id(&name), "setup-wizard-1");
}

#[test]
fn pixels_count_as_changed_past_the_tolerance_or_off_canvas() {
    let a = image(2, 2, [100, 100, 100, 255]);
    let mut b = a.clone();
    b.rgba[0] = 100 + CHANNEL_TOLERANCE;
    assert_eq!(diff(&a, &b).changed, 0);
    b.rgba[4] = 100 + CHANNEL_TOLERANCE + 1;
    let d = diff(&a, &b);
    assert_eq!((d.changed, d.total), (1, 4));
    assert_eq!(&d.highlight.rgba[4..8], &[255, 0, 0, 255]);
    let wider = image(3, 2, [100, 100, 100, 255]);
    assert_eq!(diff(&a, &wider).changed, 2);
    assert_eq!(status(0, 0), Status::Same);
    assert_eq!(status(5, 4), Status::Changed);
}

#[test]
fn a_png_round_trips() {
    let a = image(3, 1, [1, 2, 3, 4]);
    assert_eq!(Image::decode(&a.encode().unwrap()).unwrap(), a);
}

#[test]
fn runs_on_other_macos_builds_or_scales_do_not_compare() {
    let a = Manifest {
        macos_build: "25C56".into(),
        scale: 2.0,
        ..Manifest::default()
    };
    assert_eq!(a.incomparable(&a.clone()), None);
    let other = Manifest {
        macos_build: "25D5".into(),
        ..a.clone()
    };
    assert!(
        a.incomparable(&other)
            .unwrap()
            .contains("macOS builds differ")
    );
    let one_x = Manifest {
        scale: 1.0,
        ..a.clone()
    };
    assert!(a.incomparable(&one_x).unwrap().contains("scales differ"));
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir =
        std::env::temp_dir().join(format!("agent-screen-visual-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn manifest_of(dir: &Path, files: &[(&str, &[u8])]) -> Manifest {
    let mut manifest = Manifest {
        macos_build: "25C56".into(),
        scale: 2.0,
        ..Manifest::default()
    };
    for (name, bytes) in files {
        std::fs::write(dir.join(name), bytes).unwrap();
        manifest.files.insert(
            name.to_string(),
            Entry {
                sha256: sha256_hex(bytes),
                width: 1,
                height: 1,
            },
        );
    }
    manifest
}

#[test]
fn only_catalog_shaped_names_are_shot_files() {
    assert!(is_shot_file("update-card.en.light.png"));
    assert!(is_shot_file("setup-wizard-1.zh.dark.png"));
    for name in [
        "update-card.png",
        "update-card.fr.light.png",
        "update-card.en.dim.png",
        "screenshot.png",
        "a.b.en.light.png",
        ".en.light.png",
        "../x.en.light.png",
        "update-card.en.light.jpg",
    ] {
        assert!(!is_shot_file(name), "{name}");
    }
    assert!(is_catalog_file("update-card.en.light.png"));
    assert!(is_catalog_file("displays-mirror.zh.dark.png"));
    assert!(!is_catalog_file("not-a-shot.en.light.png"));
    assert!(!is_catalog_file("mine.zh.dark.png"));
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn a_manifest_verifies_every_listed_file_and_refuses_unlisted_pngs() {
    let dir = temp_dir("verify");
    let manifest = manifest_of(
        &dir,
        &[("a.en.light.png", b"one"), ("a.en.dark.png", b"two")],
    );
    // Files that aren't PNGs aren't the run's business.
    std::fs::write(dir.join("notes.txt"), b"mine").unwrap();
    manifest.write(&dir).unwrap();
    let read = Manifest::read(&dir).unwrap();
    assert_eq!(read, manifest);
    read.verify(&dir).unwrap();
    assert_eq!(
        png_files(&dir).unwrap(),
        ["a.en.dark.png", "a.en.light.png"]
    );
    // No temporary file is left beside it.
    let left: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("partial"))
        .collect();
    assert!(left.is_empty(), "{left:?}");

    // A corrupted picture.
    std::fs::write(dir.join("a.en.dark.png"), b"changed").unwrap();
    let e = read.verify(&dir).unwrap_err().to_string();
    assert!(e.contains("a.en.dark.png: sha256"), "{e}");
    // A missing one.
    std::fs::remove_file(dir.join("a.en.dark.png")).unwrap();
    let e = read.verify(&dir).unwrap_err().to_string();
    assert!(e.contains("a.en.dark.png:"), "{e}");
    // One on disk the manifest doesn't list.
    let dir2 = temp_dir("verify-extra");
    let m2 = manifest_of(&dir2, &[("a.en.light.png", b"one")]);
    std::fs::write(dir2.join("b.en.light.png"), b"stray").unwrap();
    let e = m2.verify(&dir2).unwrap_err().to_string();
    assert!(
        e.contains("b.en.light.png: on disk but not in the manifest"),
        "{e}"
    );
    // Any other PNG, shot-shaped or not.
    let dir3 = temp_dir("verify-extra-png");
    let m4 = manifest_of(&dir3, &[("a.en.light.png", b"one")]);
    m4.verify(&dir3).unwrap();
    std::fs::write(dir3.join("extra.png"), b"stray").unwrap();
    let e = m4.verify(&dir3).unwrap_err().to_string();
    assert!(
        e.contains("extra.png: on disk but not in the manifest"),
        "{e}"
    );
    let _ = std::fs::remove_dir_all(&dir3);
    // A name that could reach outside the folder.
    let mut m3 = m2;
    m3.files
        .insert("../x.en.light.png".into(), Entry::default());
    assert!(
        m3.verify(&dir2)
            .unwrap_err()
            .to_string()
            .contains("not a shot file name")
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

fn row(file: &str, status: Status) -> Row {
    Row {
        file: file.into(),
        status,
        changed_pixels: 12,
        total_pixels: 100,
        diff: None,
    }
}

#[test]
fn the_pr_section_shows_before_and_after_in_three_columns() {
    let rows = [
        row("a.en.light.png", Status::Same),
        row("b.en.light.png", Status::Changed),
        row("c.zh.dark.png", Status::New),
        row("d.en.dark.png", Status::Removed),
    ];
    let section = pr_section(&rows, "0123456789abc", "fedcba9876543");
    let md = &section.markdown;
    assert!(md.starts_with("<!-- visual:begin -->\n"), "{md}");
    assert!(md.ends_with("<!-- visual:end -->\n"), "{md}");
    assert!(md.contains("\n| Surface | Before | After |\n| --- | --- | --- |\n"));
    assert!(md.contains(
        "\n| b.en.light (12 px) | ![before](./before/b.en.light.png) | ![after](./after/b.en.light.png) |\n"
    ));
    assert!(md.contains("\n| c.zh.dark | new | ![after](./after/c.zh.dark.png) |\n"));
    assert!(!md.contains("a.en.light"));
    // The removed picture is under the table, after a blank line.
    assert!(md.contains("|\n\nRemoved: `d.en.dark.png`."), "{md}");
    assert!(md.contains("from 012345678 to fedcba987"));
    assert!(!md.contains("Visual-exempt"));
    assert_eq!(
        section.attachments,
        [
            "before/b.en.light.png",
            "after/b.en.light.png",
            "after/c.zh.dark.png"
        ]
    );
    // Every table row has exactly three cells.
    for line in md.lines().filter(|l| l.starts_with('|')) {
        assert_eq!(line.matches('|').count(), 4, "{line}");
    }
}

#[test]
fn the_pr_section_is_exempt_when_nothing_changed() {
    let rows = [
        row("a.en.light.png", Status::Same),
        row("a.en.dark.png", Status::Same),
    ];
    let section = pr_section(&rows, "base", "head");
    assert_eq!(
        section.markdown,
        "<!-- visual:begin -->\nVisual-exempt: pr-visual.sh verified 2 visual snapshots with 0 pixel differences\n<!-- visual:end -->\n"
    );
    assert!(section.attachments.is_empty());
    let removed = pr_section(&[row("a.en.light.png", Status::Removed)], "b", "h");
    assert!(removed.markdown.contains("\nVisual-exempt: pr-visual.sh verified 1 visual snapshots: no surface changed or was added, 1 removed\n"));
    assert!(!removed.markdown.contains("| Surface |"));
}

#[test]
fn the_pr_section_attaches_at_most_fifty_pictures() {
    let rows: Vec<Row> = (0..30)
        .map(|i| row(&format!("s{i:02}.en.light.png"), Status::Changed))
        .chain([row("n.en.light.png", Status::New)])
        .collect();
    let section = pr_section(&rows, "b", "h");
    assert_eq!(section.attachments.len(), MAX_ATTACHMENTS);
    let shown = section
        .markdown
        .lines()
        .filter(|l| l.starts_with("| s"))
        .count();
    assert_eq!(shown, 25);
    assert!(
        section
            .markdown
            .contains("\n6 more changed or new, past the 50 pictures")
    );
}

#[test]
fn the_report_lists_what_isnt_the_same() {
    let row = |file: &str, status, diff: Option<&str>| Row {
        file: file.into(),
        status,
        changed_pixels: 12,
        total_pixels: 100,
        diff: diff.map(String::from),
    };
    let rows = [
        row("a.en.light.png", Status::Same, None),
        row(
            "b.en.light.png",
            Status::Changed,
            Some("diff/b.en.light.png"),
        ),
        row("c.en.light.png", Status::New, None),
    ];
    let text = report_markdown(&rows, "base", "head");
    assert!(text.contains("1 changed, 1 new, 0 removed, 1 same"));
    assert!(text.contains("| Surface | Before | After |"));
    assert!(text.contains(
        "| b.en.light.png | ![](base/b.en.light.png) | ![](head/b.en.light.png) | ![](diff/b.en.light.png) 12 px |"
    ));
    assert!(text.contains("| c.en.light.png | (none) |"));
    assert!(!text.contains("a.en.light.png"));
    assert!(report_markdown(&rows[..1], "b", "h").contains("No picture changed."));
}
