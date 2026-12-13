//! Pictures of the app's cards, Settings and the Displays window, each in
//! English and Chinese, light and dark, for review and for `shotdiff`.
//! One stage display holds them all, out of your sight: the app switches
//! its language and appearance in place (`debugLocale`, `debugAppearance`)
//! and captures the stage itself (`debugSnapshot`), so the script needs no
//! Screen Recording grant and the app never restarts. The stage shows a
//! built-in wallpaper, so the cards' glass blurs the same picture every run.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e shots -- [--list] [--out DIR] [--only ID,ID]
//!
//! Writes `DIR/<id>.<lang>.<appearance>.png` and, once every picture and
//! every check passed, `DIR/manifest.json` (the commit, the macOS build,
//! the scale and each file's sha256 and size). Before it starts, it
//! removes only what an earlier run wrote there: files named as above and
//! the manifest. DIR is target/e2e/shots unless given. Takes
//! /tmp/agent-screen-e2e.lock for the run (`AGENTSCREEN_E2E_LOCKED=1`
//! when a caller holds it). Makes 1 display.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_screen_tests::visual::{self, APPEARANCES, Entry, LANGS, Manifest, Shot};
use agent_screen_tests::{
    Control, Value, check, e2e_eprintln, e2e_println, failed, hold_e2e_lock, instance, json,
    open_stage, out, root, run, sh, start_test_app, stop_test_app,
};
use anyhow::{Context, Result, bail};
use base64::Engine;

struct Args {
    list: bool,
    out: PathBuf,
    only: Option<String>,
}

fn parse(args: &[String]) -> Result<Args> {
    let mut parsed = Args {
        list: false,
        out: out().join("shots"),
        only: None,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--list" => parsed.list = true,
            "--out" => parsed.out = PathBuf::from(value()?),
            "--only" => parsed.only = Some(value()?.clone()),
            other => {
                bail!("unknown argument {other}; usage: shots [--list] [--out DIR] [--only ID,ID]")
            }
        }
    }
    Ok(parsed)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse(&args) {
        Ok(args) => args,
        Err(e) => {
            e2e_eprintln!("{e:#}");
            return ExitCode::from(2);
        }
    };
    let shots = match visual::select(args.only.as_deref()) {
        Ok(shots) => shots,
        Err(e) => {
            e2e_eprintln!("{e:#}");
            return ExitCode::from(2);
        }
    };
    if args.list {
        for s in &shots {
            let steps: Vec<&str> = s.steps.iter().map(|(surface, _)| *surface).collect();
            e2e_println!("{:<26} {}", s.id, steps.join(", "));
        }
        e2e_println!(
            "{} shots, {} pictures each",
            shots.len(),
            LANGS.len() * APPEARANCES.len()
        );
        return ExitCode::SUCCESS;
    }
    if instance().as_deref() != Some("e2e") {
        e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    // One run of the e2e app at a time, before touching it or its wallpaper.
    let _lock = match hold_e2e_lock() {
        Ok(lock) => lock,
        Err(e) => {
            e2e_eprintln!("{e:#}");
            return ExitCode::FAILURE;
        }
    };
    // The e2e instance keeps its wallpaper choice; put back what was there.
    let choice = support().join("desktop-picture-e2e.txt");
    let saved = std::fs::read(&choice).ok();
    let mut made = None;
    let code = run(|| {
        clean(&args.out)?;
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test(&shots, &args.out);
        stop_test_app();
        made = Some(result?);
        Ok(())
    });
    match saved {
        Some(bytes) => {
            std::fs::write(&choice, bytes).ok();
        }
        None => {
            std::fs::remove_file(&choice).ok();
        }
    }
    // The manifest says the folder is whole: only once every check passed,
    // the sightings of the user's screen included.
    match made {
        Some(manifest) if failed() == 0 => match manifest.write(&args.out) {
            Ok(()) => {
                e2e_println!(
                    "     {} pictures and manifest.json in {}",
                    manifest.files.len(),
                    args.out.display()
                );
                code
            }
            Err(e) => {
                e2e_eprintln!("manifest.json: {e:#}");
                ExitCode::FAILURE
            }
        },
        _ => {
            e2e_println!(
                "     no manifest.json in {}: the run didn't pass",
                args.out.display()
            );
            code
        }
    }
}

/// Remove what an earlier run wrote in `dir`: the files of catalog shots
/// (`visual::is_catalog_file`) and the manifest. Anything else there
/// stays, shot-shaped PNGs outside the catalog included.
fn clean(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let listed: Vec<String> = Manifest::read(dir)
        .map(|m| m.files.into_keys().collect())
        .unwrap_or_default();
    let mut gone: Vec<String> = visual::png_files(dir)?
        .into_iter()
        .filter(|f| visual::is_catalog_file(f))
        .collect();
    gone.extend(listed.into_iter().filter(|f| visual::is_catalog_file(f)));
    gone.push("manifest.json".into());
    for name in gone {
        match std::fs::remove_file(dir.join(&name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("remove {name}")),
        }
    }
    Ok(())
}

fn support() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join("Library/Application Support/Agent Screen")
}

/// Take every shot into `dir`; the manifest of what it wrote, for `main`
/// to write once the run passed.
fn test(shots: &[Shot], dir: &Path) -> Result<Manifest> {
    let control = Control::connect()?;
    // Before the stage exists, so it starts with the picture.
    control.call("debugShow", json!({ "surface": "wallpaper-default" }))?;
    let stage = open_stage(&control)?;
    // A control method on the stage display, as the stage's session.
    let call = |method: &str, extra: &Value| -> Result<Value> {
        let mut params = json!({ "sessionKey": "stage", "displayId": stage });
        if let (Some(params), Some(extra)) = (params.as_object_mut(), extra.as_object()) {
            params.extend(extra.clone());
        }
        control.call(method, params)
    };
    let show = |surface: &str, extra: &Value| -> Result<Value> {
        let mut params = json!({ "surface": surface });
        if let (Some(params), Some(extra)) = (params.as_object_mut(), extra.as_object()) {
            params.extend(extra.clone());
        }
        call("debugShow", &params)
    };
    let mut files = BTreeMap::new();
    let mut by_variant: BTreeMap<(String, &str, &str), String> = BTreeMap::new();
    let result = (|| -> Result<()> {
        for lang in LANGS {
            control.call("debugLocale", json!({ "lang": lang }))?;
            for appearance in APPEARANCES {
                let set = control.call("debugAppearance", json!({ "appearance": appearance }))?;
                check(
                    &format!("{lang} {appearance}: every open window draws {appearance}"),
                    set["dark"] == (appearance == "dark") && set["stale"] == 0,
                    set.to_string(),
                );
                for s in shots {
                    let name = visual::file_name(s.id, lang, appearance);
                    // Closes every window the shot before left.
                    control.call("debugLocale", json!({ "lang": lang }))?;
                    let mut shown = Ok(());
                    for (surface, extra) in &s.steps {
                        if let Err(e) = show(surface, extra) {
                            shown = Err(e.context(format!("debugShow {surface}")));
                            break;
                        }
                    }
                    let snapshot = shown.and_then(|()| {
                        control.call("debugSnapshot", json!({ "displayId": stage }))
                    });
                    for (method, params) in &s.reset {
                        call(method, params).ok();
                    }
                    let snapshot = match snapshot {
                        Ok(snapshot) => snapshot,
                        Err(e) => {
                            check(&name, false, format!("{e:#}"));
                            continue;
                        }
                    };
                    let data = base64::engine::general_purpose::STANDARD
                        .decode(snapshot["data"].as_str().unwrap_or_default())?;
                    std::fs::write(dir.join(&name), &data)?;
                    let (width, height) = (
                        u32::try_from(snapshot["width"].as_u64().unwrap_or(0))?,
                        u32::try_from(snapshot["height"].as_u64().unwrap_or(0))?,
                    );
                    check(
                        &name,
                        width > 0
                            && height > 0
                            && snapshot["scale"] == 2.0
                            && snapshot["lang"] == lang
                            && snapshot["appearance"] == appearance,
                        format!(
                            "{width}×{height} px, frame {}, windows {}",
                            snapshot["frame"], snapshot["windows"]
                        ),
                    );
                    files.insert(
                        name,
                        Entry {
                            sha256: String::new(),
                            width,
                            height,
                        },
                    );
                    by_variant.insert(
                        (s.id.to_string(), lang, appearance),
                        visual::file_name(s.id, lang, appearance),
                    );
                }
            }
        }
        Ok(())
    })();
    control
        .call("debugAppearance", json!({ "appearance": "system" }))
        .ok();
    control.call("debugLocale", json!({ "lang": "en" })).ok();
    control
        .call(
            "endDisplay",
            json!({ "sessionKey": "stage", "displayId": stage }),
        )
        .ok();
    result?;

    let manifest = build_manifest(files, dir)?;
    check_variants_differ(shots, &by_variant, &manifest);
    Ok(manifest)
}

/// Each language and each appearance shows in the picture.
fn check_variants_differ(
    shots: &[Shot],
    by_variant: &BTreeMap<(String, &str, &str), String>,
    manifest: &Manifest,
) {
    let sha = |id: &str, lang: &str, appearance: &str| {
        by_variant
            .get(&(id.to_string(), lang, appearance))
            .and_then(|f| manifest.files.get(f))
            .map(|e| e.sha256.clone())
    };
    for s in shots {
        let all: Vec<Option<String>> = LANGS
            .iter()
            .flat_map(|l| APPEARANCES.iter().map(move |a| (*l, *a)))
            .map(|(l, a)| sha(s.id, l, a))
            .collect();
        if all.iter().any(Option::is_none) {
            continue;
        }
        let languages = APPEARANCES
            .iter()
            .all(|a| sha(s.id, LANGS[0], a) != sha(s.id, LANGS[1], a));
        let appearances = LANGS
            .iter()
            .all(|l| sha(s.id, l, APPEARANCES[0]) != sha(s.id, l, APPEARANCES[1]));
        check(
            &format!("{}: English differs from Chinese, light from dark", s.id),
            languages && appearances,
            format!("languages differ {languages}, appearances differ {appearances}"),
        );
    }
}

/// Hash every written shot and stamp the manifest with the commit and macOS build.
fn build_manifest(mut files: BTreeMap<String, Entry>, dir: &Path) -> Result<Manifest> {
    for (name, entry) in &mut files {
        entry.sha256 = visual::sha256_hex(&std::fs::read(dir.join(name))?);
    }
    let manifest = Manifest {
        sha: sh(
            "git",
            &["-C", &root().to_string_lossy(), "rev-parse", "HEAD"],
        )?
        .trim()
        .to_string(),
        macos_build: sh("/usr/bin/sw_vers", &["-buildVersion"])?
            .trim()
            .to_string(),
        scale: 2.0,
        files,
    };
    Ok(manifest)
}
