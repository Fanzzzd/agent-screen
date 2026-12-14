//! Compare two folders `shots` wrote, picture by picture: a pixel counts
//! as changed when a channel moved by more than 8, and a picture as
//! changed when more pixels changed than its shot's threshold. Each file
//! is same, changed, new or removed. Needs no app.
//!
//!     cargo e2e shotdiff -- BASE_DIR HEAD_DIR --out OUT_DIR [--fail-on-change]
//!
//! Writes `OUT_DIR/diff/<file>` (the after picture dimmed, changed pixels
//! red), `OUT_DIR/report.md`, `OUT_DIR/report.json`, and for a pull
//! request's body `OUT_DIR/pr-section.md` with the pictures it names in
//! `OUT_DIR/before/`, `OUT_DIR/after/` and listed in
//! `OUT_DIR/attachments.txt` (`visual::pr_section`).
//!
//! Reads only the pictures each folder's `manifest.json` lists, and
//! refuses a folder where one is missing, differs from its sha256, or a
//! picture lies unlisted. A `BASE_DIR` with no manifest and no pictures
//! stands for a base from before `shots`: every picture is new. Refuses
//! folders taken on different macOS builds or at different scales. Exits
//! 0 once the report is written, whatever changed; with
//! `--fail-on-change`, 1 when anything changed, was added or was removed.
//! 2 is an error: no report.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_screen_tests::visual::{self, Image, Manifest, Row, Status};
use agent_screen_tests::{e2e_eprintln, e2e_println};
use anyhow::{Context, Result, bail};
use serde_json::json;

struct Args {
    base: PathBuf,
    head: PathBuf,
    out: PathBuf,
    fail_on_change: bool,
}

const USAGE: &str = "usage: shotdiff BASE_DIR HEAD_DIR --out OUT_DIR [--fail-on-change]";

fn parse(args: &[String]) -> Result<Args> {
    let mut dirs = Vec::new();
    let mut out = None;
    let mut fail_on_change = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => out = Some(PathBuf::from(args.next().context("--out needs a value")?)),
            "--fail-on-change" => fail_on_change = true,
            flag if flag.starts_with("--") => bail!("unknown argument {flag}; {USAGE}"),
            dir => dirs.push(PathBuf::from(dir)),
        }
    }
    let [base, head] = <[PathBuf; 2]>::try_from(dirs).map_err(|_| anyhow::anyhow!(USAGE))?;
    Ok(Args {
        base,
        head,
        out: out.context(USAGE)?,
        fail_on_change,
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse(&args).and_then(|args| compare(&args).map(|rows| (args, rows))) {
        Ok((args, rows)) => {
            let counts = visual::summary(&rows);
            e2e_println!(
                "{} changed, {} new, {} removed, {} same; report in {}",
                counts["changed"],
                counts["new"],
                counts["removed"],
                counts["same"],
                args.out.join("report.md").display()
            );
            let differs = rows.iter().any(|r| r.status != Status::Same);
            if args.fail_on_change && differs {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(e) => {
            e2e_eprintln!("shotdiff: {e:#}");
            ExitCode::from(2)
        }
    }
}

/// The folder's manifest once it checks out against the files, or None
/// for a base from before `shots`: no manifest and no shot files.
fn manifest(dir: &Path, may_be_empty: bool) -> Result<Option<Manifest>> {
    if !dir.join("manifest.json").exists() {
        let files = visual::png_files(dir)?;
        if may_be_empty && files.is_empty() {
            return Ok(None);
        }
        bail!(
            "{} has no manifest.json{}: `shots` didn't finish there",
            dir.display(),
            if files.is_empty() {
                String::new()
            } else {
                format!(" beside {} pictures", files.len())
            }
        );
    }
    let manifest = Manifest::read(dir)?;
    manifest.verify(dir)?;
    Ok(Some(manifest))
}

/// `p` made absolute, with its longest existing ancestor canonicalized
/// (symlinks resolved) and the missing rest appended.
fn resolve(p: &Path) -> Result<PathBuf> {
    let absolute = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()?.join(p)
    };
    let mut rest = Vec::new();
    let mut cur = absolute.as_path();
    loop {
        if let Ok(real) = std::fs::canonicalize(cur) {
            let mut out = real;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return Ok(out);
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                cur = parent;
            }
            _ => return Ok(absolute),
        }
    }
}

/// Err when `BASE_DIR` or `HEAD_DIR` is, holds or lies inside `OUT_DIR` or one
/// of the folders shotdiff empties and writes there: `before`, `after`
/// and `diff` would delete or overwrite the pictures it reads.
fn check_no_overlap(base: &Path, head: &Path, out: &Path) -> Result<()> {
    let out = resolve(out)?;
    let targets = [
        out.clone(),
        out.join("before"),
        out.join("after"),
        out.join("diff"),
    ];
    for (label, input) in [("BASE_DIR", base), ("HEAD_DIR", head)] {
        let input = resolve(input)?;
        for target in &targets {
            if input.starts_with(target) || target.starts_with(&input) {
                bail!(
                    "{label} {} overlaps {}: pick an OUT_DIR apart from both inputs",
                    input.display(),
                    target.display()
                );
            }
        }
    }
    Ok(())
}

fn compare(args: &Args) -> Result<Vec<Row>> {
    check_no_overlap(&args.base, &args.head, &args.out)?;
    let base = manifest(&args.base, true)?;
    let head = manifest(&args.head, false)?.context("no head manifest")?;
    if let Some(base) = &base
        && let Some(why) = base.incomparable(&head)
    {
        bail!("the two runs can't be compared: {why}");
    }
    let before: BTreeSet<String> = base
        .as_ref()
        .map(|m| m.files.keys().cloned().collect())
        .unwrap_or_default();
    let after: BTreeSet<String> = head.files.keys().cloned().collect();
    let diff_dir = args.out.join("diff");
    std::fs::create_dir_all(&diff_dir)?;
    let mut rows = Vec::new();
    for file in before.union(&after) {
        let row = |status, changed_pixels, total_pixels, diff| Row {
            file: file.clone(),
            status,
            changed_pixels,
            total_pixels,
            diff,
        };
        rows.push(match (before.contains(file), after.contains(file)) {
            (true, true) => {
                let a = Image::read(&args.base.join(file))?;
                let b = Image::read(&args.head.join(file))?;
                let delta = visual::diff(&a, &b);
                let status = visual::status(delta.changed, visual::threshold_of(file));
                let diff = (status == Status::Changed)
                    .then(|| -> Result<String> {
                        std::fs::write(diff_dir.join(file), delta.highlight.encode()?)?;
                        Ok(format!("diff/{file}"))
                    })
                    .transpose()?;
                row(status, delta.changed, delta.total, diff)
            }
            (false, true) => {
                let b = Image::read(&args.head.join(file))?;
                let total = u64::from(b.width) * u64::from(b.height);
                row(Status::New, total, total, None)
            }
            _ => row(Status::Removed, 0, 0, None),
        });
    }
    let absolute = |p: &Path| {
        std::fs::canonicalize(p)
            .unwrap_or_else(|_| p.to_path_buf())
            .to_string_lossy()
            .into_owned()
    };
    std::fs::write(
        args.out.join("report.md"),
        visual::report_markdown(&rows, &absolute(&args.base), &absolute(&args.head)),
    )?;
    std::fs::write(
        args.out.join("report.json"),
        serde_json::to_string_pretty(&json!({
            "base": absolute(&args.base),
            "head": absolute(&args.head),
            "baseSha": base.as_ref().map(|m| m.sha.clone()),
            "headSha": head.sha,
            "summary": visual::summary(&rows),
            "rows": rows,
        }))? + "\n",
    )?;
    let section = visual::pr_section(
        &rows,
        base.as_ref().map_or("none", |m| m.sha.as_str()),
        &head.sha,
    );
    for kind in ["before", "after"] {
        let dir = args.out.join(kind);
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir)?;
    }
    for path in &section.attachments {
        let (kind, file) = path.split_once('/').context("attachment path")?;
        let from = if kind == "before" {
            &args.base
        } else {
            &args.head
        };
        std::fs::copy(from.join(file), args.out.join(path))
            .with_context(|| format!("copy {file} into {}", args.out.join(kind).display()))?;
    }
    std::fs::write(args.out.join("pr-section.md"), &section.markdown)?;
    let mut attachments = String::new();
    for path in &section.attachments {
        use std::fmt::Write as _;
        writeln!(attachments, "./{path}").ok();
    }
    std::fs::write(args.out.join("attachments.txt"), attachments)?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_overlapping_the_output_are_refused() {
        let root = std::env::temp_dir().join(format!("shotdiff-overlap-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        for dir in ["base", "head", "out/before"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let (base, head, out) = (root.join("base"), root.join("head"), root.join("out"));
        check_no_overlap(&base, &head, &out).unwrap();
        check_no_overlap(&base, &head, &root.join("fresh/out")).unwrap();
        for (b, h, o) in [
            (out.join("before"), head.clone(), out.clone()),
            (base.clone(), out.join("after"), out.clone()),
            (base.clone(), out.join("diff/x"), out.clone()),
            (base.clone(), head.clone(), head.clone()),
            (base.clone(), head.clone(), base.join("sub")),
            (root.clone(), head.clone(), out.clone()),
            // The same folder through a `..` detour.
            (root.join("out/before/../after"), head, out),
        ] {
            let e = check_no_overlap(&b, &h, &o).unwrap_err().to_string();
            assert!(e.contains("overlaps"), "{e}");
        }
        std::fs::remove_dir_all(&root).ok();
    }
}
