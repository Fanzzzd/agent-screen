//! Settings' wallpaper pictures reach an Agent Display: a built-in picture
//! becomes its desktop picture as macOS keeps it, from a copy named by its
//! content, which replaces an older copy of the same picture. Quick picks
//! end on the last one, and Default puts back Agent Screen's own picture.
//! The picks go through debugShow, as a click on a thumbnail makes them;
//! the Settings window stays closed.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e wallpapers

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use agent_screen_store::records::DesktopPicture;
use agent_screen_tests::{
    Control, check, e2e_eprintln, e2e_record, instance, json, open_stage, probe, put_back_record,
    run, sleep_ms, start_test_app, stop_test_app, support_dir,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    // The e2e instance keeps its own choice; put back what was there.
    let saved = e2e_record::<DesktopPicture>();
    let code = run(|| {
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test();
        stop_test_app();
        result
    });
    put_back_record(saved);
    code
}

fn asset(id: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../apps/macos/assets/wallpapers/{id}.png"))
}

/// The display's desktop picture once `fits` takes it, or the last one
/// seen after 10 s.
fn picture_when(id: u64, fits: impl Fn(&str) -> bool) -> String {
    let start = Instant::now();
    loop {
        let now = probe(&["picture", &id.to_string()]).unwrap_or_default();
        let now = now.trim().to_string();
        if fits(&now) || start.elapsed() > Duration::from_secs(10) {
            return now;
        }
        sleep_ms(200);
    }
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    open_stage(&control)?;
    let display = control.call(
        "createDisplay",
        json!({ "sessionKey": "wallpapers", "title": "wallpapers", "width": 1280, "height": 800 }),
    )?;
    let id = display["displayId"].as_u64().context("display id")?;
    let show = |surface: &str| control.call("debugShow", json!({ "surface": surface }));

    show("wallpaper-default")?;
    let own = picture_when(id, |p| p.contains("/Display Pictures/"));
    check(
        "a new display wears Agent Screen's own picture",
        own.contains("/Display Pictures/"),
        format!("display {id} shows {own:?}"),
    );

    // An older copy of Paper, as an earlier version's artwork left it, in
    // the e2e instance's own folder: the user's app has another.
    let copies = support_dir().join("Wallpapers e2e");
    std::fs::create_dir_all(&copies)?;
    for entry in std::fs::read_dir(&copies)?.flatten() {
        if entry.file_name().to_string_lossy().starts_with("paper-") {
            std::fs::remove_file(entry.path())?;
        }
    }
    let stale = copies.join("paper-0000000000000000.png");
    std::fs::write(&stale, b"old artwork")?;

    show("wallpaper-paper")?;
    let paper = picture_when(id, |p| p.contains("/Wallpapers e2e/paper-"));
    check(
        "Paper becomes the display's desktop picture",
        paper.contains("/Wallpapers e2e/paper-"),
        format!("display {id} shows {paper:?}"),
    );
    let same = std::fs::read(&paper).ok() == std::fs::read(asset("paper")).ok();
    check(
        "the picture shown is Paper's artwork, byte for byte",
        same,
        format!("{paper} against {}", asset("paper").display()),
    );
    check(
        "the older copy of Paper is gone",
        !stale.exists(),
        format!("{} still there", stale.display()),
    );

    // Quick picks: the display ends on the last.
    for surface in ["wallpaper-mist", "wallpaper-amber", "wallpaper-sky"] {
        show(surface)?;
        sleep_ms(60);
    }
    let sky = picture_when(id, |p| p.contains("/Wallpapers e2e/sky-"));
    check(
        "after quick picks the display wears the last one",
        sky.contains("/Wallpapers e2e/sky-"),
        format!("display {id} shows {sky:?}"),
    );
    sleep_ms(1000);
    let settled = picture_when(id, |_| true);
    check(
        "and keeps it",
        settled == sky,
        format!("{sky:?}, then {settled:?}"),
    );

    show("wallpaper-default")?;
    let back = picture_when(id, |p| p.contains("/Display Pictures/"));
    check(
        "Default puts back Agent Screen's own picture",
        back.contains("/Display Pictures/"),
        format!("display {id} shows {back:?}"),
    );
    show("wallpaper-mist")?;
    let accepted = show("wallpaper-nonesuch").is_ok();
    let stored = e2e_record::<DesktopPicture>()
        .map(|p| p.0)
        .unwrap_or_default();
    check(
        "an unknown picture is refused and changes nothing",
        !accepted && stored.trim() == "mist",
        format!("debugShow accepted it: {accepted}; stored {stored:?}"),
    );
    show("wallpaper-default")?;
    control.call(
        "endDisplay",
        json!({ "sessionKey": "wallpapers", "displayId": id }),
    )?;
    Ok(())
}
