use super::Shell;
use super::handover::Source;
use crate::core::Core;
use crate::mac::{app, ax, cg, windows};
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::stranding::HomePosition;
use gpui::{App, Context};
use std::time::Duration;

/// Tests: the session whose display may become the stage (`open_stage`).
const STAGE_SESSION: &str = "stage";

impl Shell {
    pub(super) fn activated(
        &mut self,
        pid: i32,
        previous: Option<i32>,
        at: std::time::Instant,
        cx: &mut Context<Self>,
    ) {
        // The Input Queue's drag brought the app forward, not the user.
        if crate::mac::real_input::holding(pid) {
            return;
        }
        // The user clicked into an Agent Display through the Viewer Pointer
        // Portal: keep that app in front and skip Peek's reminder.
        if crate::mac::viewer_input::portal_focus::allows_pid(pid) {
            cx.background_executor()
                .spawn(async move {
                    if app::is_running("bobko.aerospace") {
                        crate::mac::claims::touch();
                    }
                })
                .detach();
            return;
        }
        let own = crate::num::own_pid();
        let instance = crate::mac::devtools::is_agents(pid);
        let displays = &self.core.read(cx).displays;
        let started = |p: i32| displays.virtual_displays().any(|d| d.started.contains(&p));
        let agents = instance || started(pid);
        let previous_agents =
            previous.is_some_and(|p| started(p) || crate::mac::devtools::is_agents(p));
        let in_transit = displays.transit.windows().any(|w| w.target.pid == pid);

        // A Finder activation from the agent's Command-N used to both
        // give the front back and drop Peek over the user's next click.
        // Use the same decision for the reminder, even for a running app.
        let decision = if instance {
            None
        } else {
            crate::mac::launch_front::after_input(pid, previous, previous_agents, at)
        };
        let after_input = decision.is_some();
        if !agents && !after_input && pid != own {
            crate::mac::viewer_input::portal_focus::note_user_switched_away(pid);
        }
        cx.spawn(async move |this, cx| {
            // The user's gesture still returns Transit windows immediately.
            if in_transit {
                let front = cx
                    .background_executor()
                    .spawn(async move { crate::mac::catch::activation_front(pid) })
                    .await;
                let sent = this.update(cx, |shell, cx| shell.transit_activated(pid, front, cx));
                if !sent.is_ok_and(|windows| windows.is_empty()) {
                    return;
                }
            }
            if let Some(kept) = decision
                && kept.await.is_err()
            {
                return;
            }
            this.update(cx, |shell, cx| shell.remind_where(pid, false, cx).detach())
                .ok();
        })
        .detach();
        if after_input {
            return;
        }
        // Over Agent Screen, as after a Viewer click (#41), only the agents'
        // browser instance gives the front back: the user's next keys would
        // go to the agents' profile.
        let Some(previous) =
            agent_screen_model::agent_browser::front_to_return(previous, own, pid, instance)
        else {
            return;
        };
        if !agents || crate::mac::ime::holding(pid) {
            return;
        }
        // Never to another agent's app: the front would only move from one
        // agent's app to the next (`launch_front::return_front_to`).
        let Some(previous) =
            agent_screen_model::launch_front::return_front_to(previous, previous_agents)
        else {
            tracing::info!(
                "pid {pid}, an app on an Agent Display, came to the front after pid {previous}, an agent's app too; no give-back"
            );
            return;
        };
        // A give-back that comes late, or after another app came to the
        // front since, as the user's click does, is dropped: `previous` is
        // stale by then. `previous` itself in front is the give-back taking
        // hold, which goes on (`launch_front::return_front_stale`).
        let stale = move || {
            agent_screen_model::launch_front::return_front_stale(
                at,
                std::time::Instant::now(),
                pid,
                previous,
                crate::mac::input::server_front(),
            ) || crate::mac::catch::user_brought_forward(pid, at)
        };
        cx.background_executor()
            .spawn(async move {
                // The agents' browser instance (ADR 0022): the user's launch
                // from the Dock or a launcher that macOS handed it starts
                // the user's own browser; anything else only gives the
                // front back.
                if crate::mac::devtools::is_agents(pid) {
                    use agent_screen_model::agent_browser::AgentsActivated;
                    let decided = crate::mac::devtools::on_agents_activated(pid);
                    tracing::info!(
                        "pid {pid}, the agents' browser instance, came to the front: {decided:?}"
                    );
                    if decided != AgentsActivated::Leave {
                        crate::mac::ime::return_front_unless(previous, stale);
                    }
                    if decided == AgentsActivated::GiveBackAndStartUsers {
                        // It waits for the instance's pages to be decided.
                        std::thread::spawn(move || crate::mac::devtools::start_users_browser(pid));
                    }
                    return;
                }
                let used = crate::mac::catch::user_acted_recently(pid);
                if used {
                    return;
                }
                if stale() {
                    tracing::info!(
                        "pid {pid} came to the front {} ms ago, or another app did since; the front stays",
                        at.elapsed().as_millis()
                    );
                    return;
                }
                tracing::info!(
                    "pid {pid}, an app on an Agent Display, made itself the front app; giving the front back to pid {previous}"
                );
                crate::mac::ime::return_front_unless(previous, stale);
            })
            .detach();
    }

    /// `pid` came to the front by `front` (rule 7 of ADR 0031): on the
    /// user's gesture, its windows waiting on the Transit Display go home,
    /// each with one Accessibility move, as Take Back sends it. Agent Screen
    /// activates and raises nothing. Returns the windows sent.
    pub(crate) fn transit_activated(
        &mut self,
        pid: i32,
        front: agent_screen_model::transit::Front,
        cx: &mut Context<Self>,
    ) -> Vec<u32> {
        let transit = &self.core.read(cx).displays.transit;
        let Some(t) = transit.display else {
            return Vec::new();
        };
        let windows = transit.on_activated(pid, front);
        if !windows.is_empty() {
            tracing::info!(
                "transit: pid {pid} came to the front by {front:?}; windows {windows:?} go home"
            );
        }
        for &window_id in &windows {
            self.send_transit_home(
                WindowTarget { pid, window_id },
                t,
                true,
                "on the user's activation",
                cx,
            );
        }
        windows
    }

    fn send_transit_home(
        &mut self,
        target: WindowTarget,
        display: DisplayId,
        notify_core: bool,
        reason: &'static str,
        cx: &mut Context<Self>,
    ) {
        let given = self.core.update(cx, |core, cx| {
            if notify_core {
                cx.notify();
            }
            core.displays.give_back(display, target)
        });
        let task = self.send_home(target, display, given, cx);
        let core = self.core.clone();
        cx.spawn(async move |_, cx| {
            let home = task.await;
            tracing::info!(
                "transit: window {} went home {reason}: {home}",
                target.window_id
            );
            core.update(cx, Core::sweep_ended);
        })
        .detach();
    }

    /// The Transit Display's setting, as Settings' row turns it (ADR
    /// 0031). Off sends every window waiting there home first.
    pub(crate) fn set_transit(&mut self, on: bool, cx: &mut Context<Self>) {
        crate::transit::save(on);
        let t = self.core.read(cx).displays.transit.display;
        let waiting: Vec<WindowTarget> = self
            .core
            .read(cx)
            .displays
            .transit
            .windows()
            .map(|w| w.target)
            .collect();
        tracing::info!("transit: setting {}", if on { "on" } else { "off" });
        if let (false, Some(t)) = (on, t) {
            for target in waiting {
                self.send_transit_home(target, t, false, "as the setting went off", cx);
            }
        }
        self.core.update(cx, |core, cx| {
            core.displays.transit.set_enabled(on);
            cx.notify();
        });
        self.push_setup(cx);
    }

    pub(super) fn launcher_typed(&mut self, cx: &mut Context<Self>) {
        const SPAN: Duration = Duration::from_secs(10);
        let Some(display) = self.viewer.as_ref().and(self.viewer_display) else {
            return;
        };
        if crate::mac::input::front() != Some(crate::num::own_pid()) {
            return;
        }
        let now = std::time::Instant::now();
        let watching = self
            .launch_here
            .is_some_and(|(d, until)| d == display && until > now);
        self.launch_here = Some((display, now + SPAN));
        if watching {
            return;
        }
        let display_id = display;
        tracing::info!(
            "launcher typed in from the Viewer of display {display_id}: its new windows go there"
        );
        let ids = || -> std::collections::HashSet<u32> {
            windows::all()
                .into_iter()
                .map(|w| w.target.window_id)
                .collect()
        };
        cx.spawn(async move |this, cx| {
            let mut known = cx.background_executor().spawn(async move { ids() }).await;
            // The app the launcher opened, once its first window came.
            let mut opened: Option<i32> = None;
            loop {
                // Every frame: the new window shows on the user's screen
                // until it moves, and AeroSpace tiles their windows around
                // it meanwhile. A list of windows takes a few ms, for at
                // most 10 s after a key typed into a launcher.
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let Ok(Some((d, until))) = this.read_with(cx, |shell, _| shell.launch_here) else {
                    return;
                };
                if d != display || std::time::Instant::now() > until {
                    return;
                }
                let seen = known.clone();
                let fresh: Vec<_> = cx
                    .background_executor()
                    .spawn(async move {
                        let mut layout = None;
                        windows::all()
                            .into_iter()
                            .filter(|w| w.layer == 0 && !seen.contains(&w.target.window_id))
                            // Capture the initial layout before any blocking
                            // lookups or AX moves for this batch of windows.
                            .map(|w| {
                                let start = HomePosition::capture(
                                    w.bounds,
                                    layout.get_or_insert_with(cg::screens),
                                    windows::unheld_lifetime,
                                );
                                (w.target, w.app, start)
                            })
                            .filter(|(target, _, _)| {
                                !windows::on_virtual_display(target.window_id)
                                    && !app::is_launcher(target.pid)
                            })
                            .collect()
                    })
                    .await;
                for (target, app, start) in fresh {
                    known.insert(target.window_id);
                    if opened.is_some_and(|pid| pid != target.pid) {
                        continue;
                    }
                    if opened.is_none() {
                        opened = Some(target.pid);
                        this.update(cx, |shell, _| {
                            shell.launch_here =
                                Some((display, std::time::Instant::now() + Duration::from_secs(2)));
                        })
                        .ok();
                    }
                    tracing::info!(
                        "window {} of {app} opened from the launcher: to display {display_id}",
                        target.window_id
                    );
                    // Off the user's screen first: the Handover below asks
                    // AeroSpace where the window was before it moves it,
                    // and each question to AeroSpace takes a while.
                    cx.background_executor()
                        .spawn(async move {
                            if let Err(error) = ax::move_into(target, cg::display_bounds(display)) {
                                tracing::info!("transit: the window did not move: {error:?}");
                            }
                        })
                        .await;
                    this.update(cx, |_, cx| {
                        Self::hand_over_from(
                            target,
                            Source::Captured(start),
                            display,
                            false,
                            None,
                            cx,
                        );
                    })
                    .ok();
                }
            }
        })
        .detach();
    }

    /// Tests: the stage, while it is still the display a script made for
    /// it as session `stage` on an isolated instance, and the agent hasn't
    /// ended it. None for anything else.
    #[cfg(debug_assertions)]
    pub(crate) fn stage_display(&self, cx: &App) -> Option<DisplayId> {
        let id = self.test_stage(cx)?;
        let core = self.core.read(cx);
        core.displays
            .get(id)
            .is_some_and(|d| d.is_live() && self.known.contains(&id))
            .then_some(id)
    }

    /// Tests: the stage, while `debugShow stage` named a virtual display
    /// that session `stage` made. Ended or not: a script may end it.
    pub(super) fn test_stage(&self, cx: &App) -> Option<DisplayId> {
        let id = self.stage?;
        let core = self.core.read(cx);
        let d = core.displays.get(id)?;
        let made_for_stage = d
            .owner
            .as_ref()
            .is_some_and(|o| o.session_key == STAGE_SESSION);
        (d.kind == crate::model::DisplayKind::Virtual && made_for_stage).then_some(id)
    }

    /// Tests: Err unless display `id` may become the stage: a live virtual
    /// Agent Display of this isolated instance that session `stage` made
    /// (`open_stage`). Never one of the user's screens or an agent's
    /// display, which the update gate and panels must keep seeing as such.
    pub(super) fn check_stage(&self, id: DisplayId, cx: &App) -> Result<(), String> {
        if agent_screen_mcp::endpoint::instance().is_none() {
            return Err("a stage needs an isolated instance (AGENTSCREEN_INSTANCE)".into());
        }
        let core = self.core.read(cx);
        let d = core
            .displays
            .get(id)
            .ok_or_else(|| format!("no display {id}"))?;
        if d.kind != crate::model::DisplayKind::Virtual || !self.known.contains(&id) {
            return Err(format!("display {id} is not an Agent Display"));
        }
        if !d.is_live() {
            return Err(format!("display {id} has ended"));
        }
        if d.owner.as_ref().map(|o| o.session_key.as_str()) != Some(STAGE_SESSION) {
            return Err(format!(
                "display {id} wasn't made by session {STAGE_SESSION}"
            ));
        }
        Ok(())
    }
}
