use super::{Args, AsyncApp, ControlError, Core, Entity, Value, json, off};
use crate::mac::armed_hold;
use crate::mac::cg;
use objc2_app_kit::NSEventType;
use serde_json::Map;
use std::time::Duration;

pub(super) fn debug_viewer_resize(p: &Args<'_>, cx: &mut AsyncApp) -> Result<Value, ControlError> {
    let delta = (p.require("dx")?, p.require("dy")?);
    cx.update(|cx| {
        crate::ui::shell::current()
            .and_then(|shell| shell.upgrade())
            .ok_or_else(|| "no shell".to_string())?
            .read(cx)
            .debug_viewer_resize(delta)
    })
    .map(|()| json!({ "posted": true }))
    .map_err(ControlError::failed)
}

pub(super) fn debug_viewer_pick(p: &Args<'_>, cx: &mut AsyncApp) -> Result<Value, ControlError> {
    use crate::ui::shell::Pick;
    use crate::ui::viewer::HeaderButton;
    let tile = || {
        p.require_int("displayId")
            .map(crate::control::server::cast::display_id)
    };
    let pick = match p.string("control").as_deref() {
        None => Pick::Tile(tile()?),
        Some("tileClose") => Pick::TileClose(tile()?),
        Some("close") => Pick::Header(HeaderButton::Close),
        Some("sidebar") => Pick::Header(HeaderButton::Sidebar),
        Some(other) => return Err(ControlError::failed(format!("no Viewer control {other}"))),
    };
    cx.update(|cx| {
        crate::ui::shell::current()
            .and_then(|shell| shell.upgrade())
            .ok_or_else(|| "no shell".to_string())?
            .read(cx)
            .debug_viewer_pick(pick, cx)
    })
    .map(|()| json!({ "posted": true }))
    .map_err(ControlError::failed)
}

pub(super) fn debug_viewer(core: &Entity<Core>, cx: &mut AsyncApp) -> Result<Value, ControlError> {
    let (frame, image, key) = crate::mac::viewer_input::debug_layout()
        .ok_or_else(|| ControlError::not_found("the Viewer shows no display"))?;
    // The shown display: its id, whether the user is in control and
    // whether it ended.
    let shown = cx.update(|cx| {
        crate::ui::shell::current()
            .and_then(|shell| shell.upgrade())
            .and_then(|shell| shell.read(cx).viewer_display())
    });
    let state = shown.and_then(|id| {
        core.read_with(cx, |c, _| {
            c.displays.get(id).map(|d| {
                (
                    d.takeover,
                    d.ended.map(agent_screen_model::model::EndReason::tag),
                )
            })
        })
    });
    // Whether the shown display's stream showed another display.
    let misrouted = cx.update(|cx| {
        crate::ui::shell::current()
            .and_then(|shell| shell.upgrade())
            .and_then(|shell| shell.read(cx).viewer_display())
            .zip(crate::ui::stream::global())
            .is_some_and(|(id, streams)| streams.read(cx).misrouted(id))
    });
    // The header's Give and Take Back buttons, in points from the
    // Viewer's top-left corner, as last painted.
    let menu_button = |menu: crate::ui::viewer::WindowMenu| {
        menu.button().map(|b| {
            [
                f64::from(b.origin.x),
                f64::from(b.origin.y),
                f64::from(b.size.width),
                f64::from(b.size.height),
            ]
        })
    };
    let give = menu_button(crate::ui::viewer::WindowMenu::Give);
    let take_back = menu_button(crate::ui::viewer::WindowMenu::TakeBack);
    // The Give menu: its rows, which match the search, the selection.
    let (give_menu, sidebar) = cx.update(|cx| {
        crate::ui::shell::current()
            .and_then(|shell| shell.upgrade())
            .map(|shell| {
                (
                    shell.read(cx).picker_debug(cx),
                    shell.read(cx).sidebar_debug(cx),
                )
            })
            .unzip()
    });
    let sidebar = sidebar.flatten();
    let close = crate::ui::viewer::HeaderButton::Close
        .bounds()
        .filter(|_| {
            sidebar
                .as_ref()
                .is_some_and(|s| s["displays"].as_array().is_some_and(Vec::is_empty))
        })
        .map(|b| [b.origin.x, b.origin.y, b.size.width, b.size.height].map(f64::from));
    let let_continue = crate::ui::viewer::let_continue_button().map(|b| {
        [
            f64::from(b.origin.x),
            f64::from(b.origin.y),
            f64::from(b.size.width),
            f64::from(b.size.height),
        ]
    });
    let (portal_active, portal_display, portal_mode, portal_surrogate) =
        crate::mac::viewer_input::portal::debug_state();
    Ok(json!({
        "frame": frame,
        "image": image,
        "display": shown,
        "takeover": state.map(|(takeover, _)| takeover),
        "ended": state.and_then(|(_, ended)| ended),
        "giveMenu": give_menu,
        "sidebar": sidebar,
        "portalActive": portal_active,
        "portalDisplay": portal_display,
        "portalMode": portal_mode,
        "portalSurrogate": portal_surrogate,
        // The header's Let the agent continue button, likewise, while a
        // waiting line shows.
        "letContinue": let_continue,
        // Close, while no tile in the sidebar offers it.
        "close": close,
        "key": key,
        // The input method's marked text in the Viewer, and the
        // target's caret, where it shows, in points from the
        // Viewer's top-left corner.
        "marked": crate::mac::viewer_input::marked(),
        "portalTap": crate::mac::viewer_input::portal_tap_active(),
        // The Viewer's input context is AppKit's current one: the
        // input method composes only then.
        "inputContext": crate::mac::viewer_input::input_context_current(),
        // The kind of input source the Viewer types with now.
        "source": match crate::mac::ime::current_kind() {
            agent_screen_model::viewer_keys::Source::Layout => "layout",
            agent_screen_model::viewer_keys::Source::InputMethod => "inputMethod",
        },
        "caret": crate::mac::viewer_input::caret_in_window(),
        // A password field has the keyboard in the target, as last
        // looked up, or secure input is on.
        "secure": crate::mac::viewer_input::secure(),
        // "unknown" until a lookup answers after the focus may
        // have moved; keys go as keys meanwhile.
        "secrecy": secrecy_name(crate::mac::viewer_input::secrecy()),
        // How long the latest focus lookups took, and how long
        // held keys waited for them, in milliseconds.
        "lookupMs": crate::mac::input::lookup_ms(),
        "heldMs": crate::mac::viewer_input::held_ms(),
        // Each key press's final route, by key code, in order, and
        // how many compositions a lookup dropped for a password
        // field, which a lookup in time leaves at none.
        "routes": crate::mac::viewer_input::routes()
            .into_iter()
            .map(|(code, route)| json!([code, route]))
            .collect::<Vec<_>>(),
        "secureFound": crate::mac::viewer_input::secure_found_count(),
        // Lookups of the target's focus asked for, none with a
        // keyboard layout, and any made on the main thread.
        "inspections": crate::mac::viewer_input::inspections(),
        "mainThreadLookups": crate::mac::ax::MAIN_THREAD_LOOKUPS
            .load(std::sync::atomic::Ordering::Relaxed),
        "misrouted": misrouted,
        "give": give,
        "takeBack": take_back,
    }))
}

pub(super) async fn debug_viewer_input(
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    use crate::mac::viewer_input;
    // A frame from the display's stream leaves the Viewer to draw,
    // as it nearly always is while the user works in it.
    if p.int("key") == Some(1) {
        cx.update(gpui::App::refresh_windows);
    }
    let mut routed = None;
    let mut secrecy = None;
    // `source` stands in for the user's input source: "layout" or
    // "inputMethod".
    let source = {
        use agent_screen_model::viewer_keys::Source;
        match p.string("source").as_deref() {
            None => None,
            Some("layout") => Some(Source::Layout),
            Some("inputMethod") => Some(Source::InputMethod),
            Some(_) => {
                return Err(ControlError::failed("source is layout or inputMethod"));
            }
        }
    };
    match p.string("kind").as_deref() {
        #[cfg(debug_assertions)]
        Some("stageFocus") => {
            if agent_screen_mcp::endpoint::instance().as_deref() != Some("e2e") {
                return Err(ControlError::invalid(
                    "stageFocus requires the e2e instance",
                ));
            }
            super::super::debug_visual::stage(cx)?;
            let display =
                viewer_input::shown_display().ok_or_else(|| ControlError::failed("no Viewer"))?;
            let at = if let (Some(x), Some(y)) = (p.number("x"), p.number("y")) {
                Some(
                    off(cx, move || focus_fixture(display, x, y))
                        .await
                        .map_err(ControlError::failed)?,
                )
            } else {
                None
            };
            viewer_input::prepare_keyboard_fixture(display, source, p.int("key") == Some(1), at)
        }
        // `characters` are what the key types, and `ime` what the
        // input method does with it: "pass", "nothing",
        // "mark:TEXT", "insert:TEXT" or "insertcommand:TEXT". The
        // reply says what the key came to.
        Some("key") => {
            let script = match p.string("ime") {
                None => None,
                Some(ime) => Some(viewer_input::Script::parse(&ime).ok_or_else(|| {
                    ControlError::failed(
                        "ime is pass, nothing, mark:TEXT, insert:TEXT or insertcommand:TEXT",
                    )
                })?),
            };
            // `phase`: "down" or "up" alone, else both; `repeat`:
            // the press is a held key's repeat.
            let kinds: &[NSEventType] = match p.string("phase").as_deref() {
                None => &[NSEventType::KeyDown, NSEventType::KeyUp],
                Some("down") => &[NSEventType::KeyDown],
                Some("up") => &[NSEventType::KeyUp],
                Some(_) => return Err(ControlError::failed("phase is down or up")),
            };
            secrecy = Some(secrecy_name(viewer_input::secrecy()));
            let characters = p.string("characters").unwrap_or_default();
            let key = viewer_input::TestKey {
                code: u16::try_from(p.int("code").unwrap_or(0)).unwrap_or_default(),
                shift: p.int("shift").unwrap_or(0) == 1,
                command: p.int("command").unwrap_or(0) == 1,
                characters: &characters,
                repeat: p.int("repeat").unwrap_or(0) == 1,
            };
            viewer_input::inject_key(key, source, script.as_ref(), kinds)
                .map(|route| routed = Some(route))
        }
        // Shift pressed (`down`: 1) or released.
        Some("shift") => {
            secrecy = Some(secrecy_name(viewer_input::secrecy()));
            viewer_input::inject_shift(p.int("down").unwrap_or(0) == 1, source)
        }
        // The input method's calls on the Viewer's view while the
        // user composes: text marked, or the composition ended.
        Some(kind @ ("mark" | "commit")) => {
            // A frame paints the Viewer's input handler first.
            cx.update(gpui::App::refresh_windows);
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
            viewer_input::inject_text_input(&p.string("text").unwrap_or_default(), kind == "commit")
        }
        _ => Err("kind is key, shift, mark, commit or stageFocus".into()),
    }
    .map_err(ControlError::failed)?;
    // `secrecy`: what the key was routed by.
    Ok(json!({ "route": routed, "secrecy": secrecy }))
}

#[cfg(debug_assertions)]
fn focus_fixture(display: u32, x: f64, y: f64) -> Result<(f64, f64), &'static str> {
    use crate::mac::ax;
    if cg::window_display_role(display) != crate::model::DisplayRole::Agent {
        return Err("expected an Agent Display");
    }
    let b = cg::display_bounds(display);
    let at = (b.x + x * b.width, b.y + y * b.height);
    let w = cg::hit_window_at(at)
        .filter(|_| b.contains(at))
        .and_then(cg::listed)
        .filter(|w| w.layer >= 0 && b.contains(w.bounds.mid()))
        .ok_or("no fixture window")?;
    let element = ax::element_at(w.pid, at).ok_or("missing fixture field")?;
    if !ax::set_attribute(
        &element,
        "AXFocused",
        objc2_core_foundation::CFBoolean::new(true),
    ) {
        return Err("fixture field refused focus");
    }
    Ok(at)
}

fn tap_probe(
    timeout: bool,
    disable: impl FnOnce() + Send,
    enabled: impl FnOnce() -> bool + Send,
) -> impl FnOnce() -> bool + Send {
    move || {
        if timeout {
            disable();
        }
        enabled()
    }
}

#[test]
fn regression_529_tap_calls_wait_for_the_background_job() {
    use std::thread;
    for timeout in [false, true] {
        let caller = thread::current().id();
        let job = tap_probe(
            timeout,
            move || assert_ne!(thread::current().id(), caller),
            move || thread::current().id() != caller,
        );
        assert!(thread::spawn(job).join().unwrap());
    }
}

pub(super) async fn debug_input_observer(
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let timeout = match p.string("action").as_deref().unwrap_or("status") {
        "status" => false,
        "timeout" => true,
        _ => return Err(ControlError::invalid("action must be status or timeout")),
    };
    let enabled = off(
        cx,
        tap_probe(
            timeout,
            crate::mac::real_input::debug_observer_timeout,
            crate::mac::real_input::observer_enabled,
        ),
    )
    .await;
    Ok(json!({
        "watching": crate::mac::real_input::watching(),
        "enabled": enabled,
        // Live checks of the tap so far: the tidy makes one before it
        // and one after its probe, a Keyboard Borrow its own (#505).
        "tapChecks": crate::mac::real_input::tap_checks(),
    }))
}

pub(super) fn debug_card(cx: &mut AsyncApp) -> Value {
    let (width, buttons) = crate::ui::cards::help::painted_buttons();
    let buttons: Map<String, Value> = buttons
        .into_iter()
        .map(|(id, r)| (id.to_string(), json!(r)))
        .collect();
    // The reply field, and whether the card has the keyboard.
    let state = match crate::ui::shell::current()
        .and_then(|shell| shell.read_with(cx, |shell, _| shell.card_window()).ok())
        .flatten()
    {
        Some(card) => card
            .update(cx, |card, window, cx| card.debug_state(window, cx))
            .unwrap_or(Value::Null),
        None => Value::Null,
    };
    let report = crate::ui::shell::current()
        .and_then(|shell| shell.read_with(cx, |shell, _| shell.debug_reports()).ok())
        .unwrap_or(Value::Null);
    let resumed = crate::ui::shell::current()
        .and_then(|shell| shell.read_with(cx, |shell, _| shell.debug_resumed()).ok())
        .unwrap_or(Value::Null);
    let crash = crate::ui::shell::current()
        .and_then(|shell| shell.read_with(cx, |shell, _| shell.debug_crash()).ok())
        .unwrap_or(Value::Null);
    let update = crate::ui::shell::current()
        .and_then(|shell| shell.read_with(cx, |shell, _| shell.debug_update()).ok())
        .unwrap_or(Value::Null);
    json!({
        "report": report,
        "crash": crash,
        "resumed": resumed,
        "update": update,
        "width": width,
        "buttons": buttons,
        "queueHeight": crate::ui::cards::help::queue_height(),
        "key": state.get("key"),
        "cardKeys": state.get("cardKeys"),
        "highlighted": state.get("highlighted"),
        "reply": state.get("reply"),
    })
}

/// What a mode's grant waits on when Agent Screen can't open one:
/// `holdFails` makes the armed hold fail to start, `observerDown` makes the
/// input observer read as not running, `noUserScreen` reads as with no
/// screen that can show the glow, and `lidCloses` as with the last one going
/// off right after the next check for a screen. `lidClosed` reads as with
/// the user's screens gone and the Agent Displays left, `glowUnproven` as
/// with a screen the glow doesn't cover yet. None of these sends input.
fn debug_blockers(p: &Args<'_>) {
    if let Some(on) = p.bool("holdFails") {
        armed_hold::debug_fail(on);
    }
    if let Some(on) = p.bool("observerDown") {
        crate::mac::real_input::debug_down(on);
    }
    if let Some(on) = p.bool("noUserScreen") {
        crate::mac::native::debug_no_user_screen(on);
    }
    if let Some(on) = p.bool("lidClosed") {
        crate::mac::glow_place::debug_lid_closed(on);
    }
    if let Some(on) = p.bool("glowUnproven") {
        crate::mac::glow_place::debug_unproven(on);
    }
    if p.bool("lidCloses") == Some(true) {
        crate::mac::native::debug_lid_closes();
    }
}

/// The Autonomy Mode as it is: the setting, whether the Stop chord is
/// registered, the Kept Windows, the Protected Apps resolved and the
/// clients' apps, and the monitor's tracker.
pub(super) fn debug_autonomy(core: &Entity<Core>, p: &Args<'_>, cx: &mut AsyncApp) -> Value {
    debug_blockers(p);
    // The once-a-second tick doesn't drive the mode's attempts: only its
    // own re-look does.
    if let Some(on) = p.bool("tickOff") {
        crate::ui::shell::DEBUG_TICK_OFF.store(on, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(on) = p
        .bool("allowUserDisplays")
        .or_else(|| p.bool("userDisplays"))
    {
        core.update(cx, |c, cx| {
            c.set_user_displays(on, crate::autonomy::Source::Settings, cx);
        });
    }
    if let Some(on) = p.bool("unrestricted") {
        core.update(cx, |c, cx| {
            c.set_unrestricted(on, crate::autonomy::Source::Settings, cx);
        });
    }
    // A user key for the armed hold, posted nowhere: only while the hold
    // is armed for a grant the mode opened and the expected request runs
    // in it. All of that is read on the main thread, where a grant ends,
    // so it still holds as the key goes in.
    let injected = p.int("injectKey").map(|keycode| {
        let expected = p.int("requestId").and_then(|r| u64::try_from(r).ok());
        let refused = core.read_with(cx, |c, _| {
            let queue = &c.input_queue.queue;
            if queue.mode_grant().is_none() {
                return Some("no grant the mode opened");
            }
            let running = queue.active().filter(|r| {
                r.status == agent_screen_model::input_queue::Status::Running
                    && Some(r.id) == expected
            });
            if running.is_none() {
                return Some("the expected request isn't running");
            }
            if !armed_hold::locked() {
                return Some("no armed hold");
            }
            None
        });
        if let Some(why) = refused {
            json!({ "kept": false, "refused": why })
        } else {
            let kept = u16::try_from(keycode).is_ok_and(armed_hold::debug_key);
            json!({ "kept": kept, "refused": (!kept).then_some("the hold didn't keep it") })
        }
    });
    // Nothing drives the queue here: a grant must open by the shell's own
    // next look once the switch clears.
    let mut reply = core.read_with(cx, |c, _| {
        let a = &c.autonomy;
        let mut reply = a.json();
        // What the setting's seal said at launch, and which sealer keeps
        // the key (ADR 0036). A debug build never calls the Keychain.
        reply["seal"] = json!(crate::autonomy::seal_status().as_str());
        reply["sealer"] = json!(crate::state::sealer_kind().as_str());
        reply["keychainCalls"] = json!(crate::mac::keychain::keychain_calls());
        reply["notice"] =
            json!(crate::autonomy::seal_notice().map(crate::autonomy::SealNotice::line));
        reply["hotkey"] = json!(crate::mac::hotkey::registered());
        reply["kept"] = json!(a.kept.ids().collect::<Vec<_>>());
        reply["protected"] = json!(a.protected_list());
        reply["clients"] = json!(crate::autonomy::clients());
        reply["tracker"] = crate::mac::activity::debug_json();
        reply["armedHold"] = json!({
            "armed": armed_hold::locked(),
            "held": armed_hold::held(),
            "last": armed_hold::last().map(|s| json!({
                "events": s.events,
                "keyDowns": s.key_downs,
                "ms": s.ms,
                "sent": false,
                "discarded": s.events,
            })),
        });
        reply["grant"] = json!(
            c.input_queue
                .queue
                .mode_grant()
                .map(agent_screen_model::autonomy::Mode::as_str)
        );
        reply["waitingOn"] = json!(
            c.input_queue
                .mode_wait()
                .map(agent_screen_model::autonomy::ModeWait::waiting_on)
        );
        if let Some(injected) = &injected {
            reply["injected"] = injected.clone();
        }
        reply["debug"] = json!({
            "holdFails": armed_hold::debug_failing(),
            "observerDown": crate::mac::real_input::debug_is_down(),
            "noUserScreen": crate::mac::native::debug_has_no_user_screen(),
            "lidClosed": crate::mac::glow_place::debug_lid_is_closed(),
            "glowUnproven": crate::mac::glow_place::debug_is_unproven(),
            "tickOff": crate::ui::shell::DEBUG_TICK_OFF.load(std::sync::atomic::Ordering::Relaxed),
        });
        reply
    });
    // The menu bar icon's menu, as it would open now.
    if let Some(shell) = crate::ui::shell::current() {
        let menu = shell.update(cx, |shell, cx| {
            let items = shell.autonomy_items(cx);
            let menu = json!({
                "stop": items.stop,
                "title": items.title,
                "modes": items.modes.iter().map(|(mode, title, checked)| json!({
                    "mode": mode.as_str(), "title": title, "checked": checked,
                })).collect::<Vec<_>>(),
                "userDisplays": items.user_displays,
                "unrestricted": items.unrestricted,
            });
            (menu, shell.saved_front())
        });
        // The front app the open grant puts back as it ends.
        if let Ok((menu, saved_front)) = menu {
            reply["menu"] = menu;
            reply["savedFront"] = json!(saved_front);
        }
    }
    reply
}

pub(super) fn debug_icon(cx: &mut AsyncApp) -> Result<Value, ControlError> {
    let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
    let (state, asking_count, tint, update) = shell
        .update(cx, |shell, _| {
            (
                shell.icon_state(),
                shell.asking_count(),
                shell.icon_tint(),
                shell.icon_update(),
            )
        })
        .map_err(|e| ControlError::failed(e.to_string()))?;
    Ok(json!({
        "state": state,
        "askingCount": asking_count,
        "mode": crate::autonomy::mode().as_str(),
        "tint": tint,
        "update": update,
    }))
}

/// The Red Glow as it is: its state and preview, and per user screen its
/// window and, unless `alpha` is false, the alpha `glow::CONTRACT` is
/// read at, from a capture of that window alone. Live is read at the top
/// of its breath: the breath stops for the capture.
pub(super) async fn debug_glow(p: &Args<'_>, cx: &mut AsyncApp) -> Result<Value, ControlError> {
    use crate::mac::native;
    use agent_screen_model::glow::Glow;
    let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
    let (state, preview, stop, restore) = shell
        .update(cx, |shell, _| shell.glow_debug())
        .map_err(|e| ControlError::failed(e.to_string()))?;
    let measure = p.bool("alpha").unwrap_or(true);
    let probes = native::glow_probe();
    let held = measure && state == Glow::Live;
    if held {
        native::glow_hold_breath(true);
        // A frame for the held breath to reach the screen.
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
    let shots: Vec<(u32, usize, usize)> = probes
        .iter()
        .filter(|g| measure && g.visible)
        .map(|g| {
            (
                g.window,
                crate::num::round_usize(g.frame.width * g.backing),
                crate::num::round_usize(g.frame.height * g.backing),
            )
        })
        .collect();
    let captured = off(cx, move || {
        shots
            .into_iter()
            .map(|(window, w, h)| {
                (
                    window,
                    crate::mac::screenshot::window_alpha(window, (w, h)).map(|a| (w, h, a)),
                )
            })
            .collect::<Vec<_>>()
    })
    .await;
    if held {
        native::glow_hold_breath(false);
    }
    // Where each window lies, by the window server's displays: the main
    // screen's top-left is the origin, y down.
    let top = cg::display_bounds(cg::main_display()).height;
    let elsewhere = |g: &native::GlowProbe| {
        let middle = (
            g.frame.x + g.frame.width / 2.0,
            top - g.frame.y - g.frame.height / 2.0,
        );
        cg::active_displays().into_iter().any(|id| {
            (cg::is_agent_screen(id) || cg::is_closet(id))
                && cg::display_bounds(id).contains(middle)
        })
    };
    let on_agent_displays = probes.iter().filter(|g| elsewhere(g)).count();
    let screens: Vec<Value> = probes
        .iter()
        .map(|g| {
            let alpha = captured
                .iter()
                .find(|(w, _)| *w == g.window)
                .map(|(_, shot)| match shot {
                    Ok((w, h, a)) => {
                        let read = |(x, y): (f64, f64)| {
                            let px = crate::num::round_usize((x * g.backing).floor()).min(w - 1);
                            let py = crate::num::round_usize((y * g.backing).floor()).min(h - 1);
                            (f64::from(a[py * w + px]) / 255.0 * 1000.0).round() / 1000.0
                        };
                        let mut places = Map::new();
                        for (place, d, at) in &g.samples {
                            if *place == "centre" {
                                places.insert("centre".into(), json!(read(*at)));
                                continue;
                            }
                            places
                                .entry(place.to_string())
                                .or_insert_with(|| json!({}))
                                .as_object_mut()
                                .expect("an object")
                                .insert(format!("{d:.0}"), json!(read(*at)));
                        }
                        Value::Object(places)
                    }
                    Err(e) => json!({ "error": e }),
                });
            json!({
                "displayId": g.display,
                "frame": [g.frame.x, g.frame.y, g.frame.width, g.frame.height],
                "visible": g.visible,
                "ignoresMouse": g.ignores_mouse,
                "level": g.level,
                "scale": (g.scale * 10000.0).round() / 10000.0,
                "alpha": alpha,
            })
        })
        .collect();
    Ok(json!({
        "state": state.name(),
        "preview": preview.map(Glow::name),
        "screens": screens,
        "onAgentDisplays": on_agent_displays,
        "rasterized": !probes.is_empty() && probes.iter().all(|g| g.rasterized),
        "animations": probes.first().map(|g| g.animations.clone()).unwrap_or_default(),
        "reduceMotion": objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion(),
        "stopToOffMs": stop.map(|d| d.as_secs_f64() * 1000.0),
        "restoreMs": restore.map(|d| d.as_secs_f64() * 1000.0),
    }))
}

/// What the Viewer knows of the target's focus, for debug replies.
fn secrecy_name(secrecy: agent_screen_model::viewer_keys::Secrecy) -> &'static str {
    use agent_screen_model::viewer_keys::Secrecy;
    match secrecy {
        Secrecy::Unknown => "unknown",
        Secrecy::Secure => "secure",
        Secrecy::Open => "open",
    }
}
