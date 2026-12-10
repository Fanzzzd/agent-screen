//! From a change to the scripts that cover it: changed files map to areas
//! (`PATHS`), and areas to the scripts the manifest lists under them. A
//! change the map can't place runs the core tier and says so, so nothing
//! is ever left out without a word.

mod paths;
#[cfg(test)]
mod tests;

pub(crate) use paths::PATHS;

use crate::manifest::{Area, SCRIPTS, Script, Tier, find};

/// Folders and files whose changes can break the app or the scripts.
/// Anything else, the docs and the website among them, needs no script.
const CODE: &[&str] = &[
    "apps/macos/**",
    "crates/**",
    "tests/e2e/**",
    "vendor/**",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    ".cargo/**",
];

/// Whether `path` matches `glob`: `**` is any run of characters, `*` any
/// run without a slash, and everything else stands for itself.
pub fn matches(glob: &str, path: &str) -> bool {
    fn go(glob: &[u8], path: &[u8]) -> bool {
        match glob {
            [] => path.is_empty(),
            [b'*', b'*', rest @ ..] => (0..=path.len()).any(|i| go(rest, &path[i..])),
            [b'*', rest @ ..] => (0..=path.len())
                .take_while(|&i| i == 0 || path[i - 1] != b'/')
                .any(|i| go(rest, &path[i..])),
            [c, rest @ ..] => path.first() == Some(c) && go(rest, &path[1..]),
        }
    }
    go(glob.as_bytes(), path.as_bytes())
}

/// Where a changed file lands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// Not code: no script covers it.
    Elsewhere,
    /// A script's own file.
    Script(&'static str),
    /// Code that belongs to these areas.
    Areas(Vec<Area>),
    /// Code that cuts across areas.
    Everywhere,
    /// Code the map doesn't list.
    Unmapped,
}

pub fn place(path: &str) -> Place {
    if !CODE.iter().any(|glob| matches(glob, path)) {
        return Place::Elsewhere;
    }
    let script = path
        .strip_prefix("tests/e2e/src/bin/")
        .and_then(|file| file.strip_suffix(".rs"))
        .and_then(find);
    if let Some(script) = script {
        return Place::Script(script.name);
    }
    let found: Vec<&[Area]> = PATHS
        .iter()
        .filter(|(glob, _)| matches(glob, path))
        .map(|(_, areas)| *areas)
        .collect();
    let mut areas: Vec<Area> = found.iter().flat_map(|a| a.iter().copied()).collect();
    areas.sort();
    areas.dedup();
    match (found.is_empty(), areas.is_empty()) {
        (true, _) => Place::Unmapped,
        (false, true) => Place::Everywhere,
        (false, false) => Place::Areas(areas),
    }
}

/// What to run: the scripts `suite` runs, the manual ones the same choice
/// takes in, any hands-off scripts omitted by `--while-you-work`, and what
/// the user should know about the choice.
#[derive(Debug, Default)]
pub struct Selection {
    pub scripts: Vec<&'static Script>,
    pub by_hand: Vec<&'static Script>,
    pub skipped_hands_off: Vec<&'static Script>,
    pub notes: Vec<String>,
}

/// What the user asked for. No changed files, no areas and no tier selects
/// every script.
#[derive(Debug, Default)]
pub struct Wanted {
    /// The files `--changed` found.
    pub changed: Option<Vec<String>>,
    pub areas: Vec<Area>,
    pub tier: Option<Tier>,
    /// Keep only scripts that leave the user's pointer, keyboard and screen alone.
    pub while_you_work: bool,
}

fn list(names: &[String]) -> String {
    const SHOWN: usize = 4;
    let mut text = names[..names.len().min(SHOWN)].join(", ");
    if names.len() > SHOWN {
        text.push_str(&format!(" and {} more", names.len() - SHOWN));
    }
    text
}

/// The scripts a change calls for, by name, with the reasons.
fn changed(files: &[String], notes: &mut Vec<String>) -> Vec<&'static str> {
    let mut areas: Vec<Area> = Vec::new();
    let mut names: Vec<&'static str> = Vec::new();
    let (mut across, mut unmapped, mut elsewhere) = (Vec::new(), Vec::new(), 0);
    for file in files {
        match place(file) {
            Place::Elsewhere => elsewhere += 1,
            Place::Script(name) => names.push(name),
            Place::Areas(found) => areas.extend(found),
            Place::Everywhere => across.push(file.clone()),
            Place::Unmapped => unmapped.push(file.clone()),
        }
    }
    areas.sort();
    areas.dedup();
    match elsewhere {
        0 => {}
        1 => notes.push("1 changed file is not app or test code and needs no script.".into()),
        n => notes.push(format!(
            "{n} changed files are not app or test code and need no script."
        )),
    }
    if elsewhere == files.len() {
        notes.push("No app or test code changed: nothing to run.".into());
        return names;
    }
    if !areas.is_empty() {
        let found: Vec<&str> = areas.iter().map(|a| a.name()).collect();
        notes.push(format!("Areas changed: {}.", found.join(", ")));
    }
    names.extend(
        SCRIPTS
            .iter()
            .filter(|s| areas.iter().any(|&a| s.covers(a)))
            .map(|s| s.name),
    );
    let mut core = false;
    if !across.is_empty() {
        core = true;
        notes.push(format!(
            "{} {} across areas: adding the core tier.",
            list(&across),
            if across.len() == 1 { "cuts" } else { "cut" }
        ));
    }
    if !unmapped.is_empty() {
        core = true;
        notes.push(format!(
            "{} maps to no area in select.rs: adding the core tier.",
            list(&unmapped)
        ));
    }
    let runs = |name: &&str| find(name).is_some_and(|s| s.tier != Tier::Manual);
    if !core && !names.iter().any(runs) {
        core = true;
        notes.push("The suite runs no script for this change: adding the core tier.".into());
    }
    if core {
        names.extend(
            SCRIPTS
                .iter()
                .filter(|s| s.tier == Tier::Core)
                .map(|s| s.name),
        );
    }
    names
}

/// Pick the scripts for `wanted`, in the manifest's order.
pub fn select(wanted: &Wanted) -> Selection {
    let mut notes = Vec::new();
    let named = wanted
        .changed
        .as_ref()
        .map(|files| changed(files, &mut notes));
    let picked: Vec<&'static Script> = SCRIPTS
        .iter()
        .filter(|s| named.as_ref().is_none_or(|names| names.contains(&s.name)))
        .filter(|s| wanted.areas.is_empty() || wanted.areas.iter().any(|&a| s.covers(a)))
        .filter(|s| wanted.tier != Some(Tier::Core) || s.tier == Tier::Core)
        .collect();
    let (by_hand, mut scripts): (Vec<&'static Script>, Vec<&'static Script>) =
        picked.into_iter().partition(|s| s.tier == Tier::Manual);
    let mut skipped_hands_off = Vec::new();
    if wanted.while_you_work {
        let (hands_off, quiet): (Vec<&'static Script>, Vec<&'static Script>) =
            scripts.into_iter().partition(|s| s.hands_off);
        scripts = quiet;
        skipped_hands_off = hands_off;
        if !skipped_hands_off.is_empty() {
            let names: Vec<String> = skipped_hands_off
                .iter()
                .map(|s| s.name.to_string())
                .collect();
            notes.push(format!(
                "Left out {} hands-off {} for --while-you-work: {}.",
                skipped_hands_off.len(),
                if skipped_hands_off.len() == 1 {
                    "script"
                } else {
                    "scripts"
                },
                list(&names)
            ));
        }
    }
    Selection {
        scripts,
        by_hand,
        skipped_hands_off,
        notes,
    }
}

/// The order to run in: the scripts that leave the user alone first, then
/// the hands-off ones together, so the user steps away once. Within each
/// group, scripts that create no displays run first for faster feedback.
pub fn ordered(scripts: &[&'static Script]) -> Vec<&'static Script> {
    let mut order = scripts.to_vec();
    order.sort_by_key(|s| (s.hands_off, s.displays > 0));
    order
}
