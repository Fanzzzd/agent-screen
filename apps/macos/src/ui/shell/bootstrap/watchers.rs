use super::super::Shell;
use super::super::setup_permissions::ListScan;
use crate::core::Core;
use crate::mac::assist;
use crate::mac::permissions;
use crate::model::Display;
use gpui::{App, AppContext, AsyncApp, WeakEntity};
use std::time::Duration;

pub(super) fn spawn_permission_watcher(checked: WeakEntity<Shell>, cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            let (fast, complete) = checked
                .update(cx, |shell, _| {
                    (
                        shell.perm_wait.watching_settings(shell.setup.is_some()),
                        shell.permissions.ready(),
                    )
                })
                .unwrap_or((false, false));
            let wait = if fast {
                400
            } else if complete {
                10_000
            } else {
                2_000
            };
            cx.background_executor()
                .timer(Duration::from_millis(wait))
                .await;
            let (watch_settings, inspect_list) = checked
                .update(cx, |shell, _| {
                    let watch = shell.perm_wait.watching_settings(shell.setup.is_some());
                    let inspect = shell
                        .perm_wait
                        .should_scan_list(shell.permissions, assist::now_ms());
                    (watch, inspect)
                })
                .unwrap_or((false, false));
            // Both ask WindowServer, which can keep them waiting a second.
            let (now, settings, list_scan) = cx
                .background_spawn(async move {
                    let now = permissions::status();
                    let settings = watch_settings.then(assist::look);
                    let list_scan = match settings {
                        Some(s)
                            if inspect_list
                                && now.accessibility
                                && !now.screen
                                && s.running
                                && s.front
                                && !s.has_sheet =>
                        {
                            ListScan::Done(s.pid.and_then(assist::inspect_screen_recording_list))
                        }
                        _ => ListScan::Skipped,
                    };
                    (now, settings, list_scan)
                })
                .await;
            if checked
                .update(cx, |shell, cx| {
                    shell.check_permissions(now, settings, list_scan, cx);
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
}

/// Windows come and go without telling us; recount once a second while Peek
/// or the Viewer shows the counts. When completely idle (no displays, no
/// visible panels, no active Input Queue work), back off to 5 s so the idle
/// app wakes rarely; Core notifications still wake sync immediately.
pub(super) fn spawn_housekeeping_loop(counted: WeakEntity<Shell>, cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            let active = counted
                .update(cx, |shell, cx| {
                    let core = shell.core.read(cx);
                    !core.displays.list.is_empty()
                        || shell.peek.shown()
                        || shell.viewer_open
                        || shell.loan_running
                        || shell.restoring
                        || core.input_queue.queue.grant().is_some()
                        || core.input_queue.queue.pending_end().is_some()
                        || core.input_queue.queue.waiting().next().is_some()
                        || !crate::mac::real_input::watching()
                })
                .unwrap_or(false);
            cx.background_executor()
                .timer(Duration::from_secs(if active { 1 } else { 5 }))
                .await;
            if counted
                .update(cx, |shell, cx| {
                    shell.core.update(cx, |core, cx| {
                        // Not short-circuited: both note what changed.
                        let ticked = core.input_queue.tick();
                        if core.input_queue.waiting_changed() | ticked {
                            cx.notify();
                        }
                    });
                    shell.tick_driving = true;
                    shell.drive_queue(cx);
                    shell.tick_driving = false;
                    shell.front_by_mode(cx);
                    shell.refresh_counts(cx);
                    if shell.icon_rect().is_some() {
                        crate::mac::native::StatusIcon::keep_place();
                    }
                    // A Review Display closes once its last window goes,
                    // whenever that happens, and so does the Transit
                    // Display, whose windows' apps may quit or close them.
                    let displays = &shell.core.read(cx).displays;
                    if displays.transit.display.is_some()
                        || displays.list.iter().any(Display::is_ended)
                    {
                        shell.core.update(cx, Core::sweep_ended);
                    }
                    // The front app on the display can change any time.
                    shell.refresh_menu_bar(cx);
                    // A Web Preview or a waiting agent runs streams with
                    // Peek and the Viewer closed.
                    shell
                        .streams
                        .update(cx, |streams, cx| streams.refresh_filters(1, cx));
                    shell.phone_ticks = shell.phone_ticks.wrapping_add(1);
                    if shell.phone_ticks.is_multiple_of(5) {
                        shell.refresh_phones(cx);
                    }
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
}
