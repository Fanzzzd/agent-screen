//! What `suite` is told and what it reports: its arguments, how long a run
//! should take, what a script's output says about its result, and the
//! table at the end.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use crate::budget::{BUDGET, CAP, Limits};
use crate::manifest::{Area, Script, Tier};
use clap::Parser;

#[derive(Debug, PartialEq, Eq, Parser)]
#[command(
    name = "suite",
    about = "Run the e2e scripts that cover a change, an area, or a tier."
)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per command-line switch"
)]
pub struct Options {
    /// Print the chosen scripts, or all of them, and run nothing
    #[arg(long)]
    pub list: bool,
    /// Print the plan and run nothing
    #[arg(long)]
    pub dry_run: bool,
    /// Run only scripts that leave your pointer, keyboard and screen alone
    #[arg(long)]
    pub while_you_work: bool,
    /// Fail the run when a chosen script skipped instead of checking
    #[arg(long)]
    pub require_all: bool,
    /// The scripts that cover the files changed since --base
    #[arg(long)]
    pub changed: bool,
    /// What --changed compares with
    #[arg(long, default_value = "origin/main", requires = "changed")]
    pub base: String,
    /// The scripts that cover these areas
    #[arg(long = "area", value_delimiter = ',')]
    pub areas: Vec<Area>,
    /// core: a small set across every area; full: every script
    #[arg(long)]
    pub tier: Option<Tier>,
    /// New displays the last 10 minutes may hold (12, or fewer)
    #[arg(long, default_value_t = BUDGET, value_parser = parse_budget)]
    pub display_budget: usize,
    /// New displays one run may make (60, or fewer)
    #[arg(long, default_value_t = CAP, value_parser = parse_cap)]
    pub display_cap: usize,
}

impl Options {
    pub fn limits(&self) -> Limits {
        Limits {
            budget: self.display_budget,
            cap: self.display_cap,
        }
    }

    fn finish(mut self) -> Result<Self, String> {
        let mut seen = Vec::with_capacity(self.areas.len());
        for area in self.areas {
            if !seen.contains(&area) {
                seen.push(area);
            }
        }
        self.areas = seen;
        if !self.changed && self.areas.is_empty() && self.tier.is_none() && !self.list {
            return Err("say what to run: --changed, --area or --tier".into());
        }
        Ok(self)
    }
}

fn parse_budget(raw: &str) -> Result<usize, String> {
    parse_limit(raw, BUDGET, "--display-budget")
}

fn parse_cap(raw: &str) -> Result<usize, String> {
    parse_limit(raw, CAP, "--display-cap")
}

/// A display limit may only go down: too many displays at once once froze
/// the Mac.
fn parse_limit(raw: &str, most: usize, flag: &str) -> Result<usize, String> {
    let n = raw
        .parse::<usize>()
        .map_err(|_| format!("{flag} needs a number, not {raw}"))?;
    if n > most {
        return Err(format!(
            "{flag} is at most {most}; it can only make the limit stricter"
        ));
    }
    Ok(n)
}

/// Parse arguments from the process command line, handling `--help` natively.
pub fn parse_env() -> Result<Options, clap::Error> {
    Options::try_parse()?.finish().map_err(|msg| {
        <Options as clap::CommandFactory>::command()
            .error(clap::error::ErrorKind::MissingRequiredArgument, msg)
    })
}

/// Read the arguments after the script's name.
pub fn parse(args: &[String]) -> Result<Options, String> {
    let argv = std::iter::once("suite").chain(args.iter().map(String::as_str));
    Options::try_parse_from(argv)
        .map_err(|e| e.to_string())?
        .finish()
}

/// Seconds a script with no recorded run counts for in an estimate.
pub const UNTIMED: u64 = 60;

/// How long the scripts took last time, by name, and how many of them
/// have no recorded run and count for `UNTIMED` each.
pub fn estimate(scripts: &[&Script], took: &BTreeMap<String, u64>) -> (u64, usize) {
    let untimed = scripts
        .iter()
        .filter(|s| !took.contains_key(s.name))
        .count();
    let secs = scripts
        .iter()
        .map(|s| took.get(s.name).copied().unwrap_or(UNTIMED))
        .sum();
    (secs, untimed)
}

/// Seconds as a person reads them: "45 s", "3 min 20 s".
pub fn span(secs: u64) -> String {
    match (secs / 60, secs % 60) {
        (0, s) => format!("{s} s"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s} s"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail,
    /// The script stopped by itself: an app it needs is the user's, or a
    /// fixture is missing.
    Skip,
    /// The display budget kept `suite` from starting it.
    NotRun,
}

impl Outcome {
    pub fn name(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "FAIL",
            Self::Skip => "skip",
            Self::NotRun => "not run",
        }
    }
}

/// What a finished script's exit and output say: its outcome and the line
/// worth showing. `skip` in lib.rs prints `skip: reason` and exits 0, or 1
/// when the script had put a window on the user's screen.
pub fn outcome(success: bool, output: &str) -> (Outcome, String) {
    let lines = || output.lines().map(str::trim).filter(|l| !l.is_empty());
    if success {
        return match lines().find_map(|l| l.strip_prefix("skip: ")) {
            Some(reason) => (Outcome::Skip, reason.to_string()),
            None => (Outcome::Pass, String::new()),
        };
    }
    let said = lines()
        .find(|l| l.starts_with("FAIL "))
        .or_else(|| lines().next_back())
        .unwrap_or("it printed nothing");
    (Outcome::Fail, said.to_string())
}

#[derive(Clone, Debug)]
pub struct Row {
    pub name: &'static str,
    pub outcome: Outcome,
    pub secs: u64,
    pub detail: String,
}

/// The table a run ends with, and its totals.
pub fn table(rows: &[Row]) -> String {
    let width = rows.iter().map(|r| r.name.len()).max().unwrap_or(0).max(6);
    let mut text = format!("{:<width$}  {:<7}  {:>7}\n", "script", "result", "seconds");
    for row in rows {
        let secs = match row.outcome {
            Outcome::NotRun => "-".to_string(),
            _ => row.secs.to_string(),
        };
        let line = format!(
            "{:<width$}  {:<7}  {:>7}  {}",
            row.name,
            row.outcome.name(),
            secs,
            crate::cut(&row.detail, 100)
        );
        text.push_str(line.trim_end());
        text.push('\n');
    }
    let count = |outcome| rows.iter().filter(|r| r.outcome == outcome).count();
    let mut totals = format!(
        "{} passed, {} failed, {} skipped",
        count(Outcome::Pass),
        count(Outcome::Fail),
        count(Outcome::Skip)
    );
    if count(Outcome::NotRun) > 0 {
        write!(totals, ", {} not run", count(Outcome::NotRun)).ok();
    }
    let secs = rows.iter().map(|r| r.secs).sum();
    writeln!(text, "{totals}, in {}", span(secs)).ok();
    text
}

/// Whether the run counts as passed: nothing failed and nothing was left
/// out for the display budget; with `require_all`, nothing skipped either.
pub fn passed(rows: &[Row], require_all: bool) -> bool {
    rows.iter().all(|r| match r.outcome {
        Outcome::Pass => true,
        Outcome::Skip => !require_all,
        Outcome::Fail | Outcome::NotRun => false,
    })
}

/// The run's last line: how many of the chosen scripts checked what they
/// cover, and which did not and why. A skip passes the run, but checked
/// nothing: "verified 4 of 6 (1 skipped: electron, no Electron.app; 1 not
/// run: serials)".
pub fn verified(rows: &[Row]) -> String {
    let passed = rows.iter().filter(|r| r.outcome == Outcome::Pass).count();
    let mut line = format!("verified {passed} of {}", rows.len());
    let mut left = Vec::new();
    for (outcome, word) in [
        (Outcome::Skip, "skipped"),
        (Outcome::NotRun, "not run"),
        (Outcome::Fail, "failed"),
    ] {
        let named: Vec<String> = rows
            .iter()
            .filter(|r| r.outcome == outcome)
            .map(|r| match (outcome, r.detail.is_empty()) {
                (Outcome::Skip, false) => format!("{}, {}", r.name, crate::cut(&r.detail, 60)),
                _ => r.name.to_string(),
            })
            .collect();
        if !named.is_empty() {
            left.push(format!("{} {word}: {}", named.len(), named.join("; ")));
        }
    }
    if !left.is_empty() {
        write!(line, " ({})", left.join("; ")).ok();
    }
    line
}

/// Parse `cargo build --message-format=json-render-diagnostics` stdout into a
/// map from binary target name to compiled executable path.
pub fn built_executables(stdout: &str) -> BTreeMap<String, PathBuf> {
    let mut bins = BTreeMap::new();
    for line in stdout.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value["reason"].as_str() != Some("compiler-artifact") {
            continue;
        }
        if value["profile"]["test"].as_bool() == Some(true) {
            continue;
        }
        let is_bin = value["target"]["kind"]
            .as_array()
            .is_some_and(|kinds| kinds.iter().any(|k| k.as_str() == Some("bin")));
        if !is_bin {
            continue;
        }
        let Some(name) = value["target"]["name"].as_str() else {
            continue;
        };
        let Some(exe) = value["executable"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        bins.insert(name.to_string(), PathBuf::from(exe));
    }
    bins
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::find;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn arguments() {
        let options = parse(&args("--changed --base main --dry-run --while-you-work")).unwrap();
        assert!(options.changed && options.dry_run && options.while_you_work && !options.list);
        assert!(!options.require_all);
        assert!(
            parse(&args("--tier core --require-all"))
                .unwrap()
                .require_all
        );
        assert_eq!(options.base, "main");
        assert_eq!(options.limits(), Limits::default());

        let options = parse(&args("--area peek,viewer-input --area peek --tier core")).unwrap();
        assert_eq!(options.areas, [Area::Peek, Area::ViewerInput]);
        assert_eq!(options.tier, Some(Tier::Core));
        assert_eq!(options.base, "origin/main");

        let options = parse(&args("--tier full --display-budget 8 --display-cap 30")).unwrap();
        assert_eq!(options.limits(), Limits { budget: 8, cap: 30 });

        assert!(parse(&args("--list")).unwrap().list);
    }

    #[test]
    fn arguments_it_refuses() {
        let refused = |line: &str| parse(&args(line)).unwrap_err();
        assert!(refused("").contains("say what to run"));
        assert!(refused("--dry-run").contains("say what to run"));
        assert!(refused("--while-you-work").contains("say what to run"));
        assert!(refused("--area menus").contains("viewer-input"));
        assert!(refused("--tier manual").contains("manual"));
        assert!(refused("--area").contains("--area"));
        assert!(refused("--display-budget many --tier core").contains("needs a number"));
        assert!(refused("--base main --tier core").contains("--changed"));
        assert!(refused("takeover").contains("takeover"));
    }

    #[test]
    fn an_estimate_counts_untimed_scripts_at_a_minute() {
        let scripts = [find("takeover").unwrap(), find("spares").unwrap()];
        let took = BTreeMap::from([("takeover".to_string(), 41), ("ime".to_string(), 500)]);
        assert_eq!(estimate(&scripts, &took), (41 + UNTIMED, 1));
        assert_eq!(estimate(&[], &took), (0, 0));
    }

    #[test]
    fn spans() {
        assert_eq!(span(0), "0 s");
        assert_eq!(span(45), "45 s");
        assert_eq!(span(120), "2 min");
        assert_eq!(span(200), "3 min 20 s");
    }

    #[test]
    fn a_scripts_output_gives_its_outcome() {
        assert_eq!(
            outcome(true, "ok   a\nok   b\nall passed\n"),
            (Outcome::Pass, String::new())
        );
        assert_eq!(
            outcome(true, "skip: no Electron.app; copy one to target/e2e\n"),
            (
                Outcome::Skip,
                "no Electron.app; copy one to target/e2e".into()
            )
        );
        assert_eq!(
            outcome(false, "ok   a\nFAIL b: got 2\nFAIL c\n2 failed\n"),
            (Outcome::Fail, "FAIL b: got 2".into())
        );
        // A script that never got to its checks.
        assert_eq!(
            outcome(false, "run with AGENTSCREEN_INSTANCE=e2e\n\n"),
            (Outcome::Fail, "run with AGENTSCREEN_INSTANCE=e2e".into())
        );
        // A skip after the script showed a window on the user's screen.
        assert_eq!(outcome(false, "skip: Chrome is running\n").0, Outcome::Fail);
        assert_eq!(outcome(false, "").1, "it printed nothing");
    }

    #[test]
    fn the_table_lists_every_script_and_the_totals() {
        let row = |name, outcome, secs, detail: &str| Row {
            name,
            outcome,
            secs,
            detail: detail.into(),
        };
        let rows = [
            row("takeover", Outcome::Pass, 41, ""),
            row(
                "windowaccess",
                Outcome::Fail,
                80,
                "FAIL the grant takes the window",
            ),
            row("electron", Outcome::Skip, 2, "no Electron.app"),
            row("serials", Outcome::NotRun, 0, "the run's display cap"),
        ];
        assert_eq!(
            table(&rows),
            "\
script        result   seconds
takeover      pass          41
windowaccess  FAIL          80  FAIL the grant takes the window
electron      skip           2  no Electron.app
serials       not run        -  the run's display cap
1 passed, 1 failed, 1 skipped, 1 not run, in 2 min 3 s
"
        );
        assert!(!passed(&rows, false));
        assert!(!passed(&rows[3..], false));
        assert!(passed(&[rows[0].clone(), rows[2].clone()], false));
    }

    #[test]
    fn a_skip_passes_only_without_require_all_and_never_counts_as_verified() {
        let row = |name, outcome, detail: &str| Row {
            name,
            outcome,
            secs: 1,
            detail: detail.into(),
        };
        let green = [
            row("takeover", Outcome::Pass, ""),
            row("electron", Outcome::Skip, "no Electron.app"),
            row(
                "chrome",
                Outcome::Skip,
                "Chrome is running and may be yours",
            ),
        ];
        assert!(passed(&green, false));
        assert!(!passed(&green, true));
        assert!(passed(&green[..1], true));
        assert_eq!(
            verified(&green),
            "verified 1 of 3 (2 skipped: electron, no Electron.app; chrome, Chrome is running and may be yours)"
        );
        assert_eq!(verified(&green[..1]), "verified 1 of 1");
        let mixed = [
            row("takeover", Outcome::Fail, "FAIL x"),
            row("serials", Outcome::NotRun, "the run's display cap"),
        ];
        assert_eq!(
            verified(&mixed),
            "verified 0 of 2 (1 not run: serials; 1 failed: takeover)"
        );
    }

    #[test]
    fn built_executables_parses_cargo_json_bin_artifacts() {
        let stdout = r#"not json
{"reason":"compiler-artifact","target":{"kind":["lib"],"name":"agent-screen-tests"},"executable":null}
{"reason":"compiler-artifact","target":{"kind":["bin"],"name":"compactstate"},"executable":"/tmp/target/debug/compactstate"}
{"reason":"compiler-artifact","target":{"kind":["bin"],"name":"placesize"},"executable":""}
{"reason":"compiler-artifact","target":{"kind":["bin"],"name":"agentshots"},"executable":"/tmp/target/debug/agentshots"}
{"reason":"build-finished","success":true}
"#;
        let bins = built_executables(stdout);
        assert_eq!(bins.len(), 2);
        assert_eq!(
            bins.get("compactstate"),
            Some(&PathBuf::from("/tmp/target/debug/compactstate"))
        );
        assert_eq!(
            bins.get("agentshots"),
            Some(&PathBuf::from("/tmp/target/debug/agentshots"))
        );
    }
}
