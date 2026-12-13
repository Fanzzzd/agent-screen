use super::come_forward;
use super::gestures::{Abort, click};
use super::{Holding, Outcome, Poster, SESSION_INPUT, inputs_busy, secure_blocked, touched};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::menu_press;
use objc2_core_graphics::{CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventType};
use std::thread;
use std::time::Duration;

/// Half the points per move of the pointer's glide to a menu: small enough
/// for menu tracking to follow it.
const STEP: f64 = 4.0;

/// How long a menu gets to open, or a submenu to show, after the click or
/// hover that opens it.
const MENU_OPENS: Duration = Duration::from_millis(1000);

/// The frame of an open menu. A closed one reports none, or no size.
fn open_frame(menu: &crate::mac::ax::Element) -> Option<Rect> {
    crate::mac::ax::frame(menu).filter(|f| f.width > 0.0 && f.height > 0.0)
}

/// The frame of a menu open on the Agent Display. A closed submenu of an
/// Electron app reports a 10×10 frame at the main screen's bottom left,
/// so a size alone doesn't say it opened (#39).
fn open_on(menu: &crate::mac::ax::Element, area: Rect) -> Option<Rect> {
    open_frame(menu).filter(|f| menu_press::on_display(*f, area))
}

/// Close whatever the loan opened, with accessibility: never a key.
fn close_menu(title: &crate::mac::ax::Element) {
    let Some(menu) = crate::mac::ax::submenu(title) else {
        return;
    };
    if open_frame(&menu).is_none() {
        return;
    }
    let cancel = objc2_core_foundation::CFString::from_static_str("AXCancel");
    // The loan holds the process's input gate, so this skips it.
    // SAFETY: `menu` is a live AXUIElement, and `cancel` is a live CFString borrowed
    // for the call.
    let error = unsafe { menu.perform_action(&cancel) };
    log::info!("input queue: closed the menu with AXCancel ({error:?})");
}

/// Where the Agent Display's menu bar shows `title`, read from where
/// accessibility places it on its own screen.
fn title_on_display(title: &crate::mac::ax::Element, area: Rect) -> Option<(f64, f64)> {
    let frame = crate::mac::ax::frame(title)?;
    let screen = crate::mac::cg::active_displays()
        .into_iter()
        .map(crate::mac::cg::display_bounds)
        .find(|b| b.contains(frame.mid()))?;
    let at = menu_press::title_point(frame, screen, area);
    log::info!(
        "input queue: menu bar title at {frame:?} on screen {screen:?}; on the display at {at:?}"
    );
    at
}

/// Whether `pid`'s menu bar title `name` is what the screen shows at `at`.
fn title_there(pid: i32, name: &str, at: (f64, f64)) -> bool {
    let seen = crate::mac::ax::on_screen_at(at);
    let ok = seen.as_ref().is_some_and(|(owner, element)| {
        *owner == pid
            && crate::mac::ax::string_attribute(element, "AXRole").as_deref()
                == Some("AXMenuBarItem")
            && crate::mac::ax::string_attribute(element, "AXTitle").as_deref() == Some(name)
    });
    if !ok {
        log::debug!(
            "input queue: at {at:?} the screen shows {:?}",
            seen.map(|(owner, e)| (
                owner,
                crate::mac::ax::string_attribute(&e, "AXRole"),
                crate::mac::ax::string_attribute(&e, "AXTitle")
            ))
        );
    }
    ok
}

/// Wait for the menu bar to show the app's title `name` at `at`. The menu bar
/// shows the app in front. It may also hide until the pointer reaches the top
/// of the screen.
fn wait_for_title(
    pid: i32,
    name: &str,
    at: (f64, f64),
    allowed: &impl Fn((f64, f64)) -> bool,
    front: &impl Fn() -> bool,
    why_not: &impl Fn((f64, f64)) -> &'static str,
) -> Result<(), &'static str> {
    let asked = std::time::Instant::now();
    loop {
        if !allowed(at) || !front() {
            return Err(why_not(at));
        }
        if title_there(pid, name, at) {
            return Ok(());
        }
        if asked.elapsed() > MENU_OPENS {
            return Err(
                "the Agent Display's menu bar didn't show the app's menus, as when Displays have separate Spaces is off",
            );
        }
        thread::sleep(Duration::from_millis(30));
    }
}

/// Wait for menu level `depth` to open on `area`: its frame, or why not.
fn wait_for_menu(
    menu: &crate::mac::ax::Element,
    area: Rect,
    depth: usize,
    pointer: (f64, f64),
    allowed: &impl Fn((f64, f64)) -> bool,
    front: &impl Fn() -> bool,
    why_not: &impl Fn((f64, f64)) -> &'static str,
) -> Result<Rect, &'static str> {
    let opened = std::time::Instant::now();
    loop {
        if !allowed(pointer) || !front() {
            return Err(why_not(pointer));
        }
        if let Some(frame) = open_on(menu, area) {
            return Ok(frame);
        }
        if opened.elapsed() > MENU_OPENS {
            let seen = open_frame(menu);
            log::info!("input queue: menu {depth} not open on {area:?}; it reports {seen:?}");
            return Err(if seen.is_some() {
                "the menu opened outside the Agent Display"
            } else {
                "the menu didn't open"
            });
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Choose an item of `target`'s app's menu bar with the user's pointer
/// (ADR 0013, "Menu items of Electron apps"): a real click on the title on
/// the Agent Display's own menu bar, then on the item in the menu that
/// opens there. Electron then sees a mouse event, not a shortcut (#39).
/// `path` runs from the menu bar title down to the item, as
/// `ax::menu_bar_path` gives it. `go` is checked before every event, with
/// the user's touch, the app still in front and the menu still open. No
/// key is ever sent; a menu left open on any stop closes with `AXCancel`.
/// A press that has to stop while its button is down closes the menu
/// first, so the release picks nothing, then goes up where
/// `find_safe_release` says, never over Agent Screen's own windows or a
/// Protected App; with no such point it goes to the app alone, when
/// `can_post_to_target` allows.
pub(crate) fn pick_menu_item(
    target: WindowTarget,
    area: Rect,
    path: &[(usize, String)],
    go: impl Fn((f64, f64)) -> bool,
    find_safe_release: impl Fn((f64, f64)) -> Option<(f64, f64)>,
    can_post_to_target: impl Fn() -> bool,
) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    if path.len() < 2 {
        return Outcome::Refused("the item is not in a menu of the app's menu bar");
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let poster = Poster {
        source: Some(source),
        flags: CGEventFlags(0),
    };
    let pid = target.pid;
    let front = || crate::mac::app::frontmost_pid() == Some(pid);
    let allowed = |at| go(at) && !touched() && !secure_blocked();
    let why_not = |at| {
        if touched() {
            "the user moved the mouse or pressed a key"
        } else if !front() {
            "the foreground app changed"
        } else if !allowed(at) {
            "the approval or the display changed"
        } else {
            "the menu closed"
        }
    };
    if !allowed(area.mid()) {
        return Outcome::Refused("the approval ended before the click");
    }
    let _holding = Holding::new(pid);
    if let Err(why) = come_forward(target, || allowed(area.mid())) {
        return Outcome::Refused(why);
    }
    let Some(items) = crate::mac::ax::menu_bar_elements(pid, path) else {
        return Outcome::Refused("the menu item is no longer where it was in the app's menu bar");
    };
    let title = &items[0];
    let Some(at) = title_on_display(title, area) else {
        return Outcome::Refused("the menu bar title has no place on the Agent Display's menu bar");
    };
    // The menu bar shows the app in front. It may also hide until the
    // pointer reaches the top of the screen: wait for the title to show.
    if !poster.post(CGEventType::MouseMoved, at) {
        return Outcome::Refused("the mouse event could not be created");
    }
    if let Err(why) = wait_for_title(pid, &path[0].1, at, &allowed, &front, &why_not) {
        return Outcome::Refused(why);
    }
    let mut pointer = at;
    let stop = |why: &'static str| {
        close_menu(title);
        Outcome::Stopped(why)
    };
    let abort = Abort {
        pid,
        close: &|| close_menu(title),
        find_safe_release: &find_safe_release,
        can_post_to_target: &can_post_to_target,
    };
    if let Err(why) = click(&poster, at, &allowed, &front, &abort) {
        return stop(why);
    }
    // Each level: the menu opens on the display, then the pointer goes to
    // the next item. Into a submenu it moves across first, so it doesn't
    // cross its menu's other items, which would close the submenu.
    let mut menu_of = title.clone();
    for (depth, item) in items.iter().enumerate().skip(1) {
        let Some(menu) = crate::mac::ax::submenu(&menu_of) else {
            return stop("the menu has no items");
        };
        let frame = match wait_for_menu(&menu, area, depth, pointer, &allowed, &front, &why_not) {
            Ok(frame) => frame,
            Err(why) => return stop(why),
        };
        log::info!("input queue: menu {depth} open at {frame:?}, display {area:?}");
        let Some(spot) = crate::mac::ax::frame(item).filter(|f| menu_press::on_display(*f, area))
        else {
            return stop("the menu item is not on the Agent Display");
        };
        let to = spot.mid();
        let corner = if depth == 1 {
            (pointer.0, to.1)
        } else {
            (to.0, pointer.1)
        };
        for leg in [corner, to] {
            if let Err(why) = glide(&poster, pointer, leg, |at| {
                allowed(at) && front() && open_on(&menu, area).is_some()
            }) {
                return stop(if why {
                    why_not(pointer)
                } else {
                    "a mouse event could not be created"
                });
            }
            pointer = leg;
        }
        if depth + 1 < items.len() {
            menu_of = item.clone();
            continue;
        }
        if open_on(&menu, area).is_none() {
            return stop("the menu closed");
        }
        if let Err(why) = click(&poster, to, &allowed, &front, &abort) {
            return stop(why);
        }
    }
    // The chosen item blinks before its menu goes away.
    let clicked = std::time::Instant::now();
    while crate::mac::ax::submenu(title).is_some_and(|m| open_frame(&m).is_some()) {
        if clicked.elapsed() > MENU_OPENS {
            return stop("the menu stayed open after the click, so the item didn't take it");
        }
        thread::sleep(Duration::from_millis(30));
    }
    Outcome::Done
}

/// Move the pointer from `from` to `to` in small steps, checking `ok`
/// before each. Err(true) when `ok` stopped it, Err(false) when an event
/// could not be made.
fn glide(
    poster: &Poster,
    from: (f64, f64),
    to: (f64, f64),
    ok: impl Fn((f64, f64)) -> bool,
) -> Result<(), bool> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let steps = super::step_count(dx.hypot(dy), STEP * 2.0, 1, 200);
    for i in 1..=steps {
        let t = f64::from(i) / f64::from(steps);
        let at = (from.0 + dx * t, from.1 + dy * t);
        if !ok(at) {
            return Err(true);
        }
        if !poster.post(CGEventType::MouseMoved, at) {
            return Err(false);
        }
        thread::sleep(Duration::from_millis(8));
    }
    thread::sleep(Duration::from_millis(60));
    Ok(())
}
