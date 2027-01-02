use super::menus::name;
use super::{By, Shell, main_screen_name};
use crate::core::Core;
use crate::core::handover::in_flight::{Moving, owed};
use crate::dismissal::{self, Item};
use crate::i18n::t;
use crate::mac::native;
use crate::mac::windows::{self, LeftWhen};
use crate::model::{DisplayId, EndReason, GivenBack, WindowTarget};
use crate::ui::peek;
use crate::ui::viewer::Sheet;
use agent_screen_model::stranding::{Placement, Return};
use gpui::{Context, Task};
use std::time::Duration;

/// The dismissal plan without the windows that go on by Window Turn as the
/// display ends: back to the session they were taken from, or to one
/// waiting (`Displays::turn_leaving`, ADR 0030). Dismissing neither closes
/// them nor sends them home.
fn without_turns(mut items: Vec<Item>, leaving: &[u32]) -> Vec<Item> {
    items.retain(|i| !leaving.contains(&i.target.window_id));
    items
}

impl Shell {
    /// Close a display: ask on the Viewer what happens to its windows,
    /// unless there is nothing to ask.
    pub(super) fn dismiss_display(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        // Asked again while the question is up: keep the user's choices.
        let asking = self.viewer.as_ref().is_some_and(|(viewer, _)| {
            viewer
                .read(cx)
                .is_ok_and(|v| v.sheet.as_ref().is_some_and(|s| s.display == id))
        });
        if asking {
            self.open_viewer(id, By::User, cx);
            self.take_keyboard();
            return;
        }
        let core = self.core.read(cx);
        let Some(display) = core.displays.get(id) else {
            return;
        };
        let items = without_turns(dismissal::plan(display), &core.displays.turn_leaving(id));
        if !dismissal::needs_confirmation(&items, display) {
            return self.dismiss_now(id, items, cx);
        }
        let sheet = Sheet {
            display: id,
            label: peek::label(core, id),
            agent: display.agent_name().to_string(),
            items,
            live: display.is_live(),
        };
        // The question appears on the Viewer; Peek stays up.
        self.open_viewer(id, By::User, cx);
        let Some((viewer, window)) = self.viewer.clone() else {
            return;
        };
        native::make_key(&window);
        viewer
            .update(cx, |viewer, window, cx| {
                viewer.sheet = Some(sheet);
                window.focus(&viewer.focus, cx);
                cx.notify();
            })
            .ok();
    }

    /// The sheet's answer: the adjusted plan, or None for cancel.
    pub(crate) fn answer_dismiss(&mut self, items: Option<Vec<Item>>, cx: &mut Context<Self>) {
        let Some((viewer, _)) = self.viewer.clone() else {
            return;
        };
        let sheet = viewer.update(cx, |viewer, _, cx| {
            cx.notify();
            let sheet = viewer.sheet.take();
            viewer.leaving.clone_from(&sheet);
            sheet
        });
        self.after(crate::ui::viewer::SHEET_OUT, cx, move |_, cx| {
            viewer
                .update(cx, |viewer, _, cx| {
                    viewer.leaving = None;
                    cx.notify();
                })
                .ok();
        });
        if let (Ok(Some(sheet)), Some(items)) = (sheet, items) {
            self.dismiss_now(sheet.display, items, cx);
        }
    }

    pub(super) fn dismiss_now(&mut self, id: DisplayId, items: Vec<Item>, cx: &mut Context<Self>) {
        // Ending a display moves it behind the live ones, so look first.
        self.viewer_kept
            .closing
            .begin(id, &peek::ordered(self.core.read(cx)));
        self.core
            .update(cx, |core, cx| core.end(id, EndReason::ClosedByUser, cx));
        // The agent may have opened windows while the sheet was up: plan
        // again now it has stopped, keeping the user's choice for each
        // window they saw.
        let leaving = self.core.read(cx).displays.turn_leaving(id);
        let items = match self.core.read(cx).displays.get(id) {
            Some(display) => without_turns(dismissal::plan(display), &leaving)
                .into_iter()
                .map(|mut fresh| {
                    if let Some(seen) = items.iter().find(|i| i.target == fresh.target) {
                        fresh.fate = seen.fate;
                    }
                    fresh
                })
                .collect(),
            None => without_turns(items, &leaving),
        };
        // Closed or sent home, each leaves the agents: no session takes a
        // turn at it or gets it back (ADR 0030).
        self.core.update(cx, |core, _| {
            for item in &items {
                core.displays.turns.forget_held(id, item.target.window_id);
            }
        });
        let main_name = main_screen_name();
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { dismissal::execute(&items, main_name.as_deref()) })
                .await;
            let asking = outcome.asking;
            let stayed = outcome.stayed;
            // A window asking whether to save keeps the display: the
            // question stays on it, in the Viewer, instead of landing on the
            // user's screen once the display goes. The display goes once
            // those windows have closed. One left open without a sheet, as
            // after Cancel, stays on the display, which waits for review.
            if !asking.is_empty() {
                this.update(cx, |shell, cx| shell.open_viewer(id, By::App, cx))
                    .ok();
                let mut calm = 0;
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(500))
                        .await;
                    let left = asking.clone();
                    let (open, sheets) = cx
                        .background_executor()
                        .spawn(async move {
                            let open: Vec<WindowTarget> = left
                                .into_iter()
                                .filter(|t| windows::find(t.window_id).is_some())
                                .collect();
                            let sheets = open.iter().any(|&t| crate::mac::ax::has_sheet(t));
                            (open, sheets)
                        })
                        .await;
                    if open.is_empty() {
                        break;
                    }
                    calm = if sheets { 0 } else { calm + 1 };
                    if calm >= 6 {
                        tracing::info!(
                            "display {id}: a window stayed open without asking; keeping the display"
                        );
                        this.update(cx, |shell, _| shell.viewer_kept.closing.give_up(id))
                            .ok();
                        return;
                    }
                }
            }
            if !stayed.is_empty() {
                tracing::warn!(
                    "display {id}: {} window(s) couldn't leave; keeping the display",
                    stayed.len()
                );
                this.update(cx, |shell, cx| {
                    shell.viewer_kept.closing.give_up(id);
                    shell.open_viewer(id, By::App, cx);
                })
                .ok();
                return;
            }
            let Ok((mut probe_ids, scope)) = this.update(cx, |shell, cx| {
                let mut ids = shell.core.read(cx).spare_ids();
                if !ids.contains(&id) {
                    ids.push(id);
                }
                (ids, shell.core.read(cx).park_scope())
            }) else {
                return;
            };
            let snap = cx
                .background_executor()
                .spawn(async move {
                    let snap = Core::probe_spares(&probe_ids, &scope);
                    probe_ids.clear();
                    snap
                })
                .await;
            this.update(cx, |shell, cx| {
                shell.core.update(cx, |core, cx| {
                    // A window going on by turn is still on it: the display
                    // stays until the mover has taken it off, and the sweep
                    // removes it once empty (ADR 0030).
                    if core.displays.turn_waits_on(id) {
                        tracing::info!(
                            "display {id}: stays until its windows have moved on by turn"
                        );
                        return;
                    }
                    core.remove_with(id, &snap, cx);
                });
            })
            .ok();
        })
        .detach();
    }

    /// Return one window to the user: its old place for a Handover, the
    /// main display otherwise. No Window Access covers it again until the
    /// user says so for it. False when the window couldn't leave the
    /// display: it shows there again, for another try.
    pub(crate) fn take_back(
        &mut self,
        target: WindowTarget,
        id: DisplayId,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let given = self.core.update(cx, |core, cx| {
            crate::control::agent::forget_reopened(target.window_id);
            let out = core.displays.give_back(id, target);
            // Taken back: no Autonomy Mode takes it again (ADR 0025).
            core.autonomy.keep(target.window_id);
            cx.notify();
            out
        });
        self.send_home(target, id, given, cx)
    }

    /// Take Back from the user's own click, of one window or several. Once
    /// every one has gone or failed, one alert names those still on the
    /// display.
    pub(super) fn take_back_for_user(
        &mut self,
        targets: Vec<WindowTarget>,
        id: DisplayId,
        cx: &mut Context<Self>,
    ) {
        // Named now: once it fails, a window may be off the on-screen list.
        let tasks: Vec<_> = targets
            .into_iter()
            .map(|target| {
                let named = windows::find(target.window_id).map(|w| name(&w.app, &w.title));
                (named, target, self.take_back(target, id, cx))
            })
            .collect();
        cx.spawn(async move |_, cx| {
            let mut stuck = Vec::new();
            let mut stuck_ids = Vec::new();
            for (named, window, task) in tasks {
                if !task.await {
                    stuck.push(named);
                    stuck_ids.push(window);
                }
            }
            if stuck.is_empty() {
                return;
            }
            // A window on a Space the display isn't showing can't move
            // until that Space shows; Agent Screen doesn't switch it.
            let spaced = cx
                .background_executor()
                .spawn(async move {
                    stuck_ids.into_iter().any(|target| {
                        windows::presence(id, target)
                            == agent_screen_model::presence::Presence::OtherSpace
                    })
                })
                .await;
            let listed: Vec<String> = stuck.iter().flatten().cloned().collect();
            let names = if listed.is_empty() {
                t("The window", "这个窗口").to_string()
            } else {
                listed.join(", ")
            };
            let (title, text) = if stuck.len() == 1 {
                (
                    tf!(
                        "{names} didn't come back to your screen",
                        "{names} 未能回到你的屏幕"
                    ),
                    t(
                        "It is still on the agent's display. Take Back can try again.",
                        "它仍在 agent 的显示器上，可再点“取回”重试。",
                    ),
                )
            } else {
                (
                    tf!(
                        "{} windows didn't come back to your screen",
                        "{} 个窗口未能回到你的屏幕",
                        stuck.len()
                    ),
                    t(
                        "They are still on the agent's display. Take Back can try again.",
                        "它们仍在 agent 的显示器上，可再点“取回”重试。",
                    ),
                )
            };
            let text = if spaced {
                t(
                    "It is on a desktop the agent's display isn't showing now. Show that desktop in Mission Control, then Take Back again.",
                    "它在 agent 显示器当前未显示的桌面上。请在调度中心切换到那个桌面，再点“取回”。",
                )
            } else {
                text
            };
            let text = if stuck.len() == 1 || listed.is_empty() {
                text.to_string()
            } else {
                format!("{names}\n\n{text}")
            };
            native::alert(&title, &text);
        })
        .detach();
    }

    /// Move a window the model already gave back to its home. Input the
    /// agent queued before goes first, and a move for the agent decided
    /// before can't follow it. Done when the window is home, or when it
    /// couldn't leave the display: then false, and `given`, what the
    /// give-back changed, is put back so the window shows there again.
    pub(crate) fn send_home(
        &mut self,
        target: WindowTarget,
        id: DisplayId,
        given: Option<GivenBack>,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        self.send_home_from(target, id, given, None, cx)
    }

    /// As `send_home`, but a window no longer on display `id` stays where it
    /// is: the agent ending its display must not move a window the user
    /// already works in elsewhere (#161).
    pub(crate) fn send_home_if_there(
        &mut self,
        target: WindowTarget,
        id: DisplayId,
        given: Option<GivenBack>,
        when: LeftWhen,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        self.send_home_from(target, id, given, Some(when), cx)
    }

    fn send_home_from(
        &mut self,
        target: WindowTarget,
        id: DisplayId,
        given: Option<GivenBack>,
        only_from_display: Option<LeftWhen>,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let home = given.as_ref().and_then(GivenBack::home);
        let (ticket, return_lt) = self.core.update(cx, |core, _| {
            // Taking a window back says the app is the user's now: its
            // later windows stay on the user's screen, even one it opens
            // beside a window of its own still on the display.
            core.kept_catches.forget_app(target.pid);
            core.window_left(id, target.window_id);
            let lt = core.displays.get(id).map(|d| d.lifetime);
            if let Some(lt) = lt {
                core.begin_returning_handover(id, lt, target.window_id);
            }
            (core.pending_returns.take_back(id, target.pid), lt)
        });
        // Nor does the agent's cold start of it count any more.
        crate::mac::catch::end_cold_start(id, target.pid);
        // Nor is it the display's to describe once out of sight.
        windows::forget_seen(target.window_id);
        // Keys typed in the Viewer must not follow the window home.
        let forwarder = self.core.update(cx, |core, _| core.forwarder(id));
        let main_name = main_screen_name();
        let moving = Moving {
            id,
            window: target.window_id,
            lifetime: return_lt,
            given,
            ticket: Some(ticket),
        };
        let core = self.core.downgrade();
        let mut moving = owed(moving, core, &cx.to_async(), Core::move_cancelled);
        cx.spawn(async move |this, cx| {
            // After the agent's input already queued for the display.
            forwarder.forget_target(target).await;
            let (left, screen) = cx
                .background_executor()
                .spawn(async move {
                    // The app's new windows go to the screen this window came
                    // from (`cg::return_to`). It is the catch's hint only: the
                    // catch lays each window itself.
                    let placement = home.as_ref().map_or(
                        Placement::Centered {
                            size: agent_screen_model::stranding::DEFAULT_SIZE,
                            near: None,
                        },
                        crate::model::Home::placement,
                    );
                    let screen = match crate::mac::cg::return_to(placement) {
                        Return::Home { screen, .. } | Return::Placed { screen, .. } => {
                            screen.bounds
                        }
                        Return::Stay => {
                            crate::mac::cg::display_bounds(crate::mac::cg::main_display())
                        }
                    };
                    // Only on evidence it left: on screen, off the display.
                    // A minimized window, or one of a hidden app, is off the
                    // on-screen list and still moves home.
                    if only_from_display
                        .is_some_and(|when| windows::already_left(id, target, when))
                    {
                        tracing::info!(
                            "display {id}: window {} already left the display; it stays where it is",
                            target.window_id
                        );
                        return (true, screen);
                    }
                    let left = windows::return_home(target.window_id, || {
                        if only_from_display.is_some() {
                            windows::keep_user_window_above(target);
                        }
                        return_or_release(
                            only_from_display,
                            || dismissal::release_ordered_out(id, target),
                            || dismissal::give_back(target, home.as_ref(), main_name.as_deref()),
                        )
                    });
                    let left = left || dismissal::window_gone(target);
                    (left, screen)
                })
                .await;
            if !left {
                tracing::warn!(
                    "display {id}: window {} didn't leave the display; it shows there again",
                    target.window_id
                );
                this.update(cx, |shell, cx| {
                    shell.core.update(cx, |core, cx| {
                        core.settle_move(&mut moving, false);
                        cx.notify();
                    });
                }).ok();
            } else {
                this.update(cx, |shell, cx| {
                    shell.core.update(cx, |core, _| core.settle_move(&mut moving, true));
                }).ok();
            }
            // The app is the user's either way. Armed once the window is
            // back, on the catch thread: registering asks the app, which
            // may be slow. A failed registration still completes its ticket.
            let catch = crate::mac::catch::Catch::returning(target.pid, id, screen).await;
            this.update(cx, |shell, cx| {
                shell.core.update(cx, |core, cx| {
                    // Still wanted: no Handover or later Take Back of the
                    // app, and the display still there. Otherwise the catch
                    // drops here, and a slow one can't stand in for the
                    // latest Take Back's. The latest replaces the app's
                    // earlier catch, so its screen wins whatever the
                    // order; if it failed to register, the earlier stays.
                    let ticket = moving.ticket.take();
                    let latest = ticket.is_some_and(|t| core.pending_returns.complete(t));
                    if let Some(catch) = catch.filter(|_| latest) {
                        core.returning
                            .retain(|(d, k)| !(*d == id && k.pid() == target.pid));
                        core.returning.push((id, catch));
                    }
                    // The Transit Display closes once its last window left
                    // (ADR 0031).
                    if core.displays.transit.display == Some(id) {
                        core.sweep_ended(cx);
                    }
                });
                shell.refresh_counts(cx);
            }).ok();
            left
        })
    }
}

fn return_or_release(
    when: Option<LeftWhen>,
    release_closed: impl FnOnce() -> Option<bool>,
    give_back: impl FnOnce() -> bool,
) -> bool {
    if when == Some(LeftWhen::OffDisplay)
        && let Some(released) = release_closed()
    {
        return released;
    }
    give_back()
}

#[test]
fn a_failed_transit_move_cannot_turn_a_live_window_into_a_closed_one() {
    let released = || Some(true);
    let stayed = || false;
    assert!(return_or_release(
        Some(LeftWhen::OffDisplay),
        released,
        stayed
    ));
    for when in [
        Some(LeftWhen::AfterTransit),
        Some(LeftWhen::OnAnother),
        None,
    ] {
        assert!(!return_or_release(when, released, stayed));
    }
    assert!(return_or_release(
        Some(LeftWhen::OffDisplay),
        || None,
        || true
    ));
    assert!(!return_or_release(
        Some(LeftWhen::OffDisplay),
        || Some(false),
        || true
    ));
}
