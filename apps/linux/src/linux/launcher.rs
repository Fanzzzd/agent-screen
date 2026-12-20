//! Isolated Linux app launcher: `.desktop` lookup, Snap detection, per-app
//! browser/Electron profile isolation, and private Wayland/D-Bus/AT-SPI env injection.

#[cfg(target_os = "linux")]
use super::DisplayEnv;
#[cfg(target_os = "linux")]
use anyhow::Context;
use anyhow::Result;
#[cfg(target_os = "linux")]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};

/// Classification of an app for automatic single-instance isolation flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AppFamily {
    Chromium,
    Electron,
    VsCode,
    Firefox,
    Generic,
}

/// Resolved command ready to spawn inside an Agent Display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedLaunch {
    pub program: String,
    pub base_args: Vec<String>,
    pub family: AppFamily,
    pub profile_slug: String,
    pub desktop_id: Option<String>,
}

/// Resolve an app name (binary name, friendly name, or `.desktop` id) to a command.
#[cfg(target_os = "linux")]
pub(crate) fn resolve_app(app: &str) -> Result<ResolvedLaunch> {
    let trimmed = app.trim();
    if trimmed.is_empty() {
        anyhow::bail!("app name is empty");
    }

    if let Some((program, args, desktop_id)) = lookup_desktop_entry(trimmed) {
        let family = classify_program(&program);
        let slug = sanitize_slug(desktop_id.as_deref().unwrap_or(&program));
        return Ok(ResolvedLaunch {
            program,
            base_args: args,
            family,
            profile_slug: slug,
            desktop_id,
        });
    }

    let candidate = map_common_alias(trimmed);
    let program = find_in_path(candidate)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| candidate.to_string());
    let family = classify_program(&program);
    let slug = sanitize_slug(candidate);

    Ok(ResolvedLaunch {
        program,
        base_args: Vec::new(),
        family,
        profile_slug: slug,
        desktop_id: None,
    })
}

/// Detect Snap-confined launchers that fail inside private headless Wayland/D-Bus displays.
pub(crate) fn check_not_snap(program: &str) -> Result<()> {
    let path = Path::new(program);
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else if let Some(found) = find_in_path(program) {
        found
    } else {
        return Ok(());
    };
    let s = resolved.to_string_lossy();
    let is_snap_path = s.starts_with("/snap/") || s.contains("/snap/bin/");
    let is_snap_symlink =
        fs_err::read_link(&resolved).is_ok_and(|t| t.to_string_lossy().contains("snap"));
    let is_snap_wrapper = fs_err::read(&resolved)
        .ok()
        .filter(|b| b.len() < 4096)
        .is_some_and(|b| {
            let txt = String::from_utf8_lossy(&b);
            txt.contains("snap run") || txt.contains("/snap/bin")
        });
    if is_snap_path || is_snap_symlink || is_snap_wrapper {
        anyhow::bail!(
            "{program} resolves to a Snap package ({s}), which cannot connect to Agent Screen's isolated headless display and private D-Bus. Install the native .deb/APT package (e.g. Mozilla APT firefox or official google-chrome-stable / code .deb) and try again."
        );
    }
    Ok(())
}

/// Build the full argument list including single-instance isolation flags.
/// Validates `open` separately so flag-shaped targets cannot bypass isolation.
pub(crate) fn build_isolated_args(
    resolved: &ResolvedLaunch,
    profile_root: &Path,
    open: Option<&str>,
    extra_args: Option<&[String]>,
) -> Result<Vec<String>> {
    let mut args = resolved.base_args.clone();
    let profile_dir = profile_root.join(&resolved.profile_slug);

    match resolved.family {
        AppFamily::Chromium => {
            fs_err::create_dir_all(&profile_dir).ok();
            args.push(format!("--user-data-dir={}", profile_dir.display()));
            args.push("--password-store=basic".into());
            args.push("--force-renderer-accessibility".into());
            args.push("--ozone-platform=wayland".into());
            args.push("--no-first-run".into());
            args.push("--no-default-browser-check".into());
        }
        AppFamily::VsCode => {
            let ext_dir = profile_dir.join("extensions");
            fs_err::create_dir_all(&ext_dir).ok();
            args.push("--user-data-dir".into());
            args.push(profile_dir.to_string_lossy().into_owned());
            args.push("--extensions-dir".into());
            args.push(ext_dir.to_string_lossy().into_owned());
            args.push("--password-store=basic".into());
            args.push("--force-renderer-accessibility".into());
            args.push("--ozone-platform=wayland".into());
            args.push("--new-window".into());
        }
        AppFamily::Electron => {
            fs_err::create_dir_all(&profile_dir).ok();
            args.push(format!("--user-data-dir={}", profile_dir.display()));
            args.push("--password-store=basic".into());
            args.push("--force-renderer-accessibility".into());
            args.push("--ozone-platform=wayland".into());
        }
        AppFamily::Firefox => {
            fs_err::create_dir_all(&profile_dir).ok();
            args.push("--profile".into());
            args.push(profile_dir.to_string_lossy().into_owned());
            args.push("--no-remote".into());
            args.push("--new-instance".into());
        }
        AppFamily::Generic => {}
    }

    let mut has_end_of_options = false;
    if let Some(extra) = extra_args {
        let mut skip_next = false;
        for arg in extra {
            if skip_next {
                skip_next = false;
                continue;
            }
            if arg == "--" {
                has_end_of_options = true;
                args.push(arg.clone());
                continue;
            }
            if is_reserved_isolation_flag(resolved.family, arg, &mut skip_next) {
                continue;
            }
            args.push(arg.clone());
        }
    }
    if let Some(target) = open.filter(|s| !s.is_empty()) {
        validate_open_target(target)?;
        // Chromium, Electron, and VS Code support `--` end-of-options before targets.
        // Firefox treats `--` as a positional URL on some builds, so rejecting leading `-`
        // prevents option injection while keeping Firefox and generic apps compatible.
        if matches!(
            resolved.family,
            AppFamily::Chromium | AppFamily::VsCode | AppFamily::Electron
        ) && !has_end_of_options
        {
            args.push("--".into());
        }
        args.push(target.to_string());
    }
    Ok(args)
}

/// Reject flag-shaped or NUL-containing `open` targets so they cannot inject CLI options.
fn validate_open_target(target: &str) -> Result<()> {
    if target.contains('\0') {
        anyhow::bail!("open target must not contain NUL bytes");
    }
    if target.trim_start().starts_with('-') {
        anyhow::bail!(
            "open target must be a file path or URL, not a command-line option (prefix relative filenames starting with '-' with './')"
        );
    }
    Ok(())
}

/// Filter caller arguments that would break per-display profile or Wayland isolation.
fn is_reserved_isolation_flag(family: AppFamily, arg: &str, skip_next: &mut bool) -> bool {
    let lower = arg.to_ascii_lowercase();
    let stripped = lower
        .strip_prefix("--")
        .or_else(|| lower.strip_prefix('-'))
        .unwrap_or("");
    if stripped.is_empty() {
        return false;
    }
    match family {
        AppFamily::Chromium | AppFamily::VsCode | AppFamily::Electron => {
            if matches!(
                stripped,
                "user-data-dir" | "extensions-dir" | "ozone-platform" | "ozone-platform-hint"
            ) {
                *skip_next = true;
                return true;
            }
            stripped.starts_with("user-data-dir=")
                || stripped.starts_with("extensions-dir=")
                || stripped.starts_with("ozone-platform=")
                || stripped.starts_with("ozone-platform-hint=")
        }
        AppFamily::Firefox => {
            if matches!(stripped, "profile" | "p" | "display") {
                *skip_next = true;
                return true;
            }
            stripped.starts_with("profile=")
                || stripped.starts_with("display=")
                || matches!(stripped, "remote" | "profilemanager")
        }
        AppFamily::Generic => false,
    }
}

/// Spawn `app` inside `env`'s isolated Wayland compositor and private D-Bus.
/// Reaps the spawned child handle in a lightweight background thread to prevent zombies.
#[cfg(target_os = "linux")]
pub(crate) fn spawn_in_display<F>(
    env: &DisplayEnv,
    profile_root: &Path,
    app: &str,
    open: Option<&str>,
    extra_args: Option<&[String]>,
    extra_env: Option<&BTreeMap<String, String>>,
    before_spawn: F,
) -> Result<(u32, Option<u64>, ResolvedLaunch)>
where
    F: FnOnce() -> Result<()>,
{
    let resolved = resolve_app(app)?;
    check_not_snap(&resolved.program)?;
    let args = build_isolated_args(&resolved, profile_root, open, extra_args)?;

    let mut cmd = Command::new(&resolved.program);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    // Apply caller environment FIRST so reserved isolation variables applied
    // below can never be overridden by caller `extra_env`.
    if let Some(vars) = extra_env {
        for (k, v) in vars {
            cmd.env(k, v);
        }
    }

    cmd.env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("WAYLAND_DISPLAY", &env.wayland_display)
        .env("DBUS_SESSION_BUS_ADDRESS", &env.dbus_address)
        .env("AT_SPI_BUS_ADDRESS", &env.atspi_address)
        .env("GTK_A11Y", "atspi")
        .env("GTK_USE_PORTAL", "0")
        .env("GDK_BACKEND", "wayland,x11")
        .env("QT_QPA_PLATFORM", "wayland;xcb")
        .env("QT_ACCESSIBILITY", "1")
        .env("QT_LINUX_ACCESSIBILITY_ALWAYS_ON", "1")
        .env("NO_AT_BRIDGE", "0")
        .env("MOZ_ENABLE_WAYLAND", "1")
        .env("ELECTRON_OZONE_PLATFORM_HINT", "wayland")
        .env_remove("SWAYSOCK")
        .env_remove("SESSION_MANAGER");

    if let Some(ref xdisp) = env.x11_display {
        cmd.env("DISPLAY", xdisp);
    } else {
        cmd.env_remove("DISPLAY");
    }

    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    before_spawn()?;

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to launch '{}' ({})", app, resolved.program))?;
    let pid = child.id();
    let start_ticks = super::compositor::proc_start_ticks(pid);
    // Reap the spawned child when it exits so launched apps never leave zombies.
    std::thread::Builder::new()
        .name(format!("reap-{pid}"))
        .spawn(move || {
            child.wait().ok();
        })
        .ok();
    Ok((pid, start_ticks, resolved))
}

#[cfg(target_os = "linux")]
fn map_common_alias(name: &str) -> &str {
    match name.to_lowercase().as_str() {
        "chrome" | "google chrome" => "google-chrome",
        "chromium" => "chromium",
        "vscode" | "visual studio code" | "vs code" => "code",
        "text editor" | "textedit" => "gnome-text-editor",
        "files" | "finder" => "nautilus",
        "terminal" => "foot",
        _ => name,
    }
}

pub(crate) fn classify_program(program: &str) -> AppFamily {
    let base = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program)
        .to_lowercase();
    if base.contains("firefox") || base.contains("librewolf") || base.contains("waterfox") {
        AppFamily::Firefox
    } else if base == "code" || base == "code-insiders" || base == "codium" {
        AppFamily::VsCode
    } else if base.contains("chrome")
        || base.contains("chromium")
        || base.contains("brave")
        || base.contains("edge")
    {
        AppFamily::Chromium
    } else if base.contains("electron") || base.contains("obsidian") || base.contains("slack") {
        AppFamily::Electron
    } else {
        AppFamily::Generic
    }
}

#[cfg(target_os = "linux")]
fn sanitize_slug(raw: &str) -> String {
    let base = Path::new(raw)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(raw);
    let mut slug: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    if slug.is_empty() {
        slug.push_str("app");
    }
    slug
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.components().count() > 1 {
        return p.exists().then(|| p.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn lookup_desktop_entry(query: &str) -> Option<(String, Vec<String>, Option<String>)> {
    let needle = query.to_lowercase();
    let mut dirs = vec![
        PathBuf::from("/usr/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
    ];
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".local/share/applications"));
    }
    for dir in dirs {
        let Ok(entries) = fs_err::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            let Ok(text) = fs_err::read_to_string(&path) else {
                continue;
            };
            if let Some((name, exec)) = parse_desktop_entry(&text)
                && (stem.to_lowercase() == needle
                    || name.to_lowercase() == needle
                    || format!("{stem}.desktop").to_lowercase() == needle)
                && let Some((program, args)) = parse_exec_line(&exec)
            {
                return Some((program, args, Some(stem)));
            }
        }
    }
    None
}

/// Extract `(Name, Exec)` from the `[Desktop Entry]` section of a `.desktop` file.
pub(crate) fn parse_desktop_entry(contents: &str) -> Option<(String, String)> {
    let mut in_main = false;
    let mut name = None;
    let mut exec = None;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        if let Some(v) = line.strip_prefix("Name=")
            && name.is_none()
        {
            name = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("Exec=")
            && exec.is_none()
        {
            exec = Some(v.trim().to_string());
        }
    }
    Some((name?, exec?))
}

/// Parse a Freedesktop `Exec=` line, stripping field codes (`%u`, `%U`, `%f`, `%F`, etc.).
pub(crate) fn parse_exec_line(exec: &str) -> Option<(String, Vec<String>)> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escape = false;
    for ch in exec.chars() {
        if escape {
            cur.push(ch);
            escape = false;
            continue;
        }
        match ch {
            '\\' => escape = true,
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    let cleaned: Vec<String> = tokens
        .into_iter()
        .filter(|t| !(t.starts_with('%') && t.len() == 2))
        .collect();
    let (program, rest) = cleaned.split_first()?;
    Some((program.clone(), rest.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desktop_entry_and_strips_field_codes() {
        let desktop = "\
[Desktop Entry]
Type=Application
Name=Firefox Web Browser
Exec=/usr/bin/firefox %u

[Desktop Action new-window]
Name=New Window
Exec=/usr/bin/firefox --new-window
";
        let (name, exec) = parse_desktop_entry(desktop).expect("desktop");
        assert_eq!(name, "Firefox Web Browser");
        let (prog, args) = parse_exec_line(&exec).expect("exec");
        assert_eq!(prog, "/usr/bin/firefox");
        assert!(args.is_empty());
    }

    #[test]
    fn builds_vscode_and_firefox_isolated_args() {
        let dir = Path::new("/tmp/agent-screen-test-profiles");
        let vscode = ResolvedLaunch {
            program: "/usr/bin/code".into(),
            base_args: vec![],
            family: AppFamily::VsCode,
            profile_slug: "code".into(),
            desktop_id: None,
        };
        let args = build_isolated_args(&vscode, dir, Some("/tmp/repo"), None).expect("valid args");
        assert!(args.iter().any(|a| a == "--user-data-dir"));
        assert!(args.iter().any(|a| a == "--force-renderer-accessibility"));
        assert!(args.iter().any(|a| a == "--password-store=basic"));
        assert_eq!(
            args.get(args.len() - 2).map(String::as_str),
            Some("--"),
            "VS Code target must follow end-of-options"
        );
        assert_eq!(args.last().map(String::as_str), Some("/tmp/repo"));

        // Flag-shaped open targets must be rejected so they cannot bypass isolation.
        assert!(
            build_isolated_args(&vscode, dir, Some("--user-data-dir=/tmp/evil"), None).is_err()
        );
        assert!(build_isolated_args(&vscode, dir, Some(" -ozone-platform=x11"), None).is_err());

        // Single-dash and double-dash isolation overrides in extra_args must be stripped.
        let filtered = build_isolated_args(
            &vscode,
            dir,
            Some("/tmp/repo"),
            Some(&[
                "-user-data-dir=/evil".into(),
                "--ozone-platform".into(),
                "x11".into(),
                "--disable-gpu".into(),
            ]),
        )
        .expect("filtered");
        assert!(!filtered.iter().any(|a| a.contains("/evil")));
        assert!(!filtered.iter().any(|a| a == "x11"));
        assert!(filtered.iter().any(|a| a == "--disable-gpu"));

        let firefox = ResolvedLaunch {
            program: "/usr/bin/firefox".into(),
            base_args: vec![],
            family: AppFamily::Firefox,
            profile_slug: "firefox".into(),
            desktop_id: None,
        };
        assert!(build_isolated_args(&firefox, dir, Some("-profile"), None).is_err());
        let ff_args =
            build_isolated_args(&firefox, dir, Some("https://example.com"), None).expect("ff");
        assert_eq!(
            ff_args.last().map(String::as_str),
            Some("https://example.com")
        );

        assert_eq!(
            classify_program("/usr/bin/google-chrome"),
            AppFamily::Chromium
        );
        assert_eq!(classify_program("/usr/bin/firefox"), AppFamily::Firefox);
        assert_eq!(classify_program("/usr/bin/slack"), AppFamily::Electron);
        assert_eq!(classify_program("/usr/bin/kwrite"), AppFamily::Generic);
        assert!(check_not_snap("/snap/bin/firefox").is_err());
        check_not_snap("/usr/bin/kwrite").expect("non-snap binary allowed");
    }
}
