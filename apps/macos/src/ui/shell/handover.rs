use super::{Drag, Shell, beep, contains};
use crate::dismissal;
use crate::mac::native;
use crate::mac::notify::Note;
use crate::mac::{app, cg, notify, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use crate::ui::peek;
use agent_screen_model::access::Authority;
use agent_screen_model::peek as peek_intent;
use agent_screen_model::request::NamedWindow;
use agent_screen_model::stranding::HomePosition;
use gpui::{App, AppContext, Context};
use objc2::MainThreadMarker;
use objc2_foundation::NSRect;
use std::time::{Duration, Instant};

pub(super) enum Source {
    Window(Option<Rect>),
    Captured(HomePosition),
}

impl Source {
    fn home(self, target: WindowTarget) -> Option<crate::model::Home> {
        match self {
            Self::Window(frame) => dismissal::home_of(target, frame),
            Self::Captured(start) => Some(dismissal::home_at(target, start)),
        }
    }
}

impl Shell {
    /// The user typed in a launcher such as Raycast while working in the
    /// Viewer: its panel takes keys without coming to the front, so Agent
    /// Screen still is. The first new window in the next 10 s, and the
    /// windows its app makes in the 2 s after it, go to the Viewer's
    /// display as a Handover (ADR 0007). Typed in after a click on their
    /// own screen, the launcher's apps open there.
    /// An app the agent started made itself the front app, as Electron does
    /// to show a new window: unless the user just acted on it, their app
    /// goes back to the front (issue #67, ADR 0001). A press in the Viewer
    /// makes Agent Screen the front app first, so the Viewer is left alone.
    /// The user brought `pid` to the front, and every window it has is on
    /// Agent Displays, where they can't see it: a notification names those
    /// displays, and a click on it opens the first in the Viewer (#51). At
    /// most once a minute for automatic activation. The displays named.
    ///
    /// `docked`: the user clicked the app's Dock icon, which says they want
    /// it even when it was already the front app and nothing activated
    /// (#51): each explicit click reminds again, without a cooldown.
    pub(crate) fn remind_where(
        &mut self,
        pid: i32,
        docked: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Task<Vec<DisplayId>> {
        if !docked && crate::mac::viewer_input::portal_focus::allows_pid(pid) {
            return gpui::Task::ready(Vec::new());
        }
        let core = self.core.read(cx);
        let places: Vec<(DisplayId, Rect, String)> = core
            .displays
            .virtual_displays()
            .map(|d| (d.id, cg::display_bounds(d.id), d.label()))
            .collect();
        // An app the agent started brings itself to the front, as Electron
        // does: no one to tell, unless the user just used it.
        let agents = crate::mac::devtools::is_agents(pid)
            || core
                .displays
                .virtual_displays()
                .any(|d| d.started.contains(&pid));
        let recent = !peek_intent::reminder_due(
            self.reminded
                .get(&pid)
                .map(|at| u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX)),
            docked,
        );
        if places.is_empty() || recent || pid == crate::num::own_pid() {
            return gpui::Task::ready(Vec::new());
        }
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    if agents && !docked && !crate::mac::catch::user_acted_recently(pid) {
                        return None;
                    }
                    // Windows on screen: an app keeps windows it never
                    // shows, which count for nothing here.
                    let windows: Vec<_> = cg::on_screen_windows()
                        .into_iter()
                        .filter(|w| {
                            w.target.pid == pid
                                && w.layer == 0
                                && w.bounds.width > 40.0
                                && w.bounds.height > 40.0
                        })
                        .collect();
                    let app = windows.first()?.owner_name.clone();
                    let on: Vec<Option<DisplayId>> = windows
                        .iter()
                        .map(|w| {
                            places
                                .iter()
                                .find(|(_, area, _)| area.contains(w.bounds.mid()))
                                .map(|(id, _, _)| *id)
                        })
                        .collect();
                    let ids = agent_screen_model::model::only_on_agent_displays(&on);
                    let labels: Vec<String> = ids
                        .iter()
                        .filter_map(|id| places.iter().find(|p| p.0 == *id))
                        .map(|p| p.2.clone())
                        .collect();
                    // The windows on the first of them, in its points.
                    let first = ids.first().and_then(|id| places.iter().find(|p| p.0 == *id));
                    let frames: Vec<(WindowTarget, Rect)> = first
                        .map(|(_, area, _)| {
                            windows
                                .iter()
                                .filter(|w| area.contains(w.bounds.mid()))
                                .map(|w| {
                                    let b = w.bounds;
                                    (
                                        w.target,
                                        Rect::new(b.x - area.x, b.y - area.y, b.width, b.height),
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Some((app, ids, labels, frames))
                })
                .await;
            let Some((app, ids, places, frames)) =
                found.filter(|(_, ids, _, _)| !ids.is_empty())
            else {
                return Vec::new();
            };
            let shown = this
                .update(cx, |shell, cx| {
                    shell.reminded.insert(pid, Instant::now());
                    shell.remind_in_peek(ids[0], app.clone(), frames, cx)
                })
                .unwrap_or(false);
            tracing::info!("{app} came to the front with its windows only on displays {ids:?}; telling the user");
            if shown {
                return ids;
            }
            // Peek can't come down, as before setup is done: a notification.
            let first = ids[0];
            notify::withdraw_where(first);
            notify::update(first, "", "", Some(Note::Elsewhere { app, places }));
            ids
        })
    }

    /// Peek comes down to show where `app`'s windows are: display `id`'s
    /// tile glows, its windows outlined, and goes after a few seconds
    /// unless the pointer comes onto it. False when Peek can't show.
    fn remind_in_peek(
        &mut self,
        id: DisplayId,
        app: String,
        windows: Vec<(WindowTarget, Rect)>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.permissions.complete() || self.peek.stopped() {
            return false;
        }
        let Some(peek) = self.peek.handle().copied() else {
            return false;
        };
        let remind = peek::Remind {
            display: id,
            app,
            windows,
            seq: self.peek.next_reminder(),
        };
        peek.update(cx, |peek, _, cx| {
            peek.remind = Some(remind);
            cx.notify();
        })
        .ok();
        let effect = self.peek.remind();
        self.apply_peek_effect(effect, cx);
        self.schedule_peek_timer(cx);
        if !self.peek.shown() {
            peek.update(cx, |peek, _, _| peek.remind = None).ok();
        }
        self.peek.shown()
    }

    /// What Peek shows of a reminder now, for scripts: the display, the
    /// app and how many of its windows are outlined.
    pub(crate) fn reminder(&self, cx: &App) -> Option<serde_json::Value> {
        if !self.peek.shown() {
            return None;
        }
        let peek = self.peek.handle()?;
        let peek = peek.read(cx).ok()?;
        let remind = peek.remind.as_ref()?;
        Some(serde_json::json!({
            "displayId": remind.display,
            "app": remind.app,
            "windows": remind.windows.len(),
        }))
    }

    /// Take Back on a reminder: the app's windows come to the user's
    /// screen, and Peek goes.
    pub(crate) fn take_back_reminded(
        &mut self,
        id: DisplayId,
        targets: Vec<WindowTarget>,
        cx: &mut Context<Self>,
    ) {
        self.take_back_for_user(targets, id, cx);
        self.hide_peek(cx);
    }

    /// A left click of the user's outside Agent Screen: on an app's Dock
    /// icon, where its windows are. The app may already be the front app,
    /// so no activation says so.
    pub(crate) fn user_clicked(
        &mut self,
        at: (f64, f64),
        cx: &mut Context<Self>,
    ) -> gpui::Task<Vec<DisplayId>> {
        if self
            .core
            .read(cx)
            .displays
            .virtual_displays()
            .next()
            .is_none()
        {
            return gpui::Task::ready(Vec::new());
        }
        cx.spawn(async move |this, cx| {
            let pids = cx
                .background_executor()
                .spawn(async move {
                    let dock = app::dock_pid()?;
                    let name = crate::mac::ax::dock_app_at(dock, at)?;
                    Some(app::pids_named(&name))
                })
                .await
                .unwrap_or_default();
            let mut told = Vec::new();
            for pid in pids {
                let Ok(task) = this.update(cx, |shell, cx| shell.remind_where(pid, true, cx))
                else {
                    break;
                };
                told.extend(task.await);
            }
            told
        })
    }

    /// Place one of the user's windows onto a display, remembering where
    /// it was so Dismissal can put it back. `gave`: the user picked it with
    /// Give, in the Viewer or on the Help Card, which also answers the
    /// display's Help Request (ADR 0015). A Window Request's Hand Over, a
    /// drag and the launcher rule don't.
    pub(crate) fn hand_over(
        target: WindowTarget,
        frame: Option<Rect>,
        id: DisplayId,
        gave: bool,
        cx: &mut Context<Self>,
    ) {
        Self::hand_over_with_seq(target, frame, id, gave, None, cx);
    }

    pub(crate) fn hand_over_with_seq(
        target: WindowTarget,
        frame: Option<Rect>,
        id: DisplayId,
        gave: bool,
        request_seq: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        Self::hand_over_from(target, Source::Window(frame), id, gave, request_seq, cx);
    }

    pub(super) fn hand_over_from(
        target: WindowTarget,
        source: Source,
        id: DisplayId,
        gave: bool,
        request_seq: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let mtm = MainThreadMarker::new().expect("main thread");
        let screen = app::screen_name(id, mtm);
        cx.spawn(async move |this, cx| {
            // Its names, for the agent whose Help Request it answers.
            let (home, named) = cx
                .background_executor()
                .spawn(async move {
                    let named = gave.then(|| {
                        let found = windows::find_any(target.window_id);
                        NamedWindow {
                            target,
                            app: found.as_ref().map(|w| w.app.clone()).unwrap_or_default(),
                            title: found.map(|w| w.title).unwrap_or_default(),
                        }
                    });
                    (source.home(target), named)
                })
                .await;
            let claimed = this
                .update(cx, |shell, cx| {
                    shell.core.update(cx, |core, cx| {
                        if claim_refused(core, id, target, request_seq) {
                            return None;
                        }
                        let lt = core.displays.get(id)?.lifetime;
                        let live_flag = core.live_flag(id, lt)?;
                        let seq_guard = request_seq.map(|s| (core.window_request_atomic(id), s));
                        let ticket = core
                            .displays
                            .hand_over(id, target, &Authority::User, home)
                            .ok()?;
                        // Block any in-flight reopen rollback from moving this
                        // window while this explicit Hand Over is running (#413).
                        let handover_guard =
                            crate::control::agent::begin_reopen_handover(target.window_id);
                        cx.notify();
                        // A Take Back after this wins over the move.
                        Some((
                            ticket,
                            windows::times_returned(target.window_id),
                            lt,
                            live_flag,
                            seq_guard,
                            handover_guard,
                        ))
                    })
                })
                .ok()
                .flatten();
            let Some((ticket, seen, lt, live_flag, seq_guard, _handover_guard)) = claimed else {
                return;
            };
            let placed = cx
                .background_executor()
                .spawn(async move {
                    windows::place_handed_over_if(
                        target,
                        id,
                        screen.as_deref(),
                        seen,
                        false,
                        || {
                            live_flag.load(std::sync::atomic::Ordering::Acquire)
                                && seq_guard.as_ref().is_none_or(|(a, s)| {
                                    a.load(std::sync::atomic::Ordering::Acquire) == *s
                                })
                        },
                    )
                })
                .await;
            let physically_on_id = if placed.is_err() {
                cx.background_executor()
                    .spawn(async move { windows::physically_on_display(id, target) })
                    .await
            } else {
                false
            };
            let recovered = placed.as_ref().ok().copied().unwrap_or_default();
            this.update(cx, |shell, cx| {
                let landed = shell.core.update(cx, |core, cx| {
                    cx.notify();
                    let same_lt = core.displays.get(id).is_some_and(|d| d.lifetime == lt);
                    if placed.is_err() && !(physically_on_id && same_lt) {
                        // Put back what the claim changed, unless a Take
                        // Back came since.
                        core.displays.abandon_hand_over(id, &ticket);
                        return false;
                    }
                    if let Some(frame) = recovered.docked {
                        core.displays.note_docked(id, &ticket, frame);
                    }
                    if let Some(space) = recovered.space {
                        core.displays.note_space(id, &ticket, space);
                    }
                    let landed = core.displays.commit_hand_over(id, &ticket, named);
                    if landed {
                        // The user's own Handover: no longer a Kept Window or
                        // an unconsented reopened window (#413).
                        core.autonomy.release(target.window_id);
                        crate::control::agent::forget_reopened(target.window_id);
                        // Handed over again: the app's late windows are the
                        // agent's to have, not to send back.
                        core.returning
                            .retain(|(d, k)| !(*d == id && k.pid() == target.pid));
                        core.pending_returns.hand_over(id, target.pid);
                        // Taken from the Transit Display: it closes once
                        // empty (ADR 0031).
                        core.close_transit_if_empty(cx);
                    }
                    landed
                });
                match placed {
                    Ok(_) if landed => shell.flash(cx),
                    Ok(_) => {}
                    Err(_) if landed => shell.flash(cx),
                    Err(error) => {
                        tracing::warn!("handover of window {} failed: {error}", target.window_id);
                        beep();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// A brief accent ring once a Handover landed.
    fn flash(&mut self, cx: &mut Context<Self>) {
        let Some((viewer, _)) = self.viewer.clone() else {
            return;
        };
        viewer
            .update(cx, |viewer, _, cx| {
                viewer.flash_until = Some(Instant::now() + Duration::from_millis(450));
                cx.notify();
            })
            .ok();
        self.after(Duration::from_millis(470), cx, move |shell, cx| {
            if let Some((viewer, _)) = &shell.viewer {
                viewer.update(cx, |_, _, cx| cx.notify()).ok();
            }
            shell.refresh_counts(cx);
        });
    }

    /// Where a dragged window can be dropped: the open card of a display
    /// that is not over. Cocoa coordinates.
    fn drop_rect(&self, cx: &App) -> Option<NSRect> {
        let id = self.viewer_display.filter(|_| self.viewer_open)?;
        let display = self.core.read(cx).displays.get(id)?;
        if display.is_ended() {
            return None;
        }
        self.viewer.as_ref().map(|(_, w)| native::frame(w))
    }

    // Title-bar drags belong to WindowServer and the dragged app, so the
    // watcher only observes: the window under the mouse-down point is the
    // candidate, and it counts as dragged once its frame has moved. The
    // window list is read at the first drag event, not on every click.

    pub(super) fn drag_began(&mut self, at: (f64, f64)) {
        self.drag = None;
        self.drag_from = self.viewer_open.then_some(at);
    }

    /// Find the window the drag started on.
    /// The user's window under a drag that began at `at`, found off the UI
    /// thread: the window list can wait on WindowServer.
    fn drag_candidate(&mut self, at: (f64, f64), cx: &mut Context<Self>) {
        let point = (at.0, native::primary_height() - at.1);
        let agent: Vec<Rect> = self
            .known
            .iter()
            .map(|&id| cg::display_bounds(id))
            .collect();
        if agent.iter().any(|r| r.contains(point)) {
            return;
        }
        let own = crate::num::own_pid();
        cx.spawn(async move |shell, cx| {
            let hit = cx
                .background_spawn(async move {
                    let hit = windows::all()
                        .into_iter()
                        .find(|w| w.bounds.contains(point) && w.target.pid != own)?;
                    // A screen can move before the drop. Save the display
                    // with the frame while both describe the drag's start.
                    Some(Drag {
                        target: hit.target,
                        start: dismissal::home_position(hit.bounds),
                        last_check: Instant::now(),
                    })
                })
                .await;
            shell
                .update(cx, |shell, _| {
                    shell.drag = hit;
                })
                .ok();
        })
        .detach();
    }

    /// Whether the dragged window has moved from where the drag began.
    /// Moved, not resized: a resize from the left or top edge keeps the
    /// opposite edge still. A tiled window that grows back to its old size
    /// as it's dragged away still moves both. Blocking.
    fn dragged(target: WindowTarget, frame: Rect) -> bool {
        windows::find(target.window_id).is_some_and(|w| {
            let (b, f) = (&w.bounds, &frame);
            let moved_x = (b.x - f.x).abs() > 4.0 && (b.max_x() - f.max_x()).abs() > 4.0;
            let moved_y = (b.y - f.y).abs() > 4.0 && (b.max_y() - f.max_y()).abs() > 4.0;
            moved_x || moved_y
        })
    }

    pub(super) fn drag_moved(&mut self, at: (f64, f64), cx: &mut Context<Self>) {
        if let Some(from) = self.drag_from.take() {
            self.drag_candidate(from, cx);
        }
        let Some(drag) = &mut self.drag else { return };
        if drag.last_check.elapsed() < Duration::from_millis(50) {
            return;
        }
        drag.last_check = Instant::now();
        let (target, frame) = (drag.target, drag.start.frame);
        if !self.drop_rect(cx).is_some_and(|r| contains(r, at)) {
            self.set_drop_hover(false, cx);
            return;
        }
        cx.spawn(async move |shell, cx| {
            let moved = cx
                .background_spawn(async move { Self::dragged(target, frame) })
                .await;
            shell
                .update(cx, |shell, cx| {
                    // Unless the drag ended meanwhile.
                    if shell.drag.as_ref().is_some_and(|d| d.target == target) {
                        shell.set_drop_hover(moved, cx);
                    }
                })
                .ok();
        })
        .detach();
    }

    pub(super) fn drag_ended(&mut self, at: (f64, f64), cx: &mut Context<Self>) {
        self.drag_from = None;
        let over = self.drop_rect(cx).is_some_and(|r| contains(r, at));
        let drag = self.drag.take();
        self.set_drop_hover(false, cx);
        let (Some(drag), Some(id), true) = (drag, self.viewer_display, over) else {
            return;
        };
        cx.spawn(async move |shell, cx| {
            let (target, frame) = (drag.target, drag.start.frame);
            let dropped = cx
                .background_spawn(async move { Self::dragged(target, frame) })
                .await;
            if !dropped {
                return;
            }
            // Let the window manager finish its own drop handling first, or
            // it re-tiles the window after we move it.
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            shell
                .update(cx, |_, cx| {
                    Self::hand_over_from(target, Source::Captured(drag.start), id, false, None, cx);
                })
                .ok();
        })
        .detach();
    }

    fn set_drop_hover(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.drop_hover == on {
            return;
        }
        self.drop_hover = on;
        if let Some((viewer, _)) = &self.viewer {
            viewer
                .update(cx, |viewer, _, cx| {
                    viewer.drop_target = on;
                    cx.notify();
                })
                .ok();
        }
    }
}

/// A deferred Window Request card asked for a user window: it is no longer
/// the current request, or another display took the window while `home_of`
/// ran. Refuse to steal it with `Authority::User` without a card naming the
/// new holder (#414).
fn claim_refused(
    core: &crate::core::Core,
    id: DisplayId,
    target: WindowTarget,
    request_seq: Option<u64>,
) -> bool {
    let Some(seq) = request_seq else {
        return false;
    };
    !core.is_current_window_request(id, seq)
        || core
            .displays
            .list
            .iter()
            .any(|d| d.id != id && core.displays.transit.display != Some(d.id) && d.holds(target))
        || core
            .displays
            .turns
            .slot(target.window_id)
            .is_some_and(|s| s.holder != id)
}
