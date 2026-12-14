use std::ffi::OsString;
use std::path::PathBuf;

/// Where a client's files are: the home folder and the variables that move
/// them. Tests give a temporary home and no variables.
#[derive(Clone, Debug)]
pub struct Env {
    pub home: PathBuf,
    vars: Vec<(String, OsString)>,
    /// Folders that hold apps.
    pub app_dirs: Vec<PathBuf>,
    /// Folders to look for a client's command line in.
    pub bin_dirs: Vec<PathBuf>,
}

const VARS: [&str; 5] = [
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "XDG_CONFIG_HOME",
    "COPILOT_HOME",
    "AGENTSCREEN_INSTANCE",
];

/// Where installers put a CLI, relative to home. An app opened from Finder
/// gets only /usr/bin:/bin:/usr/sbin:/sbin as PATH, so these are looked in
/// too, without asking a login shell.
const HOME_BINS: [&str; 7] = [
    ".local/bin",
    ".claude/local",
    ".npm-global/bin",
    ".bun/bin",
    ".opencode/bin",
    ".cargo/bin",
    ".volta/bin",
];

impl Env {
    /// This process's home and variables.
    pub fn current() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let vars = VARS
            .iter()
            .filter_map(|k| Some((k.to_string(), std::env::var_os(k)?)))
            .collect();
        let mut bin_dirs: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        bin_dirs.extend(HOME_BINS.iter().map(|d| home.join(d)));
        bin_dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
        Self {
            app_dirs: vec![PathBuf::from("/Applications"), home.join("Applications")],
            bin_dirs,
            vars,
            home,
        }
    }

    /// Only `home`: apps in its Applications folder, commands in its usual
    /// folders, no variables.
    pub fn for_home(home: impl Into<PathBuf>) -> Self {
        let home = home.into();
        Self {
            app_dirs: vec![home.join("Applications")],
            bin_dirs: HOME_BINS.iter().map(|d| home.join(d)).collect(),
            vars: Vec::new(),
            home,
        }
    }

    #[must_use]
    pub fn with_var(mut self, key: &str, value: impl Into<OsString>) -> Self {
        self.vars.retain(|(k, _)| k != key);
        self.vars.push((key.to_string(), value.into()));
        self
    }

    pub(super) fn var(&self, key: &str) -> Option<&OsString> {
        self.vars
            .iter()
            .find(|(k, v)| k == key && !v.is_empty())
            .map(|(_, v)| v)
    }

    pub(super) fn claude_home(&self) -> PathBuf {
        self.var("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.home.join(".claude"))
    }

    pub(super) fn codex_home(&self) -> PathBuf {
        self.var("CODEX_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.home.join(".codex"))
    }

    pub(super) fn config_home(&self) -> PathBuf {
        self.var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.home.join(".config"))
    }

    pub(super) fn app_support(&self) -> PathBuf {
        self.home.join("Library/Application Support")
    }

    pub(super) fn has_app(&self, bundle: &str) -> bool {
        self.app_dirs.iter().any(|d| d.join(bundle).is_dir())
    }

    pub(super) fn has_cli(&self, name: &str) -> bool {
        self.bin_dirs.iter().any(|d| d.join(name).is_file())
    }
}
