use anyhow::{Context, Result, bail};
use std::process::Command;

/// A command for the debug app or a test tool, without the shell's `DYLD_*`
/// variables. With `DYLD_LIBRARY_PATH=/opt/homebrew/lib`, as a shell profile
/// may set it, dyld loads Homebrew's libpng and libtiff in place of ImageIO's
/// own `libPng.dylib` and `libTIFF.dylib` (the file system ignores case).
/// ImageIO's calls into them then jump to dyld's missing-symbol address
/// 0xbad4007, and the first PNG encode, such as a screenshot, ends the
/// process with SIGBUS. The installed app, started by Launch Services, never
/// sees these variables.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("DYLD_") {
            command.env_remove(name);
        }
    }
    command
}

/// Run a command and return its stdout, trimmed; fail when it fails.
pub fn sh(command: impl AsRef<std::ffi::OsStr>, args: &[&str]) -> Result<String> {
    let command = command.as_ref();
    let run = self::command(command)
        .args(args)
        .output()
        .with_context(|| format!("{} can't start", command.display()))?;
    let stdout = String::from_utf8_lossy(&run.stdout).trim().to_string();
    if !run.status.success() {
        let stderr = String::from_utf8_lossy(&run.stderr);
        let said = if stderr.trim().is_empty() {
            stdout.as_str()
        } else {
            stderr.trim()
        };
        bail!("{} {}: {said}", command.display(), args.join(" "));
    }
    Ok(stdout)
}

/// stdout of a command that may fail; empty when it can't start.
pub fn sh_lenient(command: impl AsRef<std::ffi::OsStr>, args: &[&str]) -> String {
    self::command(command)
        .args(args)
        .output()
        .map(|run| String::from_utf8_lossy(&run.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Run an `AppleScript`; its output, empty when it fails.
pub fn osa(script: &str) -> String {
    sh_lenient("/usr/bin/osascript", &["-e", script])
}

/// Run an `AppleScript`; fail when it fails.
pub fn try_osa(script: &str) -> Result<String> {
    sh("/usr/bin/osascript", &["-e", script])
}

/// Quit an app by name; false when it fails, as when the app isn't running.
pub fn quit_app(name: &str) -> bool {
    try_osa(&format!("tell application \"{name}\" to quit")).is_ok()
}

/// Close an app's documents without saving them, then quit it; false when
/// it fails, as when the app isn't running.
pub fn quit_discarding(name: &str) -> bool {
    try_osa(&format!(
        "tell application \"{name}\" to close every document saving no\ntell application \"{name}\" to quit"
    ))
    .is_ok()
}

/// The text of `TextEdit`'s front document, whole: windowState cuts long
/// values short.
pub fn document_text() -> String {
    osa("tell application \"TextEdit\" to get text of front document")
}
