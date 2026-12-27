use super::windows_debug::transit_state;
use super::{Args, AsyncApp, ControlError, Core, Entity, Value, display, json, off, usable};
use crate::control::server::cast;
use crate::mac::cg;
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::held::{Held, Place};
use agent_screen_model::menu_press::{MenuPath, MenuStep};
use agent_screen_model::request::NamedWindow;
use std::time::Duration;

/// The side setting as the e2e scripts read it: the side in effect, the
/// mode, the side Universal Control asks for, and whether the file exists.
fn park_state(
    shell: &gpui::WeakEntity<crate::ui::shell::Shell>,
    changed: bool,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let (park, recommended) = shell
        .update(cx, |shell, cx| shell.park_state(cx))
        .map_err(|e| ControlError::failed(e.to_string()))?;
    Ok(json!({
        "changed": changed,
        "side": crate::mac::display::side().as_str(),
        "settingSide": park.side.as_str(),
        "mode": park.mode.as_str(),
        "recommended": recommended.map(agent_screen_model::arrangement::Side::as_str),
        "saved": crate::park_side::saved(),
    }))
}

pub(super) async fn debug_displays_state(cx: &mut AsyncApp) -> Result<Value, ControlError> {
    let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
    let open = shell
        .update(cx, |shell, cx| shell.displays_state(cx))
        .map_err(|e| ControlError::failed(e.to_string()))?;
    if let Some(state) = open {
        return Ok(state);
    }
    let names = crate::mac::native::screen_names();
    let snapshot = off(cx, move || crate::mac::uc::snapshot(&names)).await;
    let mut state = crate::ui::displays::snapshot_json(&snapshot);
    state["window"] = json!({ "open": false });
    Ok(state)
}

/// The Displays window's arrangement editor, as the user drives it:
/// `action` drag (`id`, `x`, `y`: the top-left corner the screen
/// would take before it snaps), select, main (`id`), reset, or
/// apply, which a script may run on a preview only (`fail` makes it
/// fail as macOS would). A drag with `hold` stays under way, as with
/// the button down, until `drop`. The window must be open.
pub(super) fn debug_displays_arrange(
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let action = p.require_str("action")?;
    let id = p.int("id").map(cast::display_id);
    let to = p.number("x").zip(p.number("y"));
    let fail = p.flag("fail");
    let hold = p.flag("hold");
    match crate::ui::shell::current() {
        None => Err(ControlError::failed("no UI")),
        Some(shell) => shell
            .update(cx, |shell, cx| {
                shell.displays_arrange(action, id, to, fail, hold, cx)
            })
            .map_err(|e| ControlError::failed(e.to_string()))
            .and_then(|r| r.map_err(ControlError::invalid)),
    }
}

pub(super) async fn debug_show(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let surface = p.string("surface").unwrap_or_else(|| "viewer".into());
    if surface == "parking-edge" {
        let mask = crate::mac::edge_mask::preview()
            .ok_or_else(|| ControlError::failed("no safe screen edge for a parking mask"))?;
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            drop(mask);
        })
        .detach();
        return Ok(json!({}));
    }
    let id = cast::display_id(p.int("displayId").unwrap_or(0));
    // The glow and Input Bar previews show on the user's real screens, and
    // the Input Queue, Autonomy and saved-setting surfaces answer for the
    // user: `debug_gate` keeps them to the e2e instance.
    // Settings' Autonomy pane with the notice launch shows after it reset a
    // setting whose seal didn't check (ADR 0036); the plain pane drops it.
    let seal_preview = match surface.as_str() {
        "setup-pane-autonomy-seal-reset" => Some(Some(crate::autonomy::SealNotice::Unverified)),
        "setup-pane-autonomy-seal-update" => Some(Some(crate::autonomy::SealNotice::Updated)),
        "setup-pane-autonomy" => Some(None),
        _ => None,
    };
    let surface = match seal_preview {
        Some(notice) => {
            crate::autonomy::preview_seal_notice(notice);
            "setup-pane-autonomy".to_string()
        }
        None => surface,
    };
    if let Some(shown) = on_stage_or_waiting(core, connection, p, id, &surface, cx)? {
        return Ok(shown);
    }
    queue_previews(core, connection, p, id, &surface, cx)?;
    if let Some(shown) = settings_surfaces(core, id, &surface, cx)? {
        wait_dock_opens(cx).await;
        return Ok(shown);
    }
    if let Some(shown) = waiting_surfaces(core, p, id, &surface, cx)? {
        return Ok(shown);
    }
    if let Some(shown) = window_request_card(core, p, id, &surface, cx).await? {
        return Ok(shown);
    }
    // `x` and `y`, in global top-left points, open a Give or Take
    // Back menu there instead of at the pointer.
    let menu_at = p.number("x").zip(p.number("y"));
    let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
    shell
        .update(cx, |shell, cx| {
            shell.debug_menu_at = menu_at;
            shell.debug_phone = p.string("phoneId").filter(|s| !s.is_empty());
            let shown = shell.debug_show(&surface, id, cx);
            // A surface that opened no menu leaves no point for
            // the next real one.
            shell.debug_menu_at = None;
            shell.debug_phone = None;
            shown
        })
        .map_err(|e| ControlError::failed(e.to_string()))?
        .map_err(ControlError::invalid)?;
    wait_dock_opens(cx).await;
    cx.background_executor()
        .timer(Duration::from_millis(900))
        .await;
    Ok(json!({}))
}

async fn wait_dock_opens(cx: &mut AsyncApp) {
    let Some(shell) = crate::ui::shell::current() else {
        return;
    };
    let pending = shell
        .update(cx, |shell, _| shell.pending_window_opens())
        .unwrap_or_default();
    for open in pending {
        open.await.ok();
    }
}

fn on_stage_or_waiting(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    id: DisplayId,
    surface: &str,
    cx: &mut AsyncApp,
) -> Result<Option<Value>, ControlError> {
    #[cfg(debug_assertions)]
    if surface == "userStage" {
        usable(core, connection, p, id, None, cx)?;
        let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
        let selected = shell
            .update(cx, |shell, cx| shell.stage_display(cx) == Some(id))
            .unwrap_or(false);
        let held = core.read_with(cx, |c, _| c.displays.get(id).is_some());
        if !held || !selected || !cg::is_agent_screen(id) || !cg::is_online(id) {
            return Err(ControlError::invalid(
                "userStage requires this session's selected live stage display",
            ))
            .map(Some);
        }
        cg::debug_user_stage(id, connection);
        return Ok(Some(json!({})));
    }
    // The display's Window Turn line on its tile (ADR 0030): who waits
    // for its window, or where its window is for now.
    if surface == "turn-line" {
        display(core, p, true, cx)?;
        return Ok(Some(core.read_with(
            cx,
            |c, _| json!({ "line": crate::ui::status::turn_line(c, id) }),
        )));
    }
    // An action that has waited 15 s for the user to leave an app, as
    // its display's card and the Viewer header say. It never runs.
    if surface == "waiting-line" {
        usable(core, connection, p, id, None, cx)?;
        let app = p.string("app").unwrap_or_else(|| "Dia".into());
        core.update(cx, |c, cx| -> Result<(), ControlError> {
            let owner = c
                .input_queue
                .owner(id, connection)
                .map_err(ControlError::invalid)?;
            c.input_queue
                .preview_waiting(owner, app)
                .map_err(ControlError::invalid)?;
            cx.notify();
            Ok(())
        })?;
        return Ok(Some(json!({})));
    }
    Ok(None)
}

fn submit_preview(
    core: &Entity<Core>,
    connection: u64,
    id: DisplayId,
    (op, reason): (String, &str),
    detach: bool,
    cx: &mut AsyncApp,
    build: impl FnOnce(&Core) -> Option<agent_screen_model::input_queue::Plan>,
) -> Result<(), ControlError> {
    core.update(cx, |c, cx| {
        let owner = c
            .input_queue
            .owner(id, connection)
            .map_err(ControlError::invalid)?;
        let plan = build(c);
        let request = c
            .input_queue
            .submit(owner, op, reason.into(), plan)
            .map_err(ControlError::invalid)?;
        if detach && let Some(seat) = c.input_queue.submitter_seat(request) {
            c.input_queue.detach(request, seat);
        }
        cx.notify();
        Ok(())
    })
}

fn queue_previews(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    id: DisplayId,
    surface: &str,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    if matches!(
        surface,
        "input-queue"
            | "input-queue-approved"
            | "input-queue-drags"
            | "input-queue-running"
            | "input-queue-click"
            | "input-queue-menu"
            | "input-queue-allow"
            | "input-queue-decline"
            | "input-bar-stop"
    ) {
        usable(core, connection, p, id, None, cx)?;
        // A new preview's steps replace an earlier preview's.
        if !matches!(
            surface,
            "input-queue-allow" | "input-queue-decline" | "input-bar-stop"
        ) {
            crate::ui::cards::help::preview_steps(Vec::new());
        }
    }
    if surface == "input-queue-menu" {
        let path = ["Go", "Back"]
            .into_iter()
            .map(|title| MenuStep::new(vec![title.into()], 0))
            .collect::<Option<Vec<_>>>()
            .and_then(|steps| MenuPath::new(false, steps))
            .ok_or_else(|| ControlError::failed("the preview names no menu item"))?;
        let item = agent_screen_model::input_queue::MenuItem {
            target: WindowTarget {
                pid: 0,
                window_id: 0,
            },
            area: cg::display_bounds(id),
            app: p.string("app").unwrap_or_else(|| "Slack".into()),
            path,
        };
        submit_preview(
            core,
            connection,
            id,
            (
                format!("preview-menu:{id}"),
                "Preview a menu item that needs a real click",
            ),
            true,
            cx,
            |_| Some(agent_screen_model::input_queue::Plan::MenuItem(item)),
        )?;
    }
    if matches!(surface, "input-queue-drags" | "input-queue-running") {
        preview_drags(core, connection, p, id, cx)?;
    }
    // A click with `presses` (1 to 3, default 1) in `app`'s window
    // `title` (default WeCom, Chats), on a chat list's row. Its
    // call never waits, so it never runs, even allowed.
    if surface == "input-queue-click" {
        let presses = p.int("presses").unwrap_or(1);
        submit_preview(
            core,
            connection,
            id,
            (
                format!("preview-click:{id}"),
                "Preview a click that needs the real pointer",
            ),
            true,
            cx,
            |c| {
                Some(agent_screen_model::input_queue::Plan::Click(preview_click(
                    cg::display_bounds(id),
                    presses,
                    p,
                    c.input_queue.now(),
                )))
            },
        )?;
    }
    // Allow itself, through the shell, comes after this.
    if matches!(surface, "input-queue" | "input-queue-approved") {
        submit_preview(
            core,
            connection,
            id,
            (
                format!("preview:{id}"),
                "Preview a queued drag on this display",
            ),
            false,
            cx,
            |_| None,
        )?;
    }
    Ok(())
}

fn preview_drags(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let count = cast::count(p.int("count").unwrap_or(3).clamp(1, 3));
    core.update(cx, |c, cx| -> Result<(), ControlError> {
        let owner = c
            .input_queue
            .owner(id, connection)
            .map_err(ControlError::invalid)?;
        let area = cg::display_bounds(id);
        // The design's paths, on a 1280 by 800 board.
        let paths = [
            ((450.0, 179.0), (1094.0, 320.0)),
            ((450.0, 269.0), (772.0, 232.0)),
            ((260.0, 500.0), (340.0, 500.0)),
        ];
        let at = |(x, y): (f64, f64)| {
            (
                area.x + x / 1280.0 * area.width,
                area.y + y / 800.0 * area.height,
            )
        };
        let drags = paths.into_iter().take(count).map(|(from, to)| {
            agent_screen_model::input_queue::Plan::Drag(agent_screen_model::input_queue::Drag {
                target: WindowTarget {
                    pid: 0,
                    window_id: 0,
                },
                frame: area,
                drop: WindowTarget {
                    pid: 0,
                    window_id: 0,
                },
                drop_frame: area,
                from_pid: 0,
                to_pid: 0,
                area,
                from: at(from),
                to: at(to),
                flags: 0,
                aim: None,
            })
        });
        let click = p.int("presses").map(|presses| {
            agent_screen_model::input_queue::Plan::Click(preview_click(
                area,
                presses,
                p,
                c.input_queue.now(),
            ))
        });
        let mut plans = drags.chain(click);
        // A session waits on one request at a time, so the
        // first is a real request and the rest only show.
        let first = plans.next().expect("one preview drag");
        let request = c
            .input_queue
            .submit(
                owner,
                format!("preview-drag:{id}"),
                "Preview a drag that needs the real pointer".into(),
                Some(first),
            )
            .map_err(ControlError::invalid)?;
        if let Some(seat) = c.input_queue.submitter_seat(request) {
            c.input_queue.detach(request, seat);
        }
        crate::ui::cards::help::preview_steps(plans.map(|plan| (id, plan)).collect());
        cx.notify();
        Ok(())
    })?;
    Ok(())
}

fn settings_surfaces(
    core: &Entity<Core>,
    id: DisplayId,
    surface: &str,
    cx: &mut AsyncApp,
) -> Result<Option<Value>, ControlError> {
    // The side Agent Displays park on (ADR 0026), as a click on that
    // segment of Settings' row, without opening Settings; or Settings
    // opened at the row. The e2e instance only: a test never moves the
    // developer's displays.
    // The Transit Display's tile in Peek, held open, or Settings at its
    // row; both answer what waits there (ADR 0031).
    if matches!(surface, "transitTile" | "transitSetting") {
        let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
        let shown = if surface == "transitTile" {
            "peek"
        } else {
            "setup-pane-displays"
        };
        shell
            .update(cx, |shell, cx| shell.debug_show(shown, id, cx))
            .map_err(|e| ControlError::failed(e.to_string()))?
            .map_err(ControlError::failed)?;
        return Ok(Some(core.read_with(cx, |c, _| transit_state(c))));
    }
    if let Some(choice) = match surface {
        "setup-displays" => Some(None),
        "displays-auto" | "displays-left" | "displays-right" => {
            Some(agent_screen_model::arrangement::ParkChoice::parse(
                surface.trim_start_matches("displays-"),
            ))
        }
        _ => None,
    } {
        let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
        let changed = shell
            .update(cx, |shell, cx| {
                if let Some(choice) = choice {
                    shell.choose_park(choice, cx)
                } else {
                    shell.show_setup_pane(agent_screen_model::settings::Pane::Displays, cx);
                    false
                }
            })
            .map_err(|e| ControlError::failed(e.to_string()))?;
        return park_state(&shell, changed, cx).map(Some);
    }
    // The update channel (ADR 0012), as a click on that segment of
    // Settings' Updates row, without opening Settings; or Settings opened
    // at the row. The e2e instance only: it keeps its channel in
    // `update-channel-e2e.json`, never the user's file.
    if let Some(channel) = match surface {
        "setup-updates" => Some(None),
        "update-stable" => Some(Some(agent_screen_model::update::Channel::Stable)),
        "update-nightly" => Some(Some(agent_screen_model::update::Channel::Nightly)),
        _ => None,
    } {
        let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
        let changed = shell
            .update(cx, |shell, cx| {
                if let Some(channel) = channel {
                    shell.choose_update_channel(channel, cx)
                } else {
                    shell.show_setup_pane(agent_screen_model::settings::Pane::Updates, cx);
                    false
                }
            })
            .map_err(|e| ControlError::failed(e.to_string()))?;
        return Ok(Some(json!({
            "changed": changed,
            "channel": crate::mac::update::channel().as_str(),
            "feed": crate::mac::update::feed(),
        })));
    }
    // The mode, as the user would change it, on the e2e instance only:
    // a test never changes the developer's mode (ADR 0025).
    if let Some(change) = autonomy_surface(surface) {
        let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
        let before = (
            crate::autonomy::mode(),
            crate::autonomy::user_displays(),
            crate::autonomy::unrestricted(),
        );
        let done = shell
            .update(cx, |shell, cx| apply_autonomy(shell, change, cx))
            .map_err(|e| ControlError::failed(e.to_string()))?;
        done?;
        let (confirming, unrestricted_confirming, user_displays_confirming) = shell
            .update(cx, |shell, _| {
                (
                    shell.yolo_confirming(),
                    shell.unrestricted_confirming(),
                    shell.user_displays_confirming(),
                )
            })
            .unwrap_or((false, false, false));
        let mode = crate::autonomy::mode();
        let user_displays = crate::autonomy::user_displays();
        let unrestricted = crate::autonomy::unrestricted();
        return Ok(Some(json!({
            "changed": (mode, user_displays, unrestricted) != before,
            "mode": mode.as_str(),
            "allowUserDisplays": user_displays,
            "unrestricted": unrestricted,
            "confirming": confirming,
            "unrestrictedConfirming": unrestricted_confirming,
            "userDisplaysConfirming": user_displays_confirming,
        })));
    }
    Ok(None)
}

fn waiting_surfaces(
    core: &Entity<Core>,
    p: &Args<'_>,
    id: DisplayId,
    surface: &str,
    cx: &mut AsyncApp,
) -> Result<Option<Value>, ControlError> {
    // The display's waiting Window Request in Auto, and its buttons.
    if let Some(answer) = match surface {
        "window-wait-give" => Some(Some(crate::autonomy::WaitAnswer::HandOver)),
        "window-wait-keep" => Some(Some(crate::autonomy::WaitAnswer::Keep)),
        "window-wait" => Some(None),
        _ => None,
    } {
        // Any session's display: a script reads an MCP session's line.
        display(core, p, true, cx)?;
        let app = p.string("app").unwrap_or_else(|| "Finder".into());
        return core
            .update(cx, |c, cx| {
                // With none waiting, a preview: window 0, which nothing moves.
                if !c.window_waits.contains_key(&id) {
                    if answer.is_some() {
                        return Err(ControlError::invalid(
                            "no Window Request is waiting on this display",
                        ));
                    }
                    let named = NamedWindow {
                        target: WindowTarget {
                            pid: 0,
                            window_id: 0,
                        },
                        app,
                        title: String::new(),
                    };
                    let _ = c.wait_for_window(id, named, None, cx);
                }
                let Some(wait) = c.window_waits.get(&id) else {
                    return Err(ControlError::invalid("no Window Request is waiting"));
                };
                let preview = wait.window.target.window_id == 0;
                let line = json!({
                    "windowId": wait.window.target.window_id,
                    "app": wait.window.app,
                    "sinceS": wait.since.elapsed().as_secs(),
                    "preview": preview,
                });
                let serial = wait.serial;
                let answered =
                    answer.is_some_and(|a| c.answer_window_wait(id, Some(serial), a, cx));
                if answer.is_some() && preview {
                    c.end_window_wait(id, serial, cx);
                }
                Ok(json!({ "wait": line, "answered": answered }))
            })
            .map(Some);
    }
    // In Auto, real input waiting for the user's hands: its line, and "Let
    // the agent continue", which is the user's Allow.
    if matches!(surface, "hands-wait" | "hands-wait-continue") {
        display(core, p, true, cx)?;
        if surface == "hands-wait" {
            core.update(cx, |c, cx| {
                c.input_queue.hands_preview.insert(id);
                cx.notify();
            });
        } else {
            let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
            shell
                .update(cx, |shell, cx| shell.allow_hands(id, cx))
                .map_err(|e| ControlError::failed(e.to_string()))?;
        }
        let line = core.read_with(cx, |c, _| c.input_queue.hands_line(id));
        return Ok(Some(json!({ "line": line })));
    }
    Ok(None)
}

async fn window_request_card(
    core: &Entity<Core>,
    p: &Args<'_>,
    id: DisplayId,
    surface: &str,
    cx: &mut AsyncApp,
) -> Result<Option<Value>, ControlError> {
    // A Window Request for no real window, so scripts can look at
    // the card with any `app` and `title`. Keep answers it.
    // `holder`, a Display Label, shows the card for a window another
    // session holds; `place` review or screen says it is on a Review
    // Display or the user's screen.
    if surface == "window-request" {
        let app = p.string("app").unwrap_or_else(|| "TextEdit".into());
        let title = p.string("title").unwrap_or_default();
        let target = WindowTarget {
            pid: 0,
            window_id: 0,
        };
        let held = p.string("holder").map(|label| Held {
            display: 0,
            agent: label.split(" · ").next().unwrap_or_default().to_string(),
            label,
            place: match p.string("place").as_deref() {
                Some("review") => Place::Review,
                Some("screen") => Place::UserScreen,
                _ => Place::Display,
            },
            status: None,
        });
        let _answer = core
            .update(cx, |c, cx| {
                c.begin_window_request(id);
                let rx = c
                    .displays
                    .request_window(id, NamedWindow { target, app, title }, held);
                cx.notify();
                rx
            })
            .ok_or_else(|| ControlError::failed(format!("display {id} has ended")))?;
        cx.background_executor()
            .timer(Duration::from_millis(900))
            .await;
        return Ok(Some(json!({})));
    }
    Ok(None)
}

fn apply_autonomy(
    shell: &mut crate::ui::shell::Shell,
    change: AutonomyChange,
    cx: &mut gpui::Context<crate::ui::shell::Shell>,
) -> Result<(), ControlError> {
    use crate::autonomy::Source;
    match change {
        AutonomyChange::Setup => {
            shell.show_setup_pane(agent_screen_model::settings::Pane::Autonomy, cx);
        }
        AutonomyChange::Choose(mode) => {
            shell.choose_autonomy(mode, Source::Settings, cx);
        }
        AutonomyChange::UserDisplays(on) => {
            shell.choose_user_displays(on, Source::Settings, cx);
        }
        AutonomyChange::Unrestricted(on) => {
            shell.choose_unrestricted(on, Source::Settings, cx);
        }
        AutonomyChange::Confirm if !shell.yolo_confirming() => {
            return Err(ControlError::invalid(
                "YOLO's confirmation is not showing: debugShow autonomy-yolo first",
            ));
        }
        AutonomyChange::Confirm => shell.confirm_yolo(Source::Settings, cx),
        AutonomyChange::Cancel => shell.close_confirm(cx),
        AutonomyChange::UnrestrictedConfirm if !shell.unrestricted_confirming() => {
            return Err(ControlError::invalid(
                "No restrictions' confirmation is not showing: debugShow autonomy-unrestricted-on first",
            ));
        }
        AutonomyChange::UnrestrictedConfirm => {
            shell.confirm_unrestricted(Source::Settings, cx);
        }
        AutonomyChange::UnrestrictedCancel => shell.close_confirm(cx),
        AutonomyChange::UserDisplaysConfirm if !shell.user_displays_confirming() => {
            return Err(ControlError::invalid(
                "Allow agents on your screens' confirmation is not showing: debugShow autonomy-user-displays-on first",
            ));
        }
        AutonomyChange::UserDisplaysConfirm => {
            shell.confirm_user_displays(Source::Settings, cx);
        }
        AutonomyChange::UserDisplaysCancel => shell.close_confirm(cx),
        AutonomyChange::Stop => shell.stop_autonomy(Source::Chord, cx),
    }
    Ok(())
}

/// A debugShow surface that changes the Autonomy Mode as the user would.
#[derive(Clone, Copy)]
enum AutonomyChange {
    Setup,
    Choose(agent_screen_model::autonomy::Mode),
    UserDisplays(bool),
    Unrestricted(bool),
    Confirm,
    Cancel,
    UnrestrictedConfirm,
    UnrestrictedCancel,
    UserDisplaysConfirm,
    UserDisplaysCancel,
    Stop,
}

fn autonomy_surface(surface: &str) -> Option<AutonomyChange> {
    use agent_screen_model::autonomy::Mode;
    Some(match surface {
        "setup-autonomy" => AutonomyChange::Setup,
        "autonomy-ask" => AutonomyChange::Choose(Mode::Ask),
        "autonomy-auto" => AutonomyChange::Choose(Mode::Auto),
        "autonomy-yolo" => AutonomyChange::Choose(Mode::Yolo),
        "autonomy-user-displays-on" => AutonomyChange::UserDisplays(true),
        "autonomy-user-displays-off" => AutonomyChange::UserDisplays(false),
        "autonomy-unrestricted-on" => AutonomyChange::Unrestricted(true),
        "autonomy-unrestricted-off" => AutonomyChange::Unrestricted(false),
        "autonomy-unrestricted-confirm" => AutonomyChange::UnrestrictedConfirm,
        "autonomy-unrestricted-cancel" => AutonomyChange::UnrestrictedCancel,
        "autonomy-user-displays-confirm" => AutonomyChange::UserDisplaysConfirm,
        "autonomy-user-displays-cancel" => AutonomyChange::UserDisplaysCancel,
        "autonomy-yolo-confirm" => AutonomyChange::Confirm,
        "autonomy-yolo-cancel" => AutonomyChange::Cancel,
        "autonomy-stop" => AutonomyChange::Stop,
        _ => return None,
    })
}

/// A preview click with `presses` (1 to 3) in `app`'s window `title`
/// (default WeCom, Chats), on a chat list's row of a display at `area`.
fn preview_click(
    area: crate::model::Rect,
    presses: i64,
    p: &Args<'_>,
    now: u64,
) -> agent_screen_model::input_queue::Click {
    let click = agent_screen_model::real_click::Click::new(
        agent_screen_model::real_click::Button::Left,
        presses.clamp(1, 3),
    )
    .expect("one to three presses");
    agent_screen_model::input_queue::Click {
        target: WindowTarget {
            pid: 0,
            window_id: 0,
        },
        frame: area,
        menu: None,
        ax_pid: 0,
        area,
        // A row of a sidebar, on a 1280 by 800 board.
        at: (
            area.x + 180.0 / 1280.0 * area.width,
            area.y + 236.0 / 800.0 * area.height,
        ),
        click,
        flags: 0,
        app: p.string("app").unwrap_or_else(|| "WeCom".into()),
        title: Some(p.string("title").unwrap_or_else(|| "Chats".into())),
        region: area,
        look: Vec::new(),
        element: None,
        named: None,
        asked_ms: now,
        aim: None,
    }
}
