use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Emits one `cargo:` directive. Cargo reads build-script directives from stdout.
fn directive(text: std::fmt::Arguments<'_>) {
    let mut out = std::io::stdout().lock();
    // A closed stdout means cargo is gone; there is nobody left to tell.
    writeln!(out, "{text}").ok();
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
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
    watch(root.join(".git")); // A worktree's gitfile, or an ordinary git directory.
    let repository = git(&root, &["rev-parse", "--show-toplevel"])
        .and_then(|p| PathBuf::from(p).canonicalize().ok())
        == root.canonicalize().ok();
    // A Nightly build's version, which release.sh stamps into the bundle
    // too (ADR 0012): diagnostics, crash reports and Settings name it in
    // place of the crate's. Empty for every other build.
    directive(format_args!(
        "cargo:rerun-if-env-changed=AGENTSCREEN_VERSION"
    ));
    directive(format_args!(
        "cargo:rustc-env=AGENTSCREEN_STAMPED_VERSION={}",
        std::env::var("AGENTSCREEN_VERSION").unwrap_or_default()
    ));
    if !repository {
        for (key, value) in [
            ("REVISION", "unknown".to_string()),
            ("DIRTY", "unknown".to_string()),
            (
                "PROFILE",
                std::env::var("PROFILE").unwrap_or_else(|_| "unknown".into()),
            ),
            (
                "TARGET",
                std::env::var("TARGET").unwrap_or_else(|_| "unknown".into()),
            ),
        ] {
            directive(format_args!("cargo:rustc-env=AGENTSCREEN_{key}={value}"));
        }
        return;
    }
    if let Some(files) = git(&root, &["ls-files", "-z"]) {
        for file in files.split('\0').filter(|s| !s.is_empty()) {
            watch(root.join(file));
        }
    }
    for item in ["HEAD", "index", "refs", "packed-refs"] {
        if let Some(path) = git(&root, &["rev-parse", "--git-path", item]) {
            let path = PathBuf::from(path);
            watch(if path.is_absolute() {
                path
            } else {
                root.join(path)
            });
        }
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
    for (name, var) in [("PROFILE", "PROFILE"), ("TARGET", "TARGET")] {
        directive(format_args!(
            "cargo:rustc-env=AGENTSCREEN_{name}={}",
            std::env::var(var).unwrap_or_else(|_| "unknown".into())
        ));
    }
}
