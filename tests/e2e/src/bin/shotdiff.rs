//! Compare two folders `shots` wrote, picture by picture: a pixel counts
//! as changed when a channel moved by more than 8, and a picture as
//! changed when more pixels changed than its shot's threshold. Each file
//! is same, changed, new or removed. Needs no app.
//!
//!     cargo e2e shotdiff -- BASE_DIR HEAD_DIR --out OUT_DIR [--fail-on-change]
//!
//! Writes `OUT_DIR/diff/<file>` (the after picture dimmed, changed pixels
//! red), `OUT_DIR/report.md` and `OUT_DIR/report.json`. Refuses folders
//! taken on different macOS builds or at different scales. Exits 0 once
//! the report is written, whatever changed; with `--fail-on-change`, 1
//! when anything changed, was added or was removed. 2 is an error: no
//! report.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_screen_tests::visual::{self, Image, Manifest, Row, Status};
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
            println!(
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
            eprintln!("shotdiff: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn pictures(dir: &Path) -> Result<BTreeSet<String>> {
    Ok(std::fs::read_dir(dir)
        .with_context(|| format!("read {}", dir.display()))?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".png"))
        .collect())
}

fn compare(args: &Args) -> Result<Vec<Row>> {
    // A base from before `shots` existed has no folder: every picture is new.
    let base_exists = args.base.join("manifest.json").exists();
    let head = Manifest::read(&args.head)?;
    if base_exists {
        let base = Manifest::read(&args.base)?;
        if let Some(why) = base.incomparable(&head) {
            bail!("the two runs can't be compared: {why}");
        }
    }
    let before = if base_exists {
        pictures(&args.base)?
    } else {
        BTreeSet::new()
    };
    let after = pictures(&args.head)?;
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
                let total = b.width as u64 * b.height as u64;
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
            "baseSha": base_exists.then(|| Manifest::read(&args.base).map(|m| m.sha).ok()).flatten(),
            "headSha": head.sha,
            "summary": visual::summary(&rows),
            "rows": rows,
        }))? + "\n",
    )?;
    Ok(rows)
}
