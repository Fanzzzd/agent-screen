//! Run the scripts that cover a change, one after another, instead of all
//! of them. The manifest (`manifest.rs`) says what each script covers, and
//! `select.rs` maps changed files to those areas.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo suite --changed
//!     AGENTSCREEN_INSTANCE=e2e cargo suite --area viewer-input
//!     AGENTSCREEN_INSTANCE=e2e cargo suite --tier core
//!     cargo suite --list [--area A] [--tier T]
//!     cargo suite --changed --base origin/main --dry-run
//!
//! The scripts that leave you alone run first, then the hands-off ones
//! together. A failing script doesn't stop the rest. Each script's output
//! goes to target/e2e/suite/NAME.log, and how long it took to
//! target/e2e/suite/durations.json, for the next run's estimate.
//!
//! Before each script the suite counts the displays the test instance made
//! in the last 10 minutes, from its display log, and waits until there is
//! room for the script's (`budget.rs`): --display-budget, 12 by default.
//! A run that has made --display-cap displays, 60 by default, stops.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

use agent_screen_tests::budget::{self, Limits, Verdict};
use agent_screen_tests::manifest::{Area, SCRIPTS, Script, Tier};
use agent_screen_tests::plan::{self, Options, Outcome, Row};
use agent_screen_tests::select::{self, Selection, Wanted};
use agent_screen_tests::{
    ASKED_AT, ask_to_start, build_debug_bundle, close_sign, command, e2e_eprintln, e2e_println,
    field_app, instance, now_ms, out, prebuild_tools, root, sh, sleep_ms,
};
use anyhow::{Context, Result, bail};

fn main() -> ExitCode {
    let options = match plan::parse_env() {
        Ok(options) => options,
        Err(err) => {
            err.print().ok();
            return ExitCode::from(u8::try_from(err.exit_code()).unwrap_or(2));
        }
    };
    match suite(&options) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            e2e_eprintln!("{e:#}");
            ExitCode::from(2)
        }
    }
}

fn suite(options: &Options) -> Result<bool> {
    let took = durations();
    let changed = options
        .changed
        .then(|| changed(&options.base))
        .transpose()?;
    let picked = select::select(&Wanted {
        changed,
        areas: options.areas.clone(),
        tier: options.tier,
        while_you_work: options.while_you_work,
    });
    for note in &picked.notes {
        e2e_println!("{note}");
    }
    if options.list {
        list(&picked, &took);
        return Ok(true);
    }
    let order = select::ordered(&picked.scripts);
    describe(&order, &picked, &took, options.limits());
    if options.dry_run || order.is_empty() {
        return Ok(true);
    }
    if instance().is_none() {
        bail!(
            "run with AGENTSCREEN_INSTANCE=e2e: without it the scripts use your own Agent Screen"
        );
    }
    let mut prebuilt_app = order.iter().any(|s| s.app);
    if prebuilt_app {
        e2e_println!("\nBuilding Agent Screen Dev.app once for this suite run...");
        if let Err(e) = build_debug_bundle() {
            e2e_println!(
                "note: upfront Dev.app build failed ({e:#}); scripts will build individually"
            );
            prebuilt_app = false;
        }
    }
    prebuild_tools();
    // Several scripts start Field.app and fail without it.
    if let Err(e) = field_app() {
        e2e_println!("note: Field.app didn't build, so scripts that need it will fail: {e:#}");
    }
    if options.while_you_work && std::env::var_os("AGENTSCREEN_KEEP_CONNECT_POLICY").is_some() {
        e2e_println!(
            "note: ignoring AGENTSCREEN_KEEP_CONNECT_POLICY under --while-you-work so virtual displays do not mirror onto your screen"
        );
    }
    e2e_println!("Building {} script binary(ies) once...", order.len());
    let executables = prebuild_scripts(&order);
    let rows = run_all(
        &order,
        options.limits(),
        took,
        &executables,
        prebuilt_app,
        options.while_you_work,
    )?;
    e2e_println!("\n{}", plan::table(&rows));
    e2e_println!("Each script's output is in {}.", logs().display());
    e2e_println!("{}", plan::verified(&rows));
    let passed = plan::passed(&rows, options.require_all);
    if !passed && plan::passed(&rows, false) {
        e2e_println!("--require-all: a skipped script checked nothing, so the run fails");
    }
    Ok(passed)
}

// MARK: The plan

fn logs() -> PathBuf {
    out().join("suite")
}

/// How long each script took the last time it ran, in seconds.
fn durations() -> BTreeMap<String, u64> {
    fs_err::read_to_string(logs().join("durations.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn keep_durations(took: &BTreeMap<String, u64>) {
    if let Ok(text) = serde_json::to_string_pretty(took) {
        fs_err::write(logs().join("durations.json"), text).ok();
    }
}

/// The files that differ from where this branch left `base`, committed or
/// not, and the new files git doesn't ignore.
fn changed(base: &str) -> Result<Vec<String>> {
    let git = |args: &[&str]| {
        let mut all = vec!["-C", root().to_str().unwrap_or(".")];
        all.extend_from_slice(args);
        sh("git", &all)
    };
    let fork = git(&["merge-base", base, "HEAD"])
        .with_context(|| format!("no common commit with {base}; name another with --base"))?;
    let mut files: Vec<String> = git(&["diff", "--name-only", &fork])?
        .lines()
        .chain(git(&["ls-files", "--others", "--exclude-standard"])?.lines())
        .map(String::from)
        .collect();
    files.sort();
    files.dedup();
    e2e_println!("{} files changed since {base}.", files.len());
    Ok(files)
}

fn areas(script: &Script) -> String {
    let names: Vec<&str> = script.areas.iter().map(|a| a.name()).collect();
    names.join(", ")
}

fn list(picked: &Selection, took: &BTreeMap<String, u64>) {
    e2e_println!(
        "{:<15} {:<7} {:<6} {:<10} {:>8} {:>8}  areas",
        "script",
        "tier",
        "drive",
        "hands off",
        "displays",
        "last run"
    );
    let mut shown: Vec<&Script> = picked
        .scripts
        .iter()
        .chain(&picked.by_hand)
        .copied()
        .collect();
    shown.sort_by_key(|s| s.name);
    for script in &shown {
        e2e_println!(
            "{:<15} {:<7} {:<6} {:<10} {:>8} {:>8}  {}",
            script.name,
            script.tier.name(),
            script.drive.name(),
            if script.hands_off { "yes" } else { "-" },
            script.displays,
            took.get(script.name)
                .map_or_else(|| "-".into(), |&s| plan::span(s)),
            areas(script)
        );
    }
    e2e_println!("\nAreas, with the scripts the suite runs for each:");
    for &area in Area::ALL {
        let count = |tier: Tier| {
            SCRIPTS
                .iter()
                .filter(|s| s.covers(area) && s.tier == tier)
                .count()
        };
        e2e_println!(
            "  {:<14} {:>2}, {} of them core: {}",
            area.name(),
            count(Tier::Core) + count(Tier::Full),
            count(Tier::Core),
            area.about()
        );
    }
    let manual: Vec<&Script> = shown
        .iter()
        .copied()
        .filter(|s| s.tier == Tier::Manual)
        .collect();
    by_hand(&manual);
}

fn by_hand(scripts: &[&Script]) {
    if scripts.is_empty() {
        return;
    }
    e2e_println!("\nThe suite never runs these. Run one yourself when it fits:");
    for script in scripts {
        e2e_println!("  {}: {}", script.name, script.note);
    }
}

fn describe(order: &[&Script], picked: &Selection, took: &BTreeMap<String, u64>, limits: Limits) {
    let (quiet, hands_off): (Vec<&Script>, Vec<&Script>) =
        order.iter().copied().partition(|s| !s.hands_off);
    let names = |scripts: &[&Script]| {
        let names: Vec<&str> = scripts.iter().map(|s| s.name).collect();
        names.join(" ")
    };
    e2e_println!("\n{} scripts to run:", order.len());
    if !quiet.is_empty() {
        e2e_println!("  while you work ({}): {}", quiet.len(), names(&quiet));
    }
    if !hands_off.is_empty() {
        let (secs, _) = plan::estimate(&hands_off, took);
        e2e_println!(
            "  hands off ({}, about {}): {}",
            hands_off.len(),
            plan::span(secs),
            names(&hands_off)
        );
    }
    let (secs, untimed) = plan::estimate(order, took);
    let guess = match untimed {
        0 => String::new(),
        n => format!(
            ", counting {n} never timed at {} each",
            plan::span(plan::UNTIMED)
        ),
    };
    e2e_println!("Estimated time: {}{guess}.", plan::span(secs));
    let displays: usize = order.iter().map(|s| budget::need(s.displays)).sum();
    e2e_println!(
        "Displays: up to {displays}. The suite waits while more than {} were made in the last 10 minutes, and stops at {} in this run.",
        limits.budget,
        limits.cap
    );
    if displays > limits.budget {
        e2e_println!(
            "That is more than 10 minutes' budget, so the run will wait for room along the way."
        );
    }
    if displays > limits.cap {
        e2e_println!(
            "This plan can pass the cap, and the scripts past it won't run. Narrow the choice, or run the rest later."
        );
    }
    // A tool covers nothing, so nobody needs to run it for a change.
    let covering: Vec<&Script> = picked
        .by_hand
        .iter()
        .copied()
        .filter(|s| !s.areas.is_empty())
        .collect();
    by_hand(&covering);
}

// MARK: The run

/// When displays were made, by the test instance and by the user's own
/// Agent Screen, as WindowServer carries both: from each display log and
/// the file a log moved to when it grew past its limit. With no log at
/// all, the suite says it can't count.
fn displays_made() -> Vec<i64> {
    let folder =
        PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("Library/Logs/Agent Screen");
    let names = [
        format!("displays-{}", instance().unwrap_or_default()),
        "displays".to_string(),
    ];
    let texts: Vec<String> = names
        .iter()
        .flat_map(|name| ["old", "log"].map(|kind| folder.join(format!("{name}.{kind}"))))
        .filter_map(|path| fs_err::read_to_string(path).ok())
        .collect();
    if texts.is_empty() && !NO_LOG.swap(true, std::sync::atomic::Ordering::Relaxed) {
        e2e_println!(
            "No display log in {}, so the suite can't count the displays made before it. It counts the ones its scripts make from now on.",
            folder.display()
        );
    }
    texts
        .iter()
        .flat_map(|text| budget::created(text))
        .collect()
}

static NO_LOG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The time as the display log writes it, in `budget::stamp`'s seconds.
fn now() -> Result<i64> {
    let text = sh("/bin/date", &["+%Y-%m-%d %H:%M:%S"])?;
    budget::stamp(&text).with_context(|| format!("date said {text}"))
}

/// Build all selected script binaries in one Cargo invocation before running
/// any script so compile work stays outside the hands-off phase and each
/// script launches directly without repeated Cargo startup overhead.
///
/// Uses `--keep-going` and falls back per-script when any binary fails to
/// compile so one broken script never prevents the rest of the suite from
/// running and reporting its full result table.
fn prebuild_scripts(order: &[&'static Script]) -> BTreeMap<String, PathBuf> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.args([
        "build",
        "--keep-going",
        "--package",
        "agent-screen-tests",
        "--message-format=json-render-diagnostics",
    ]);
    for script in order {
        cmd.args(["--bin", script.name]);
    }
    let output = match cmd
        .current_dir(root())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()
    {
        Ok(output) => output,
        Err(e) => {
            e2e_println!(
                "note: batch prebuild could not start ({e}); compiling scripts individually"
            );
            return BTreeMap::new();
        }
    };
    let built = plan::built_executables(&String::from_utf8_lossy(&output.stdout));
    if !output.status.success() {
        e2e_println!(
            "note: batch prebuild finished with errors ({}/{} built); unbuilt scripts will compile individually",
            built.len(),
            order.len()
        );
    }
    built
}

fn run_all(
    order: &[&'static Script],
    limits: Limits,
    mut took: BTreeMap<String, u64>,
    executables: &BTreeMap<String, PathBuf>,
    prebuilt_app: bool,
    while_you_work: bool,
) -> Result<Vec<Row>> {
    fs_err::create_dir_all(logs())?;
    let began = now()?;
    let mut rows: Vec<Row> = Vec::new();
    let mut warned = false;
    let left_out = |script: &Script, detail: String| Row {
        name: script.name,
        outcome: Outcome::NotRun,
        secs: 0,
        detail,
    };
    for (i, script) in order.iter().enumerate() {
        match wait_for_room(script, began, limits)? {
            Verdict::TooMany => {
                rows.push(left_out(
                    script,
                    format!(
                        "it makes {} displays with the app's spare, over the budget of {}",
                        budget::need(script.displays),
                        limits.budget
                    ),
                ));
                continue;
            }
            Verdict::Capped { made } => {
                e2e_println!(
                    "\nStopping: this run made {made} displays, and {} would take it past its cap of {}. Wait a while, then run the rest.",
                    script.name,
                    limits.cap
                );
                rows.extend(order[i..].iter().map(|s| {
                    left_out(
                        s,
                        format!("the run reached its cap of {} displays", limits.cap),
                    )
                }));
                break;
            }
            Verdict::Go | Verdict::Wait { .. } => {}
        }
        if script.hands_off && !warned {
            warned = true;
            let rest = &order[i..];
            let secs = plan::estimate(rest, &took).0;
            e2e_println!(
                "\nThe next {} scripts take your pointer, keyboard or focus until the suite ends, about {}.",
                rest.len(),
                plan::span(secs)
            );
            let names: Vec<&str> = rest.iter().map(|s| s.name).collect();
            if !ask_to_start(&names, Some(secs)) {
                bail!("nobody could be asked to start; E2E_NOW=1 starts without asking");
            }
            close_sign();
        }
        e2e_println!("[{}/{}] {}", i + 1, order.len(), script.name);
        let row = run(script, executables, prebuilt_app, while_you_work)?;
        e2e_println!(
            "        {} in {}{}",
            row.outcome.name(),
            plan::span(row.secs),
            if row.detail.is_empty() {
                String::new()
            } else {
                format!(": {}", row.detail)
            }
        );
        // A skip ends early, so it says nothing about the script's length.
        if row.outcome != Outcome::Skip {
            took.insert(script.name.into(), row.secs);
            keep_durations(&took);
        }
        rows.push(row);
    }
    if warned {
        e2e_println!("\nYou can use the Mac again.");
    }
    Ok(rows)
}

/// Wait until the display budget has room for `script`, and say what the
/// wait is for. Other agents' scripts make displays too, so the count is
/// taken again every half minute.
fn wait_for_room(script: &Script, began: i64, limits: Limits) -> Result<Verdict> {
    let mut said = false;
    loop {
        let verdict = budget::decide(
            &displays_made(),
            now()?,
            began,
            budget::need(script.displays),
            limits,
        );
        let Verdict::Wait { secs, recent } = verdict else {
            return Ok(verdict);
        };
        if !said {
            said = true;
            e2e_println!(
                "Waiting about {} before {}: {recent} displays were made in the last 10 minutes, {} needs {} with the app's spare, and the budget is {}.",
                plan::span(secs),
                script.name,
                script.name,
                budget::need(script.displays),
                limits.budget
            );
        }
        sleep_ms(secs.min(30) * 1000);
    }
}

/// Run one script directly from its prebuilt binary (falling back to
/// `cargo run` if absent), its output in a file.
fn run(
    script: &Script,
    executables: &BTreeMap<String, PathBuf>,
    prebuilt_app: bool,
    while_you_work: bool,
) -> Result<Row> {
    let log = logs().join(format!("{}.log", script.name));
    let file = fs_err::File::create(&log)?.into_file();
    let started = Instant::now();
    let mut cmd = if let Some(exe) = executables.get(script.name) {
        command(exe)
    } else {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let mut fallback = Command::new(cargo);
        fallback
            .args(["run", "--quiet", "--package", "agent-screen-tests", "--bin"])
            .arg(script.name);
        fallback
    };
    if prebuilt_app {
        cmd.env("AGENTSCREEN_E2E_PREBUILT", "1");
    } else {
        cmd.env_remove("AGENTSCREEN_E2E_PREBUILT");
    }
    cmd.current_dir(root()).envs(script.env.iter().copied());
    if script.hands_off {
        // The suite asked for all of them.
        cmd.env(ASKED_AT, now_ms().to_string());
    }
    if while_you_work {
        cmd.env_remove("AGENTSCREEN_KEEP_CONNECT_POLICY");
    }
    let status = cmd
        .stdin(Stdio::null())
        .stdout(file.try_clone()?)
        .stderr(file)
        .status()
        .with_context(|| format!("can't start {}", script.name))?;
    let secs = started.elapsed().as_secs();
    let output = String::from_utf8_lossy(&fs_err::read(&log)?).into_owned();
    let (outcome, detail) = plan::outcome(status.success(), &output);
    Ok(Row {
        name: script.name,
        outcome,
        secs,
        detail,
    })
}
