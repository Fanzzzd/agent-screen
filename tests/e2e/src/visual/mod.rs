//! Visual snapshots: the catalog of surfaces `shots` captures on one stage
//! display, the manifest it writes beside the pictures, and the pixel
//! comparison `shotdiff` makes between two runs. The app knows no catalog:
//! each shot is the `debugShow` steps that put it up with made-up data,
//! and `debugSnapshot` captures whatever Agent Screen shows on the stage.
//!
//! A file is `<id>.<lang>.<appearance>.png`; every shot is taken in each
//! language of `LANGS` and each appearance of `APPEARANCES`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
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
        shot("update-card", &["update-card"], &["update-card-later"]),
        shot(
            "update-checking",
            &["update-checking"],
            &["update-card-later"],
        ),
        shot(
            "update-current",
            &["update-current"],
            &["update-card-later"],
        ),
        shot(
            "update-available",
            &["update-available"],
            &["update-card-later"],
        ),
        shot(
            "update-downloading",
            &["update-downloading"],
            &["update-card-later"],
        ),
        shot(
            "update-preparing",
            &["update-preparing"],
            &["update-card-later"],
        ),
        shot(
            "update-restarting",
            &["update-restarting"],
            &["update-card-later"],
        ),
        shot("update-failed", &["update-failed"], &["update-card-later"]),
        shot("crash-card", &["crash-card"], &["crash-card-dismiss"]),
        shot("report-card", &["report-card"], &["report-card-later"]),
        shot("resumed-card", &["resumed-card"], &["resumed-ok"]),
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
        // Overview's Needs You with made-up faults.
        shot("setup-attention", &["setup-attention"], &[]),
        shot("setup-pane-autonomy", &["setup-pane-autonomy"], &[]),
        // The line launch shows after it reset a setting whose seal
        // didn't check (ADR 0036).
        shot(
            "setup-pane-autonomy-seal-reset",
            &["setup-pane-autonomy-seal-reset"],
            &["setup-pane-autonomy"],
        ),
        shot("setup-pane-displays", &["setup-pane-displays"], &[]),
        // The e2e instance's App Notes: the built-in ones (ADR 0037).
        shot("setup-pane-app-notes", &["setup-pane-app-notes"], &[]),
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
    use std::fmt::Write as _;
    let digest = sha2::Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        write!(out, "{b:02x}").ok();
    }
    out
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
    pub fn read(dir: &Path) -> Result<Self> {
        let path = dir.join("manifest.json");
        let text =
            fs_err::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))
    }

    /// Write `manifest.json` whole or not at all: a temporary file, then
    /// a rename over the old one.
    pub fn write(&self, dir: &Path) -> Result<()> {
        let path = dir.join("manifest.json");
        let partial = dir.join(format!(".manifest.json.{}.partial", std::process::id()));
        fs_err::write(&partial, serde_json::to_string_pretty(self)? + "\n")
            .with_context(|| format!("write {}", partial.display()))?;
        fs_err::rename(&partial, &path).with_context(|| {
            fs_err::remove_file(&partial).ok();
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
            match fs_err::read(dir.join(name)) {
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
    pub fn incomparable(&self, other: &Self) -> Option<String> {
        if self.macos_build != other.macos_build {
            return Some(format!(
                "macOS builds differ ({} and {}): take both on one Mac",
                self.macos_build, other.macos_build
            ));
        }
        if !crate::same_pt(self.scale, other.scale) {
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
    let mut names: Vec<String> = fs_err::read_dir(dir)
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
    pub fn decode(bytes: &[u8]) -> Result<Self> {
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
        Ok(Self {
            width: info.width,
            height: info.height,
            rgba,
        })
    }

    pub fn read(path: &Path) -> Result<Self> {
        let bytes = fs_err::read(path).with_context(|| format!("read {}", path.display()))?;
        Self::decode(&bytes).with_context(|| format!("decode {}", path.display()))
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
                let gray = u8::try_from(
                    (u32::from(p[0]) * 3 + u32::from(p[1]) * 6 + u32::from(p[2])) / 10 / 5,
                )
                .unwrap_or(u8::MAX);
                rgba.extend_from_slice(&[gray, gray, gray, 255]);
            }
        }
    }
    Delta {
        changed,
        total: u64::from(width) * u64::from(height),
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
            Self::Same => "same",
            Self::Changed => "changed",
            Self::New => "new",
            Self::Removed => "removed",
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
        writeln!(text, "| {} | {before} | {after} | {diff} |", row.file).ok();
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
mod tests;
