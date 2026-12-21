use crate::host::{HashSet, Path, PathBuf};
#[cfg(not(test))]
use crate::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledBundle {
    pub path: PathBuf,
    pub bundle_id: Option<String>,
    pub display_name: Option<String>,
    pub bundle_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppCandidate {
    pub name: String,
    pub path: PathBuf,
    pub bundle_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppLookupError {
    NotFound,
    Ambiguous(Vec<AppCandidate>),
}

/// What `launch_app` asks macOS while it finds the app an agent named.
pub trait AppLookup {
    fn by_bundle_id(&self, id: &str) -> Option<PathBuf>;
    /// The app bundle at `path`, spelled as on disk: the file system
    /// ignores case, and "finder" should name Finder.app.
    fn bundle_at(&self, path: &Path) -> Option<PathBuf>;
    fn by_name(&self, name: &str) -> Option<PathBuf>;
    /// Installed `.app` bundles directly inside `folder`, used only on fallback.
    fn bundles_in(&self, _folder: &Path) -> Vec<InstalledBundle> {
        Vec::new()
    }
}

fn app_folder_tiers(home: &str) -> [Vec<PathBuf>; 2] {
    let app_tier = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/Applications/Utilities"),
        Path::new(home).join("Applications"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Applications/Utilities"),
    ];
    let core_services_tier = vec![
        PathBuf::from("/System/Library/CoreServices"),
        PathBuf::from("/System/Library/CoreServices/Applications"),
    ];
    [app_tier, core_services_tier]
}

/// The folders searched for `<name>.app` before `LaunchServices` is asked by
/// name, in order. `LaunchServices` reports some apps at a path other than the
/// one the user knows, as Safari in its cryptex, so the familiar folders
/// come first.
pub fn app_folders(home: &str) -> Vec<PathBuf> {
    app_folder_tiers(home).into_iter().flatten().collect()
}

struct Alias {
    keys: &'static [&'static str],
    bundle_id: &'static str,
    canonical_name: &'static str,
}

const ALIASES: &[Alias] = &[
    Alias {
        keys: &["chrome"],
        bundle_id: "com.google.Chrome",
        canonical_name: "Google Chrome",
    },
    Alias {
        keys: &["vscode", "code"],
        bundle_id: "com.microsoft.VSCode",
        canonical_name: "Visual Studio Code",
    },
    Alias {
        keys: &["iterm", "iterm2"],
        bundle_id: "com.googlecode.iterm2",
        canonical_name: "iTerm",
    },
    Alias {
        keys: &["wechat", "weixin"],
        bundle_id: "com.tencent.xinWeChat",
        canonical_name: "WeChat",
    },
    Alias {
        keys: &["wecom", "wxwork"],
        bundle_id: "com.tencent.WeWorkMac",
        canonical_name: "企业微信",
    },
    Alias {
        keys: &["slack"],
        bundle_id: "com.tinyspeck.slackmacgap",
        canonical_name: "Slack",
    },
    Alias {
        keys: &["edge"],
        bundle_id: "com.microsoft.edgemac",
        canonical_name: "Microsoft Edge",
    },
    Alias {
        keys: &["firefox"],
        bundle_id: "org.mozilla.firefox",
        canonical_name: "Firefox",
    },
    Alias {
        keys: &["brave"],
        bundle_id: "com.brave.Browser",
        canonical_name: "Brave Browser",
    },
    Alias {
        keys: &["arc"],
        bundle_id: "company.thebrowser.Browser",
        canonical_name: "Arc",
    },
    Alias {
        keys: &["cursor"],
        bundle_id: "com.todesktop.230313mzl4w4u92",
        canonical_name: "Cursor",
    },
    Alias {
        keys: &["zed"],
        bundle_id: "dev.zed.Zed",
        canonical_name: "Zed",
    },
    Alias {
        keys: &["ghostty"],
        bundle_id: "com.mitchellh.ghostty",
        canonical_name: "Ghostty",
    },
];

fn strip_app_suffix(name: &str) -> &str {
    name.rsplit_once('.')
        .filter(|(_, ext)| ext.eq_ignore_ascii_case("app"))
        .map_or(name, |(stem, _)| stem)
}

fn normalize_name(name: &str) -> String {
    name.trim()
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_'))
        .collect()
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/").to_lowercase()
}

fn bundle_stem(path: &Path) -> Option<&str> {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(strip_app_suffix)
        .filter(|s| !s.is_empty())
}

fn bundle_matches_normalized(bundle: &InstalledBundle, query: &str) -> bool {
    let candidates = [
        bundle_stem(&bundle.path),
        bundle.display_name.as_deref(),
        bundle.bundle_name.as_deref(),
    ];
    candidates
        .into_iter()
        .flatten()
        .any(|label| normalize_name(label) == query)
}

fn candidate_for(bundle: &InstalledBundle) -> AppCandidate {
    let name = bundle
        .display_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            bundle
                .bundle_name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| bundle_stem(&bundle.path))
        .map_or_else(
            || bundle.path.to_string_lossy().into_owned(),
            ToString::to_string,
        );
    AppCandidate {
        name,
        path: bundle.path.clone(),
        bundle_id: bundle.bundle_id.clone(),
    }
}

fn resolve_alias(alias: &Alias, folders: &[PathBuf], lookup: &impl AppLookup) -> Option<PathBuf> {
    if let Some(path) = lookup.by_bundle_id(alias.bundle_id) {
        return Some(path);
    }
    let canonical_bundle = format!("{}.app", alias.canonical_name);
    folders
        .iter()
        .find_map(|folder| lookup.bundle_at(&folder.join(&canonical_bundle)))
}

fn scan_unique_bundles(folders: &[PathBuf], lookup: &impl AppLookup) -> Vec<InstalledBundle> {
    let mut seen_folders = HashSet::new();
    let mut seen_paths = HashSet::new();
    let mut out = Vec::new();
    for folder in folders {
        if !seen_folders.insert(path_key(folder)) {
            continue;
        }
        for bundle in lookup.bundles_in(folder) {
            if seen_paths.insert(path_key(&bundle.path)) {
                out.push(bundle);
            }
        }
    }
    out
}

fn candidate_for_exact_path(path: PathBuf, installed: &[InstalledBundle]) -> AppCandidate {
    let key = path_key(&path);
    if let Some(bundle) = installed.iter().find(|b| path_key(&b.path) == key) {
        return candidate_for(bundle);
    }
    let name =
        bundle_stem(&path).map_or_else(|| path.to_string_lossy().into_owned(), ToString::to_string);
    AppCandidate {
        name,
        path,
        bundle_id: None,
    }
}

fn resolve_candidates(mut matches: Vec<AppCandidate>) -> Option<Result<PathBuf, AppLookupError>> {
    match matches.len() {
        0 => None,
        1 => Some(Ok(matches.remove(0).path)),
        _ => {
            matches.sort_by(|a, b| {
                a.name
                    .to_lowercase()
                    .cmp(&b.name.to_lowercase())
                    .then_with(|| a.path.cmp(&b.path))
            });
            Some(Err(AppLookupError::Ambiguous(matches)))
        }
    }
}

fn exact_tier_match(
    bundle: &str,
    tier: &[PathBuf],
    all_folders: &[PathBuf],
    lookup: &impl AppLookup,
) -> Option<Result<PathBuf, AppLookupError>> {
    let mut seen = HashSet::new();
    let mut hits = Vec::new();
    for folder in tier {
        if let Some(path) = lookup.bundle_at(&folder.join(bundle))
            && seen.insert(path_key(&path))
        {
            hits.push(path);
        }
    }
    match hits.len() {
        0 => None,
        1 => Some(Ok(hits.remove(0))),
        _ => {
            let installed = scan_unique_bundles(all_folders, lookup);
            let candidates = hits
                .into_iter()
                .map(|path| candidate_for_exact_path(path, &installed))
                .collect();
            resolve_candidates(candidates)
        }
    }
}

/// The app bundle `launch_app` opens for `app`: an .app path (absolute or
/// from `~/`), a bundle id, or a name, with or without `.app`, found in
/// [`app_folders`], by `LaunchServices`, or via bounded alias / normalized
/// fallback across installed bundles in [`app_folders`].
pub fn resolve_app(
    app: &str,
    home: &str,
    lookup: &impl AppLookup,
) -> Result<PathBuf, AppLookupError> {
    let app = app.trim();
    if app.is_empty() {
        return Err(AppLookupError::NotFound);
    }
    let by_path = match app.strip_prefix("~/") {
        Some(rest) => Some(Path::new(home).join(rest)),
        None => app.starts_with('/').then(|| PathBuf::from(app)),
    };
    if let Some(path) = by_path {
        return lookup.bundle_at(&path).ok_or(AppLookupError::NotFound);
    }
    if let Some(path) = lookup.by_bundle_id(app) {
        return Ok(path);
    }
    let name = strip_app_suffix(app);
    // A name with a slash isn't a name; Path::join would read it as a path.
    if name.is_empty() || name.contains('/') {
        return Err(AppLookupError::NotFound);
    }
    let tiers = app_folder_tiers(home);
    let folders: Vec<PathBuf> = tiers.iter().flatten().cloned().collect();
    let bundle = format!("{name}.app");
    for tier in &tiers {
        if let Some(result) = exact_tier_match(&bundle, tier, &folders, lookup) {
            return result;
        }
    }
    // A non-exact-stem LaunchServices hit (e.g. "Chrome" -> "Google Chrome.app")
    // defers to `fallback_app` first so duplicate installs still report Ambiguous.
    let ls_match = lookup.by_name(name);
    if let Some(path) = &ls_match
        && bundle_stem(path).is_some_and(|stem| stem.eq_ignore_ascii_case(name))
    {
        return Ok(path.clone());
    }
    match fallback_app(name, &folders, lookup) {
        Err(AppLookupError::NotFound) => ls_match.ok_or(AppLookupError::NotFound),
        other => other,
    }
}

fn fallback_app(
    name: &str,
    folders: &[PathBuf],
    lookup: &impl AppLookup,
) -> Result<PathBuf, AppLookupError> {
    let query = normalize_name(name);
    if query.is_empty() {
        return Err(AppLookupError::NotFound);
    }
    let alias = ALIASES.iter().find(|a| a.keys.contains(&query.as_str()));
    let installed = scan_unique_bundles(folders, lookup);
    if let Some(alias) = alias {
        let alias_matches = installed
            .iter()
            .filter(|b| {
                b.bundle_id
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(alias.bundle_id))
                    || bundle_stem(&b.path)
                        .is_some_and(|s| s.eq_ignore_ascii_case(alias.canonical_name))
            })
            .map(candidate_for)
            .collect();
        if let Some(result) = resolve_candidates(alias_matches) {
            return result;
        }
        if let Some(path) = resolve_alias(alias, folders, lookup) {
            return Ok(path);
        }
    }
    let matches = installed
        .iter()
        .filter(|b| bundle_matches_normalized(b, &query))
        .map(candidate_for)
        .collect();
    resolve_candidates(matches).unwrap_or(Err(AppLookupError::NotFound))
}

/// Convenience wrapper over [`resolve_app`] returning `None` for missing or
/// ambiguous matches.
pub fn find_app(app: &str, home: &str, lookup: &impl AppLookup) -> Option<PathBuf> {
    resolve_app(app, home, lookup).ok()
}
