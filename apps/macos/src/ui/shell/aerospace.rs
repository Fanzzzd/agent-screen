use super::{Shell, open_with};
use crate::i18n::t;
use crate::mac::aerospace::{self, AeroSpace};
use crate::mac::app;
use crate::mac::native;
use gpui::Context;
use objc2::MainThreadMarker;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::time::Duration;

#[derive(Debug, PartialEq)]
enum Guarded {
    /// The display shows only the agent's windows.
    Clean,
    /// A workspace of the user's moved back where it was.
    Moved,
    /// The workspace, pinned to the display, cannot move.
    Pinned(String, String),
}

/// Check one Agent Display, and move a workspace of the user's on it back.
fn guard(aerospace: &AeroSpace, name: &str, ours: &HashSet<u32>) -> Guarded {
    // One call when nothing is wrong, the usual case: AeroSpace answers
    // slowly right after a display change, and every call waits in line.
    if aerospace
        .visible_windows_on(name)
        .is_ok_and(|windows| windows.iter().all(|w| ours.contains(w)))
    {
        return Guarded::Clean;
    }
    let Some(monitor) = aerospace.monitor_id(name).ok().flatten() else {
        return Guarded::Clean;
    };
    let mut result = Guarded::Clean;
    // Each eviction makes AeroSpace pick another workspace; stop after a few.
    for _ in 0..3 {
        let Some(workspace) = aerospace.visible_workspace(&monitor).ok().flatten() else {
            break;
        };
        let Ok(windows) = aerospace.window_ids(&workspace) else {
            break;
        };
        if windows.iter().all(|w| ours.contains(w)) {
            break;
        }
        let home = aerospace.home_of(&workspace);
        log::info!("aerospace: workspace {workspace} took {name}; back to monitor {home}");
        if let Err(error) = aerospace.move_workspace(&workspace, &home) {
            // A slow AeroSpace isn't a pin; the next pass tries again.
            if error.contains("timed out") {
                break;
            }
            return Guarded::Pinned(workspace, name.to_string());
        }
        result = Guarded::Moved;
    }
    result
}

impl Shell {
    /// Whether AeroSpace runs, for a bug report.
    pub(crate) fn aerospace_running(&self) -> bool {
        self.aerospace.is_some()
    }

    pub(super) fn check_aerospace(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let ignoring = cx
                .background_executor()
                .spawn(async { aerospace::ignoring() })
                .await;
            this.update(cx, |shell, cx| {
                shell.aerospace = ignoring;
                shell.push_setup(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Set AeroSpace to leave Agent Displays alone, or say how to get an
    /// AeroSpace that can (docs/adr/0006).
    pub(super) fn ignore_in_aerospace(&mut self, cx: &mut Context<Self>) {
        let why = t(
            "AeroSpace manages every display, Agent Screen's too. It shows one of your workspaces on each new display, which takes those windows off your screen and into the agent's screenshots, and it files the agents' new windows in your workspace, so they pass over your screen first.",
            "AeroSpace 会管理所有显示器，包括 Agent Screen 的显示器。每新建一块显示器，它会把你的一个工作区放上去，其中的窗口会离开你的屏幕，出现在 agent 的截图中。它还会把 agent 新开的窗口归入你的工作区，使其先在你的屏幕上闪过。",
        );
        if self.aerospace == Some(aerospace::Ignoring::Unsupported) {
            explain_aerospace_build(why);
            return;
        }
        let path = aerospace::config_path()
            .map(|p| {
                p.display()
                    .to_string()
                    .replacen(&std::env::var("HOME").unwrap_or_default(), "~", 1)
            })
            .unwrap_or_else(|| "~/.config/aerospace/aerospace.toml".into());
        let go = native::confirm(
            t(
                "Let AeroSpace leave Agent Screen's displays alone?",
                "让 AeroSpace 忽略 Agent Screen 的显示器？",
            ),
            &format!(
                "{why}

{}",
                tf!(
                    "Agent Screen adds ignored-monitors = ['^Agent Screen'] to {}, keeps the old file beside it as .before-agent-screen, and reloads AeroSpace's config.",
                    "Agent Screen 会在 {} 里加上 ignored-monitors = ['^Agent Screen']，旧文件另存为 .before-agent-screen，然后让 AeroSpace 重新加载配置。",
                    path
                )
            ),
            t("Add and Reload", "添加并重新加载"),
        );
        if !go {
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { aerospace::ignore_agent_displays() })
                .await;
            let short = |p: &std::path::Path| {
                p.display()
                    .to_string()
                    .replacen(&std::env::var("HOME").unwrap_or_default(), "~", 1)
            };
            match result {
                Ok(done) => {
                    log::info!("AeroSpace now ignores Agent Displays");
                    let old = match &done.backup {
                        Some(backup) => tf!(
                            "Your old config is at {}.",
                            "旧配置在 {}。",
                            short(backup)
                        ),
                        None => t(
                            "You had no config; this one is AeroSpace's default plus that line.",
                            "你原先没有配置文件；新文件为 AeroSpace 默认配置加上这一行。",
                        )
                        .to_string(),
                    };
                    native::alert(
                        t(
                            "AeroSpace now leaves Agent Screen's displays alone",
                            "AeroSpace 已忽略 Agent Screen 的显示器",
                        ),
                        &format!(
                            "{}\n\n{old}",
                            tf!(
                                "Added ignored-monitors = ['^Agent Screen'] to {}.",
                                "已在 {} 里加上 ignored-monitors = ['^Agent Screen']。",
                                short(&done.config)
                            )
                        ),
                    );
                }
                Err(failed) => {
                    log::warn!("AeroSpace refused ignored-monitors: {}", failed.reason);
                    let state = if failed.unchanged {
                        t("Your config is as it was.", "配置未改动。")
                    } else {
                        t(
                            "Agent Screen couldn't put your old config back; it's in the .before-agent-screen file beside it.",
                            "Agent Screen 未能恢复旧配置；旧配置保存在同目录的 .before-agent-screen 文件中。",
                        )
                    };
                    native::alert(
                        t("AeroSpace didn't take the change", "AeroSpace 未接受此改动"),
                        &format!("{state}\n\n{}", failed.reason),
                    );
                }
            }
            this.update(cx, |shell, cx| {
                Self::check_aerospace(cx);
                shell.schedule_guard(cx);
            }).ok();
        })
        .detach();
    }

    pub(super) fn schedule_guard(&mut self, cx: &mut Context<Self>) {
        self.guard_generation += 1;
        let generation = self.guard_generation;
        cx.spawn(async move |this, cx| {
            // AeroSpace reacts to display changes on its own schedule. Look
            // soon, since a user's workspace on an Agent Display vanishes
            // from their screen and shows to the agent, and look again.
            // Most users run no AeroSpace, and with ignored-monitors it
            // takes nothing: then there is nothing to guard.
            let needed = cx
                .background_executor()
                .spawn(async {
                    aerospace::ignoring().is_some_and(|i| i != aerospace::Ignoring::Yes)
                })
                .await;
            if !needed {
                return;
            }
            let waits = [100, 150, 250, 650, 1100];
            for (pass, wait) in waits.into_iter().enumerate() {
                let last = pass + 1 == waits.len();
                cx.background_executor()
                    .timer(Duration::from_millis(wait))
                    .await;
                let Ok(Some(checks)) = this.update(cx, |shell, cx| {
                    (shell.guard_generation == generation).then(|| {
                        let mtm = MainThreadMarker::new().expect("main thread");
                        shell
                            .core
                            .read(cx)
                            .displays
                            .virtual_displays()
                            .filter_map(|d| {
                                let name = app::screen_name(d.id, mtm)?;
                                Some((name, d.records.keys().copied().collect::<HashSet<u32>>()))
                            })
                            .collect::<Vec<_>>()
                    })
                }) else {
                    return;
                };
                if checks.is_empty() {
                    return;
                }
                let conflicts = cx
                    .background_executor()
                    .spawn(async move {
                        // With ignored-monitors, AeroSpace takes nothing.
                        if aerospace::ignores_now() {
                            return Vec::new();
                        }
                        let Some(aerospace) = AeroSpace::current() else {
                            return Vec::new();
                        };
                        let results: Vec<Guarded> = checks
                            .iter()
                            .map(|(name, ours)| guard(&aerospace, name, ours))
                            .collect();
                        if results.contains(&Guarded::Moved) {
                            aerospace.restore();
                        } else if last && results.iter().all(|r| *r == Guarded::Clean) {
                            aerospace.remember();
                        }
                        results
                            .into_iter()
                            .filter_map(|r| match r {
                                Guarded::Pinned(workspace, display) => Some((workspace, display)),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                this.update(cx, |shell, cx| {
                    for (workspace, display) in &conflicts {
                        log::warn!("AeroSpace pins workspace {workspace} to {display}");
                    }
                    if shell.conflicts != conflicts {
                        shell.conflicts = conflicts;
                        shell.push_setup(cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }
}

/// This AeroSpace can't ignore displays: offer Agent Screen's build, with
/// the commands to install it on the clipboard.
fn explain_aerospace_build(why: &str) {
    let commands = "brew tap fanzzzd/agent-screen
brew trust fanzzzd/agent-screen
brew uninstall --cask aerospace
brew install --cask aerospace-agent-screen
tccutil reset Accessibility bobko.aerospace
open -a AeroSpace";
    let go = native::confirm(
        t(
            "This AeroSpace can't leave displays alone",
            "此版本的 AeroSpace 无法忽略显示器",
        ),
        &format!(
            "{why}\n\n{}",
            t(
                "Agent Screen's build of AeroSpace adds the option it needs and keeps your config. The guide shows the five Terminal commands; they're on your clipboard.",
                "Agent Screen 版 AeroSpace 已加入所需选项，并保留你的配置。说明页列出了 5 条终端命令，已复制到剪贴板。",
            ),
        ),
        t("Copy Commands and Open Guide", "复制命令并打开说明"),
    );
    if go {
        native::copy(commands);
        open_with(&[OsStr::new(
            "https://github.com/Fanzzzd/agent-screen/blob/main/docs/aerospace.md",
        )]);
    }
}
