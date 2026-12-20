//! Pure window identity matching and click-target visibility checks.

use crate::linux::launcher::{AppFamily, ResolvedLaunch};
use crate::linux::sway_ipc::SwayWindow;
use anyhow::Result;
use std::collections::HashSet;

fn push_identity_token(tokens: &mut Vec<String>, raw: &str) {
    let lower = raw.trim().trim_end_matches(".desktop").to_ascii_lowercase();
    if lower.len() >= 2 && !tokens.contains(&lower) {
        tokens.push(lower);
    }
}

fn push_alias_tokens(tokens: &mut Vec<String>, name: &str) {
    match name.trim().to_ascii_lowercase().as_str() {
        "code" | "vscode" | "visual studio code" | "vs code" => {
            push_identity_token(tokens, "com.microsoft.vscode");
            push_identity_token(tokens, "vscode");
            push_identity_token(tokens, "code");
        }
        "firefox" => {
            push_identity_token(tokens, "org.mozilla.firefox");
            push_identity_token(tokens, "firefox");
        }
        "chrome" | "google chrome" | "google-chrome" => {
            push_identity_token(tokens, "google-chrome");
            push_identity_token(tokens, "chrome");
        }
        "text editor" | "textedit" | "gnome-text-editor" => {
            push_identity_token(tokens, "org.gnome.texteditor");
            push_identity_token(tokens, "gnome-text-editor");
        }
        _ => {}
    }
}

pub(super) fn launch_identity_tokens(app: &str, resolved: &ResolvedLaunch) -> Vec<String> {
    let mut tokens = Vec::new();
    if let Some(ref desktop_id) = resolved.desktop_id {
        push_identity_token(&mut tokens, desktop_id);
    }
    if let Some(stem) = std::path::Path::new(&resolved.program)
        .file_name()
        .and_then(|s| s.to_str())
    {
        push_identity_token(&mut tokens, stem);
    }
    if let Some(stem) = std::path::Path::new(app)
        .file_name()
        .and_then(|s| s.to_str())
    {
        push_identity_token(&mut tokens, stem);
    }
    push_alias_tokens(&mut tokens, app);
    match resolved.family {
        AppFamily::VsCode => push_alias_tokens(&mut tokens, "code"),
        AppFamily::Firefox => push_alias_tokens(&mut tokens, "firefox"),
        AppFamily::Chromium | AppFamily::Electron | AppFamily::Generic => {}
    }
    tokens
}

fn app_id_matches_identity(app_id: &str, tokens: &[String]) -> bool {
    let normalized = app_id
        .trim()
        .trim_end_matches(".desktop")
        .to_ascii_lowercase();
    if normalized.is_empty() || normalized == "unknown" {
        return false;
    }
    if tokens.contains(&normalized) {
        return true;
    }
    let app_qualified = normalized.contains('.');
    let tokens_qualified = tokens.iter().any(|tok| tok.contains('.'));
    if app_qualified && tokens_qualified {
        return false;
    }
    let app_tail = normalized.rsplit('.').next().unwrap_or(&normalized);
    tokens.iter().any(|tok| {
        let tok_tail = tok.rsplit('.').next().unwrap_or(tok);
        app_tail == tok_tail
    })
}

pub(super) fn find_window_by_app(windows: &[SwayWindow], app: &str) -> Option<SwayWindow> {
    let mut tokens = Vec::new();
    push_identity_token(&mut tokens, app);
    push_alias_tokens(&mut tokens, app);
    windows
        .iter()
        .filter(|w| app_id_matches_identity(&w.app_id, &tokens))
        .find(|w| w.focused)
        .or_else(|| {
            windows
                .iter()
                .find(|w| app_id_matches_identity(&w.app_id, &tokens))
        })
        .cloned()
}

pub(super) fn find_launched_window(
    windows: &[SwayWindow],
    before_ids: &HashSet<i64>,
    pid: u32,
    tokens: &[String],
) -> Option<SwayWindow> {
    if let Some(win) = windows
        .iter()
        .find(|w| u32::try_from(w.pid).ok() == Some(pid))
    {
        return Some(win.clone());
    }
    let mut matches: Vec<&SwayWindow> = windows
        .iter()
        .filter(|w| !before_ids.contains(&w.id) && app_id_matches_identity(&w.app_id, tokens))
        .collect();
    if matches.len() == 1 {
        return Some(matches.remove(0).clone());
    }
    None
}

pub(super) fn point_in_rect(rect: (i32, i32, i32, i32), x: f64, y: f64) -> bool {
    let (rx, ry, rw, rh) = rect;
    rw > 0
        && rh > 0
        && x >= f64::from(rx)
        && x < f64::from(rx + rw)
        && y >= f64::from(ry)
        && y < f64::from(ry + rh)
}

pub(super) fn verify_click_target_unobstructed(
    windows: &[SwayWindow],
    target_id: i64,
    expected_rect: (i32, i32, i32, i32),
    expected_origin: (i32, i32),
    x: f64,
    y: f64,
) -> Result<()> {
    let Some(target) = windows.iter().find(|w| w.id == target_id) else {
        anyhow::bail!("target window {target_id} closed before click fallback");
    };
    if !target.visible {
        anyhow::bail!("target window {target_id} is not visible");
    }
    if target.rect != expected_rect || target.content_origin != expected_origin {
        anyhow::bail!(
            "target window {target_id} moved or resized before click fallback; re-read get_window_state"
        );
    }
    if !point_in_rect(target.rect, x, y) {
        anyhow::bail!(
            "element click point ({x:.0}, {y:.0}) lies outside target window {target_id}"
        );
    }
    for other in windows {
        if other.id == target_id || !other.visible || !point_in_rect(other.rect, x, y) {
            continue;
        }
        if (!target.floating && other.floating) || !target.focused {
            anyhow::bail!(
                "target window {target_id} is occluded by window {} at ({x:.0}, {y:.0}); focus or move it before clicking",
                other.id
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(
        id: i64,
        pid: i32,
        app_id: &str,
        title: &str,
        floating: bool,
        focused: bool,
        rect: (i32, i32, i32, i32),
    ) -> SwayWindow {
        SwayWindow {
            id,
            pid,
            app_id: app_id.into(),
            title: title.into(),
            focused,
            floating,
            visible: true,
            rect,
            content_origin: (rect.0, rect.1),
        }
    }

    #[test]
    fn occluded_or_moved_window_fails_click_target_check() {
        let tiled = win(1, 10, "a", "A", false, true, (0, 0, 800, 600));
        let float = win(2, 20, "b", "B", true, false, (100, 100, 300, 300));
        assert!(
            verify_click_target_unobstructed(
                &[tiled.clone(), float.clone()],
                1,
                tiled.rect,
                tiled.content_origin,
                150.0,
                150.0,
            )
            .is_err()
        );
        assert!(
            verify_click_target_unobstructed(
                &[tiled.clone(), float.clone()],
                1,
                tiled.rect,
                tiled.content_origin,
                50.0,
                50.0,
            )
            .is_ok()
        );
        // Moved window where the old point still falls inside the new rect must fail.
        assert!(
            verify_click_target_unobstructed(
                &[tiled, float],
                1,
                (10, 10, 800, 600),
                (10, 10),
                50.0,
                50.0,
            )
            .is_err()
        );
    }

    #[test]
    fn strict_app_identity_rejects_conflicting_app_id_and_title_spoof() {
        let resolved = ResolvedLaunch {
            program: "/usr/bin/code".into(),
            base_args: Vec::new(),
            family: AppFamily::VsCode,
            profile_slug: "code".into(),
            desktop_id: Some("code".into()),
        };
        let tokens = launch_identity_tokens("code", &resolved);
        let firefox_docs = win(
            9,
            900,
            "firefox",
            "Visual Studio Code Documentation",
            false,
            true,
            (0, 0, 800, 600),
        );
        let unicode_app = win(
            10,
            901,
            "unicode-viewer",
            "Unicode Viewer",
            false,
            true,
            (0, 0, 800, 600),
        );
        assert!(
            find_launched_window(
                &[firefox_docs.clone(), unicode_app.clone()],
                &HashSet::new(),
                500,
                &tokens,
            )
            .is_none()
        );
        assert!(find_window_by_app(&[firefox_docs.clone(), unicode_app.clone()], "code").is_none());

        let vscode = win(
            11,
            902,
            "com.microsoft.VSCode",
            "Visual Studio Code",
            false,
            true,
            (0, 0, 800, 600),
        );
        let all = [firefox_docs, unicode_app, vscode];
        assert_eq!(
            find_launched_window(&all, &HashSet::new(), 500, &tokens).map(|w| w.id),
            Some(11)
        );
        assert_eq!(find_window_by_app(&all, "code").map(|w| w.id), Some(11));

        // Different fully qualified app IDs sharing a final segment must not match.
        let foo_ed = win(
            12,
            910,
            "org.foo.Editor",
            "Foo",
            false,
            true,
            (0, 0, 400, 300),
        );
        let bar_ed = win(
            13,
            911,
            "com.bar.Editor",
            "Bar",
            false,
            true,
            (0, 0, 400, 300),
        );
        assert!(find_window_by_app(std::slice::from_ref(&foo_ed), "com.bar.Editor").is_none());
        let bar_resolved = ResolvedLaunch {
            program: "/usr/bin/editor".into(),
            base_args: Vec::new(),
            family: AppFamily::Generic,
            profile_slug: "com-bar-editor".into(),
            desktop_id: Some("com.bar.Editor".into()),
        };
        let bar_tokens = launch_identity_tokens("editor", &bar_resolved);
        assert!(
            find_launched_window(
                std::slice::from_ref(&foo_ed),
                &HashSet::new(),
                999,
                &bar_tokens,
            )
            .is_none()
        );
        assert_eq!(
            find_window_by_app(&[foo_ed, bar_ed], "com.bar.Editor").map(|w| w.id),
            Some(13)
        );
    }
}
