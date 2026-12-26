use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

fn directive(text: std::fmt::Arguments<'_>) {
    let mut out = std::io::stdout().lock();
    // A closed stdout means cargo is gone; there is nobody left to tell.
    writeln!(out, "{text}").ok();
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    // Without optional locks, `git status` leaves the index as it is. Cargo
    // watches the index, so refreshing it here would run this script again.
    let out = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn watch(path: impl AsRef<Path>) {
    directive(format_args!(
        "cargo:rerun-if-changed={}",
        path.as_ref().display()
    ));
}

fn main() {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .expect("cargo sets CARGO_MANIFEST_DIR for build scripts");
    let root = PathBuf::from(manifest_dir).join("../..");
    // Watch source directories too, so adding or removing an untracked source
    // file invalidates the identity. Never watch target/ or the enclosing root.
    for dir in ["apps", "crates", "tests", "vendor"] {
        watch(root.join(dir));
    }
    // A worktree's gitfile. An ordinary .git directory changes all the time.
    if root.join(".git").is_file() {
        watch(root.join(".git"));
    }
    let repository = git(&root, &["rev-parse", "--show-toplevel"])
        .and_then(|p| PathBuf::from(p).canonicalize().ok())
        == root.canonicalize().ok();
    if !repository {
        for key in ["REVISION", "DIRTY"] {
            directive(format_args!("cargo:rustc-env=AGENTSCREEN_{key}=unknown"));
        }
        return;
    }
    if let Some(files) = git(&root, &["ls-files", "-z"]) {
        for file in files.split('\0').filter(|s| !s.is_empty()) {
            watch(root.join(file));
        }
    }
    // This worktree's own log grows with every commit, checkout and reset.
    // `refs` is shared by all worktrees, so a fetch or a commit in another
    // one would rebuild the app here. Without a log, the refs must do.
    let git_path =
        |item: &str| git(&root, &["rev-parse", "--git-path", item]).map(|path| root.join(path));
    if let Some(log) = git_path("logs/HEAD").filter(|log| log.is_file()) {
        watch(log);
    } else {
        for path in ["refs", "packed-refs"].into_iter().filter_map(git_path) {
            watch(path);
        }
    }
    for path in ["HEAD", "index"].into_iter().filter_map(git_path) {
        watch(path);
    }
    let revision = git(&root, &["rev-parse", "--verify", "HEAD"])
        .filter(|r| r.len() == 40 && r.bytes().all(|c| c.is_ascii_hexdigit()))
        .unwrap_or_else(|| "unknown".into());
    let dirty = git(
        &root,
        &["status", "--porcelain", "--untracked-files=normal"],
    )
    .map(|s| if s.is_empty() { "false" } else { "true" })
    .unwrap_or("unknown");
    directive(format_args!(
        "cargo:rustc-env=AGENTSCREEN_REVISION={revision}"
    ));
    directive(format_args!("cargo:rustc-env=AGENTSCREEN_DIRTY={dirty}"));
}
