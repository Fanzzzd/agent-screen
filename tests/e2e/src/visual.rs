//! Visual snapshots: the catalog of surfaces `shots` captures on one stage
//! display, the manifest it writes beside the pictures, and the pixel
//! comparison `shotdiff` makes between two runs. The app knows no catalog:
//! each shot is the `debugShow` steps that put it up with made-up data,
//! and `debugSnapshot` captures whatever Agent Screen shows on the stage.
//!
//! A file is `<id>.<lang>.<appearance>.png`; every shot is taken in each
//! language of `LANGS` and each appearance of `APPEARANCES`.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const LANGS: [&str; 2] = ["en", "zh"];
pub const APPEARANCES: [&str; 2] = ["light", "dark"];

/// A channel that moved by more than this between two pictures marks its
/// pixel changed: below it lie dithering and color-matching noise.
pub const CHANNEL_TOLERANCE: u8 = 8;

/// One surface, put up with made-up data so every run shows the same.
pub struct Shot {
    pub id: &'static str,
    /// `debugShow` surfaces and their extra arguments, in order. Each goes
    /// to the stage display, as the stage's session.
    pub steps: Vec<(&'static str, Value)>,
    /// Control methods and their arguments that put back state the steps
    /// left in the app, past what closing every window does: a request
    /// answered, a confirmation cancelled. Each goes to the stage display,
    /// as the stage's session.
    pub reset: Vec<(&'static str, Value)>,
    /// Changed pixels `shotdiff` still counts as the same picture.
    pub threshold: u64,
}

fn shot(id: &'static str, steps: &[&'static str], reset: &[&'static str]) -> Shot {
    Shot {
        id,
        steps: steps.iter().map(|s| (*s, json!({}))).collect(),
        reset: reset
            .iter()
            .map(|s| ("debugShow", json!({ "surface": s })))
            .collect(),
        threshold: 0,
    }
}

/// Every shot, in the order `shots` takes them. Version 1: cards,
/// Settings and the Displays window with made-up data. Surfaces that show
/// live state (Peek, Permissions, Add Device) wait for a fake of their own.
pub fn catalog() -> Vec<Shot> {
    vec![
        shot("spaces-card", &["spaces-card"], &["spaces-card-later"]),
        shot("update-card", &["update-card"], &["update-card-later"]),
        shot("crash-card", &["crash-card"], &["crash-card-dismiss"]),
        shot("report-card", &["report-card"], &["report-card-later"]),
        shot("resumed-card", &["resumed-card"], &["resumed-ok"]),
        // YOLO back on after an update restart (ADR 0037), as a preview
        // that leaves the e2e instance's mode alone.
        shot(
            "yolo-resumed-card",
            &["yolo-resumed-card"],
            &["yolo-resumed-ok"],
        ),
        Shot {
            id: "window-request",
            steps: vec![(
                "window-request",
                json!({ "app": "TextEdit", "title": "Notes.txt" }),
            )],
            reset: vec![("debugShow", json!({ "surface": "card-keep" }))],
            threshold: 0,
        },
        Shot {
            id: "input-queue",
            steps: vec![("input-queue", json!({}))],
            // The declined request stays until the session is done with
            // the queue, and the next preview would wait behind it.
            reset: vec![
                ("debugShow", json!({ "surface": "input-queue-decline" })),
                ("inputQueue", json!({ "action": "done" })),
            ],
            // The card's thumbnail shows the stage, its menu bar clock
            // included: up to 384 pixels moved between two runs.
            threshold: 600,
        },
        shot("setup-wizard-1", &["setup-wizard-1"], &[]),
        shot("setup-wizard-2", &["setup-wizard-2"], &[]),
        shot("setup-wizard-3", &["setup-wizard-3"], &[]),
        shot("setup-pane-autonomy", &["setup-pane-autonomy"], &[]),
        // The line launch shows after it reset a setting whose seal
        // didn't check (ADR 0036).
        shot(
            "setup-pane-autonomy-seal-reset",
            &["setup-pane-autonomy-seal-reset"],
            &["setup-pane-autonomy"],
        ),
        shot("setup-pane-displays", &["setup-pane-displays"], &[]),
        // With an update as if downloaded, which never installs: the
        // update-card shot's made-up update installs on a timer.
        shot("setup-pane-updates", &["setup-update-pending"], &[]),
        shot(
            "autonomy-yolo",
            &["autonomy-yolo"],
            &["autonomy-yolo-cancel"],
        ),
        shot(
            "autonomy-unrestricted-on",
            &["autonomy-unrestricted-on"],
            &["autonomy-unrestricted-cancel"],
        ),
        shot("displays-ok", &["displays-ok"], &[]),
        shot("displays-multi", &["displays-multi"], &[]),
        shot("displays-mirror", &["displays-mirror"], &[]),
    ]
}

/// The shots `--only` names, comma-separated, in catalog order; all of
/// them for `None`. Err names an id the catalog lacks.
pub fn select(only: Option<&str>) -> Result<Vec<Shot>> {
    let all = catalog();
    let Some(only) = only else {
        return Ok(all);
    };
    let wanted: Vec<&str> = only
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    for id in &wanted {
        if !all.iter().any(|s| s.id == *id) {
            bail!("no shot {id}; `shots -- --list` lists them");
        }
    }
    Ok(all.into_iter().filter(|s| wanted.contains(&s.id)).collect())
}

/// `<id>.<lang>.<appearance>.png`.
pub fn file_name(id: &str, lang: &str, appearance: &str) -> String {
    format!("{id}.{lang}.{appearance}.png")
}

/// The shot id a file name starts with, for a name `file_name` made.
pub fn shot_id(file: &str) -> &str {
    file.split('.').next().unwrap_or(file)
}

/// Whether `name` is one `file_name` could make: `<id>.<lang>.<appearance>.png`
/// with a language of `LANGS` and an appearance of `APPEARANCES`. The only
/// PNGs `shots` writes or `shotdiff` reads in a folder.
pub fn is_shot_file(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".png") else {
        return false;
    };
    let parts: Vec<&str> = stem.split('.').collect();
    let [id, lang, appearance] = parts[..] else {
        return false;
    };
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && LANGS.contains(&lang)
        && APPEARANCES.contains(&appearance)
}

/// Whether `name` is a shot file of a shot in `catalog()`, in one of its
/// languages and appearances: the only PNGs `shots` removes from `--out`.
pub fn is_catalog_file(name: &str) -> bool {
    is_shot_file(name) && catalog().iter().any(|s| s.id == shot_id(name))
}

/// The sha256 of `bytes`, in lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What `shots` writes beside the pictures as `manifest.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// The commit the app was built from.
    pub sha: String,
    /// `sw_vers -buildVersion`: macOS draws glass and text differently
    /// from one build to the next.
    pub macos_build: String,
    /// Pixels per point.
    pub scale: f64,
    pub files: BTreeMap<String, Entry>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub sha256: String,
    pub width: u32,
    pub height: u32,
}

impl Manifest {
    pub fn read(dir: &Path) -> Result<Manifest> {
        let path = dir.join("manifest.json");
        let text =
            std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))
    }

    /// Write `manifest.json` whole or not at all: a temporary file, then
    /// a rename over the old one.
    pub fn write(&self, dir: &Path) -> Result<()> {
        let path = dir.join("manifest.json");
        let partial = dir.join(format!(".manifest.json.{}.partial", std::process::id()));
        std::fs::write(&partial, serde_json::to_string_pretty(self)? + "\n")
            .with_context(|| format!("write {}", partial.display()))?;
        std::fs::rename(&partial, &path).with_context(|| {
            let _ = std::fs::remove_file(&partial);
            format!("rename {} to {}", partial.display(), path.display())
        })
    }

    /// Err unless every file the manifest lists is a shot file in `dir`
    /// with the recorded sha256, and every PNG in `dir` is listed: a run
    /// cut short, a picture changed after or one dropped in later leaves
    /// no rows to trust.
    pub fn verify(&self, dir: &Path) -> Result<()> {
        let mut problems = Vec::new();
        for (name, entry) in &self.files {
            if !is_shot_file(name) {
                problems.push(format!("{name}: not a shot file name"));
                continue;
            }
            match std::fs::read(dir.join(name)) {
                Ok(bytes) => {
                    let sum = sha256_hex(&bytes);
                    if sum != entry.sha256 {
                        problems.push(format!(
                            "{name}: sha256 {sum}, the manifest says {}",
                            entry.sha256
                        ));
                    }
                }
                Err(e) => problems.push(format!("{name}: {e}")),
            }
        }
        for name in png_files(dir)? {
            if !self.files.contains_key(&name) {
                problems.push(format!("{name}: on disk but not in the manifest"));
            }
        }
        if !problems.is_empty() {
            bail!(
                "{} doesn't match its manifest.json:\n  {}",
                dir.display(),
                problems.join("\n  ")
            );
        }
        Ok(())
    }

    /// Why two runs' pictures can't be compared pixel for pixel, if so.
    pub fn incomparable(&self, other: &Manifest) -> Option<String> {
        if self.macos_build != other.macos_build {
            return Some(format!(
                "macOS builds differ ({} and {}): take both on one Mac",
                self.macos_build, other.macos_build
            ));
        }
        if self.scale != other.scale {
            return Some(format!(
                "scales differ ({} and {})",
                self.scale, other.scale
            ));
        }
        None
    }
}

/// Every top-level `*.png` in `dir`, shot-shaped or not, sorted.
pub fn png_files(dir: &Path) -> Result<Vec<String>> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .with_context(|| format!("read {}", dir.display()))?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.to_ascii_lowercase().ends_with(".png"))
        .collect();
    names.sort();
    Ok(names)
}

/// An 8-bit RGBA picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Image {
    pub fn decode(bytes: &[u8]) -> Result<Image> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info()?;
        let mut buf = vec![0; reader.output_buffer_size().context("PNG too large")?];
        let info = reader.next_frame(&mut buf)?;
        buf.truncate(info.buffer_size());
        let rgba = match info.color_type {
            png::ColorType::Rgba => buf,
            png::ColorType::Rgb => buf
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|[r, g, b]| [*r, *g, *b, 255])
                .collect(),
            png::ColorType::GrayscaleAlpha => buf
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|[g, a]| [*g, *g, *g, *a])
                .collect(),
            png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::Indexed => bail!("an indexed PNG after expansion"),
        };
        Ok(Image {
            width: info.width,
            height: info.height,
            rgba,
        })
    }

    pub fn read(path: &Path) -> Result<Image> {
        let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
        Image::decode(&bytes).with_context(|| format!("decode {}", path.display()))
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header()?;
            writer.write_image_data(&self.rgba)?;
        }
        Ok(out)
    }

    fn at(&self, x: u32, y: u32) -> Option<&[u8]> {
        (x < self.width && y < self.height).then(|| {
            let i = ((y * self.width + x) * 4) as usize;
            &self.rgba[i..i + 4]
        })
    }
}

/// How two pictures differ.
#[derive(Clone, Debug, PartialEq)]
pub struct Delta {
    /// Pixels where a channel moved past `CHANNEL_TOLERANCE`, or that only
    /// one picture has.
    pub changed: u64,
    /// Pixels of the canvas both fit on.
    pub total: u64,
    /// The after picture, dimmed, with changed pixels in red.
    pub highlight: Image,
}

/// Compare `before` and `after` pixel for pixel on a canvas both fit on.
pub fn diff(before: &Image, after: &Image) -> Delta {
    let width = before.width.max(after.width);
    let height = before.height.max(after.height);
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    let mut changed = 0;
    for y in 0..height {
        for x in 0..width {
            let (a, b) = (before.at(x, y), after.at(x, y));
            let moved = match (a, b) {
                (Some(a), Some(b)) => a
                    .iter()
                    .zip(b)
                    .any(|(a, b)| a.abs_diff(*b) > CHANNEL_TOLERANCE),
                _ => true,
            };
            if moved {
                changed += 1;
                rgba.extend_from_slice(&[255, 0, 0, 255]);
            } else {
                // A fifth of the picture's brightness, so red stands out.
                let p = b.or(a).unwrap_or(&[0, 0, 0, 0]);
                let gray = ((p[0] as u32 * 3 + p[1] as u32 * 6 + p[2] as u32) / 10 / 5) as u8;
                rgba.extend_from_slice(&[gray, gray, gray, 255]);
            }
        }
    }
    Delta {
        changed,
        total: width as u64 * height as u64,
        highlight: Image {
            width,
            height,
            rgba,
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Same,
    Changed,
    New,
    Removed,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::Same => "same",
            Status::Changed => "changed",
            Status::New => "new",
            Status::Removed => "removed",
        }
    }
}

/// The status of a file from its delta: changed past the shot's threshold.
pub fn status(changed: u64, threshold: u64) -> Status {
    if changed > threshold {
        Status::Changed
    } else {
        Status::Same
    }
}

/// The threshold of the shot a file belongs to; 0 for one the catalog
/// no longer has.
pub fn threshold_of(file: &str) -> u64 {
    let id = shot_id(file);
    catalog()
        .iter()
        .find(|s| s.id == id)
        .map_or(0, |s| s.threshold)
}

/// One row of `shotdiff`'s report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub file: String,
    pub status: Status,
    pub changed_pixels: u64,
    pub total_pixels: u64,
    /// `diff/<file>`, for a changed picture.
    pub diff: Option<String>,
}

/// The rows' counts by status.
pub fn summary(rows: &[Row]) -> BTreeMap<&'static str, usize> {
    let mut counts = BTreeMap::new();
    for status in [Status::Same, Status::Changed, Status::New, Status::Removed] {
        counts.insert(
            status.name(),
            rows.iter().filter(|r| r.status == status).count(),
        );
    }
    counts
}

/// `report.md`: a table of every picture that isn't the same, before and
/// after, with paths relative to the report's folder.
pub fn report_markdown(rows: &[Row], base: &str, head: &str) -> String {
    let counts = summary(rows);
    let mut text = format!(
        "# Visual changes\n\n{} changed, {} new, {} removed, {} same.\n\n",
        counts["changed"], counts["new"], counts["removed"], counts["same"]
    );
    let shown: Vec<&Row> = rows.iter().filter(|r| r.status != Status::Same).collect();
    if shown.is_empty() {
        text.push_str("No picture changed.\n");
        return text;
    }
    text.push_str("| Surface | Before | After | Diff |\n| --- | --- | --- | --- |\n");
    for row in shown {
        let before = match row.status {
            Status::New => "(none)".to_string(),
            _ => format!("![]({base}/{})", row.file),
        };
        let after = match row.status {
            Status::Removed => "(none)".to_string(),
            _ => format!("![]({head}/{})", row.file),
        };
        let diff = row.diff.as_ref().map_or_else(
            || row.status.name().to_string(),
            |d| format!("![]({d}) {} px", row.changed_pixels),
        );
        text.push_str(&format!("| {} | {before} | {after} | {diff} |\n", row.file));
    }
    text
}

/// Files `gh pr edit --attach` takes in one call.
pub const MAX_ATTACHMENTS: usize = 50;

/// The pull request body's visual section: Markdown between
/// `<!-- visual:begin -->` and `<!-- visual:end -->`, and the pictures to
/// attach, `before/<file>` and `after/<file>` relative to the folder the
/// body file sits in. `gh pr edit --body-file` rewrites each `./before/…`
/// and `./after/…` reference into the uploaded picture's URL, which is what
/// `.github/scripts/check-visual-evidence.sh` looks for.
#[derive(Clone, Debug, PartialEq)]
pub struct PrSection {
    pub markdown: String,
    pub attachments: Vec<String>,
}

/// The visual section for `rows`, the pictures of `base` against `head`
/// (commit shas). A changed picture is a row with its before and after;
/// a new one says `new` under Before. A removed picture has no After to
/// show, so it is listed under the table. With nothing changed or new, a
/// `Visual-exempt:` line takes the table's place. Rows past what
/// `MAX_ATTACHMENTS` can carry are counted under the table.
pub fn pr_section(rows: &[Row], base: &str, head: &str) -> PrSection {
    let short = |sha: &str| sha.chars().take(9).collect::<String>();
    let counts = summary(rows);
    let stem = |file: &str| file.strip_suffix(".png").unwrap_or(file).to_string();
    let mut table = Vec::new();
    let mut attachments = Vec::new();
    let mut left_out = Vec::new();
    for row in rows {
        let cost = match row.status {
            Status::Changed => 2,
            Status::New => 1,
            Status::Same | Status::Removed => continue,
        };
        if attachments.len() + cost > MAX_ATTACHMENTS {
            left_out.push(row.file.as_str());
            continue;
        }
        let after = format!("after/{}", row.file);
        if row.status == Status::Changed {
            let before = format!("before/{}", row.file);
            table.push(format!(
                "| {} ({} px) | ![before](./{before}) | ![after](./{after}) |",
                stem(&row.file),
                row.changed_pixels
            ));
            attachments.push(before);
        } else {
            table.push(format!(
                "| {} | new | ![after](./{after}) |",
                stem(&row.file)
            ));
        }
        attachments.push(after);
    }
    let removed: Vec<&str> = rows
        .iter()
        .filter(|r| r.status == Status::Removed)
        .map(|r| r.file.as_str())
        .collect();
    let compared = rows.len() - counts["new"];
    let mut lines = vec!["<!-- visual:begin -->".to_string()];
    if table.is_empty() && removed.is_empty() {
        lines.push(format!(
            "Visual-exempt: pr-visual.sh verified {compared} visual snapshots with 0 pixel differences"
        ));
    } else {
        lines.push("### Visual changes".into());
        lines.push(String::new());
        lines.push(format!(
            "{} changed, {} new, {} removed, {} same, from {} to {} (`cargo e2e shots`).",
            counts["changed"],
            counts["new"],
            counts["removed"],
            counts["same"],
            short(base),
            short(head)
        ));
        lines.push(String::new());
        if table.is_empty() {
            // Only removals: the checker's table needs an After in every row.
            lines.push(format!(
                "Visual-exempt: pr-visual.sh verified {compared} visual snapshots: no surface changed or was added, {} removed",
                removed.len()
            ));
        } else {
            lines.push("| Surface | Before | After |".into());
            lines.push("| --- | --- | --- |".into());
            lines.extend(table);
        }
        if !removed.is_empty() {
            lines.push(String::new());
            lines.push(format!(
                "Removed: {}.",
                removed
                    .iter()
                    .map(|f| format!("`{f}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !left_out.is_empty() {
            lines.push(String::new());
            lines.push(format!(
                "{} more changed or new, past the {MAX_ATTACHMENTS} pictures one edit attaches: {}.",
                left_out.len(),
                left_out
                    .iter()
                    .map(|f| format!("`{f}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    lines.push("<!-- visual:end -->".into());
    PrSection {
        markdown: lines.join("\n") + "\n",
        attachments,
    }
}

#[cfg(test)]
mod tests {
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
        ids.sort();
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
        let picked = select(Some("displays-ok, spaces-card")).unwrap();
        let ids: Vec<&str> = picked.iter().map(|s| s.id).collect();
        assert_eq!(ids, ["spaces-card", "displays-ok"]);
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
        assert!(is_shot_file("spaces-card.en.light.png"));
        assert!(is_shot_file("setup-wizard-1.zh.dark.png"));
        for name in [
            "spaces-card.png",
            "spaces-card.fr.light.png",
            "spaces-card.en.dim.png",
            "screenshot.png",
            "a.b.en.light.png",
            ".en.light.png",
            "../x.en.light.png",
            "spaces-card.en.light.jpg",
        ] {
            assert!(!is_shot_file(name), "{name}");
        }
        assert!(is_catalog_file("spaces-card.en.light.png"));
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
        let mut m3 = m2.clone();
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
}
