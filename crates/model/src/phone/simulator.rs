//! Matching iOS Simulator windows to booted devices by their title's device
//! name and runtime version.

#[cfg(not(test))]
use crate::prelude::*;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SimulatorTitleMatch {
    /// Window title includes a dash-separated OS suffix matching `os_version`.
    ExactOs,
    /// Bare device name (no OS suffix), or any dash suffix when `os_version`
    /// is unspecified.
    BareOrUnspecified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuntimeFamily {
    Ios,
    WatchOs,
    TvOs,
    VisionOs,
    MacOs,
    Other,
}

fn normalize_simulator_name(device_name: &str) -> &str {
    device_name
        .strip_suffix(" (Simulator)")
        .unwrap_or(device_name)
        .trim()
}

fn is_os_word(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "ios" | "ipados" | "watchos" | "tvos" | "visionos" | "xros" | "macos"
    )
}

fn is_prerelease_word(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "beta" | "rc" | "alpha" | "preview" | "seed" | "build"
    ) || matches!(word, "测试版" | "测试" | "预览版" | "预览")
}

/// The version that starts `text`, without trailing zero parts, and whether it
/// is dotted. A bare integer must be all of `text`, which rejects build IDs
/// like `"22C150"`.
fn parse_version_head(text: &str) -> Option<(Vec<u32>, bool)> {
    let end = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let head = text[..end].trim_end_matches('.');
    let dotted = head.contains('.');
    if !dotted && end < text.len() {
        return None;
    }
    let mut parts: Vec<u32> = head
        .split('.')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    while parts.len() > 1 && parts.last() == Some(&0) {
        parts.pop();
    }
    Some((parts, dotted))
}

/// Returns `(normalized_parts, specificity_tier)` where:
/// - tier 4: dotted version (`"18.2"`, `"iOS18.2"`, `"18.2.1"`)
/// - tier 3: known OS-labeled major version (`"iOS18"`, `"iPadOS18"`, or `"18"` after `"iOS"`)
/// - tier 2: non-prerelease compact localized major version (`"系统18"`) or standalone major integer
/// - tier 1: prerelease-qualified integer (`"Beta 2"`, `"测试版2"`, `"RC 1"`)
fn parse_version_token(raw: &str, prev: Option<&str>) -> Option<(Vec<u32>, u8)> {
    let (prefix, version) = raw.split_at(raw.find(|c: char| c.is_ascii_digit())?);
    let (parts, dotted) = parse_version_head(version)?;
    // The word that labels the version: glued to it ("iOS18", "系统18") or the
    // token before it.
    let label = if prefix.is_empty() {
        prev
    } else {
        Some(prefix)
    };
    let tier = if dotted {
        4
    } else if label.is_some_and(is_os_word) {
        3
    } else if !prefix.is_empty() && prefix.is_ascii() {
        // A bare integer glued to an arbitrary ASCII identifier ("C150", "Beta2").
        return None;
    } else if label.is_some_and(is_prerelease_word) {
        1
    } else {
        2
    };
    Some((parts, tier))
}

fn parse_simulator_runtime(text: &str) -> Option<(RuntimeFamily, Vec<u32>)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let family = if lower.contains("watchos") {
        RuntimeFamily::WatchOs
    } else if lower.contains("tvos") {
        RuntimeFamily::TvOs
    } else if lower.contains("visionos") || lower.contains("xros") {
        RuntimeFamily::VisionOs
    } else if lower.contains("macos") {
        RuntimeFamily::MacOs
    } else if lower.contains("ipados") || lower.contains("ios") {
        RuntimeFamily::Ios
    } else {
        RuntimeFamily::Other
    };

    // Split on whitespace and wrapper punctuation so build/prerelease tokens
    // like "(22C150)", "Beta 2", or "测试版2" never override the OS version.
    let mut best: Option<(Vec<u32>, u8)> = None;
    let mut prev: Option<&str> = None;
    for tok in trimmed
        .split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | ',' | ';' | ':'))
        .filter(|t| !t.is_empty())
    {
        if let Some((parts, tier)) = parse_version_token(tok, prev) {
            if tier == 4 {
                return Some((family, parts));
            }
            if best.as_ref().is_none_or(|(_, prev_tier)| tier > *prev_tier) {
                best = Some((parts, tier));
            }
        }
        prev = Some(tok);
    }
    best.map(|(parts, _)| (family, parts))
}

/// Whether a Simulator.app runtime suffix (e.g. `"iOS 18.2"`, `"iPadOS 18.2"`,
/// `"iOS 18.2 (22C150)"`, or a localized label containing `"18.2"`) matches
/// `expected`. Treats `iOS` and `iPadOS` as the same `CoreSimulator` family and
/// rejects mismatched versions or incompatible Apple OS families (`watchOS`,
/// `tvOS`, `visionOS`, `macOS`).
pub fn simulator_runtime_matches(suffix: &str, expected: &str) -> bool {
    let suffix = suffix.trim();
    let expected = expected.trim();
    if suffix.is_empty() || expected.is_empty() {
        return false;
    }
    match (
        parse_simulator_runtime(suffix),
        parse_simulator_runtime(expected),
    ) {
        (Some((s_fam, s_ver)), Some((e_fam, e_ver))) => {
            let family_ok =
                s_fam == e_fam || s_fam == RuntimeFamily::Other || e_fam == RuntimeFamily::Other;
            family_ok && s_ver == e_ver
        }
        (_, None) => suffix.eq_ignore_ascii_case(expected),
        (None, Some(_)) => false,
    }
}

fn classify_simulator_title(
    title: &str,
    device_name: &str,
    os_version: Option<&str>,
) -> Option<SimulatorTitleMatch> {
    let name = normalize_simulator_name(device_name);
    if name.is_empty() {
        return None;
    }
    let title = title.trim();
    let rest = title.strip_prefix(name)?;
    if rest.is_empty() {
        return Some(SimulatorTitleMatch::BareOrUnspecified);
    }
    let trimmed = rest.trim_start();
    let after_dash = trimmed
        .strip_prefix('–')
        .or_else(|| trimmed.strip_prefix('—'))
        .or_else(|| trimmed.strip_prefix('-'))?;
    let suffix = after_dash.trim();
    match os_version.map(str::trim).filter(|s| !s.is_empty()) {
        Some(expected) => {
            simulator_runtime_matches(suffix, expected).then_some(SimulatorTitleMatch::ExactOs)
        }
        None => Some(SimulatorTitleMatch::BareOrUnspecified),
    }
}

/// A booted simulator record from `simctl list devices booted -j`, used to
/// detect same-name booted peers before accepting an unsuffixed window title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootedSimulator {
    pub udid: String,
    pub name: String,
    pub os_version: Option<String>,
}

/// Outcome of resolving a `Simulator.app` window for a booted simulator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimulatorWindowLookup<'a, T> {
    Unique(&'a T),
    NotFound,
    Ambiguous(usize),
}

/// Whether a `Simulator.app` window titled `title` shows the simulator named
/// `device_name` (as `simctl` names it, with or without " (Simulator)") and,
/// when `os_version` is given and the title includes a dash-separated OS
/// suffix, that suffix matches `os_version` (including `iOS`/`iPadOS` and
/// localized runtime labels carrying the same version).
///
/// Recent Xcode titles the window with the device name alone ("iPhone 16");
/// older releases or same-name pairs append the OS ("iPhone 16 – iOS 18.2").
/// A longer name that merely starts with it ("iPhone 16 Pro") is another
/// device.
pub fn simulator_title_matches_os(
    title: &str,
    device_name: &str,
    os_version: Option<&str>,
) -> bool {
    classify_simulator_title(title, device_name, os_version).is_some()
}

/// Whether a `Simulator.app` window titled `title` shows the simulator named
/// `device_name` without constraining the OS suffix.
pub fn simulator_title_matches(title: &str, device_name: &str) -> bool {
    simulator_title_matches_os(title, device_name, None)
}

/// Pick the unique `Simulator.app` window matching `device_name` and optional
/// `os_version` for a specific booted simulator `udid`, checking `booted` peers
/// so a bare window title ("iPhone 16") never routes to a different booted
/// same-name simulator (even if one has no open window), and duplicate booted
/// same-name + same-runtime simulators are refused as `Ambiguous`.
pub fn lookup_simulator_window_for_device<'a, T>(
    windows: &'a [(&str, T)],
    udid: &str,
    device_name: &str,
    os_version: Option<&str>,
    booted: &[BootedSimulator],
) -> SimulatorWindowLookup<'a, T> {
    let (effective_name, effective_os) = if !udid.is_empty() {
        let Some(live) = booted.iter().find(|peer| peer.udid == udid) else {
            return SimulatorWindowLookup::NotFound;
        };
        (live.name.as_str(), live.os_version.as_deref())
    } else {
        (device_name, os_version)
    };
    let target_name = normalize_simulator_name(effective_name);
    if target_name.is_empty() {
        return SimulatorWindowLookup::NotFound;
    }

    let mut same_name_peers = 0usize;
    let mut same_runtime_peers = 0usize;
    for peer in booted {
        if !udid.is_empty() && peer.udid == udid {
            continue;
        }
        if normalize_simulator_name(&peer.name) != target_name {
            continue;
        }
        same_name_peers += 1;
        let runtime_overlaps = match (
            effective_os.map(str::trim).filter(|s| !s.is_empty()),
            peer.os_version
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            (Some(a), Some(b)) => simulator_runtime_matches(a, b),
            _ => true,
        };
        if runtime_overlaps {
            same_runtime_peers += 1;
        }
    }

    let mut exact = Vec::new();
    let mut bare = Vec::new();
    for (title, item) in windows {
        match classify_simulator_title(title, effective_name, effective_os) {
            Some(SimulatorTitleMatch::ExactOs) => exact.push(item),
            Some(SimulatorTitleMatch::BareOrUnspecified) => bare.push(item),
            None => {}
        }
    }

    if !exact.is_empty() {
        return match exact.as_slice() {
            [only] if same_runtime_peers == 0 => SimulatorWindowLookup::Unique(only),
            [_] => SimulatorWindowLookup::Ambiguous(same_runtime_peers + 1),
            many => SimulatorWindowLookup::Ambiguous(many.len()),
        };
    }

    match bare.as_slice() {
        [only] if same_name_peers == 0 => SimulatorWindowLookup::Unique(only),
        [_] => SimulatorWindowLookup::Ambiguous(same_name_peers + 1),
        [] => SimulatorWindowLookup::NotFound,
        many => SimulatorWindowLookup::Ambiguous(many.len()),
    }
}

/// Pick the unique `Simulator.app` window matching `device_name` and optional
/// `os_version`, preferring explicit OS-suffix matches over bare-name matches.
/// Returns `Ambiguous(count)` when more than one window matches at the chosen
/// specificity level so input and streaming never route to the wrong simulator.
pub fn lookup_simulator_window<'a, T>(
    windows: &'a [(&str, T)],
    device_name: &str,
    os_version: Option<&str>,
) -> SimulatorWindowLookup<'a, T> {
    lookup_simulator_window_for_device(windows, "", device_name, os_version, &[])
}

/// Convenience wrapper around [`lookup_simulator_window`] returning `Some`
/// only when a single unambiguous `Simulator.app` window matches.
pub fn select_simulator_window<'a, T>(
    windows: &'a [(&str, T)],
    device_name: &str,
    os_version: Option<&str>,
) -> Option<&'a T> {
    match lookup_simulator_window(windows, device_name, os_version) {
        SimulatorWindowLookup::Unique(item) => Some(item),
        SimulatorWindowLookup::NotFound | SimulatorWindowLookup::Ambiguous(_) => None,
    }
}

#[cfg(test)]
mod tests;
