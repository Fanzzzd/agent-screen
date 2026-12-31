use super::actions::{element_at, element_at_in, try_action, try_element_at_in};
use super::ffi::{
    Budget, DOCK_NAMES, DOCK_NAMES_ARRAY, ITEM_NAMES, ITEM_NAMES_ARRAY, MENU_NAMES_ARRAY,
    NEW_WINDOW_NAMES, NEW_WINDOW_NAMES_ARRAY, application, attribute, children_from_slot,
    element_attribute, elements, elements_attribute, face_from, multiple_values_result,
    multiple_values_with, string_attribute, string_from_slot, try_element_attribute,
    try_elements_attribute, try_string_attribute,
};
use super::{Element, MenuEntry, Snapshot, pick_new_window};
use crate::model::Rect;
use crate::numbers::Face;
use agent_screen_model::menu_press::{MenuWalkStep, menu_item_walk_step};
use agent_screen_model::tree::{Completeness, TruncationReasons};
use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{CFBoolean, CFNumber, CFRetained, CFString};
use std::fmt::Write as _;
use std::ptr::NonNull;
use std::time::{Duration, Instant};

/// A row's name: its first static text in depth-first pre-order, within
/// three levels and 40 elements, that `real_click::names_row` takes, or
/// else its own title or description. The walk stops at that text.
pub(super) fn item_name(item: &AXUIElement, budget: &Budget) -> Option<String> {
    fn walk(
        e: &AXUIElement,
        depth: usize,
        seen: &mut usize,
        texts: &mut Vec<String>,
        budget: &Budget,
    ) {
        let found = texts
            .last()
            .is_some_and(|t| agent_screen_model::real_click::names_row(t));
        if depth > 3 || *seen >= 40 || found || !budget.arm(e) {
            return;
        }
        *seen += 1;
        let Some(values) = multiple_values_with(e, &ITEM_NAMES, &ITEM_NAMES_ARRAY) else {
            return;
        };
        let role = values[0]
            .downcast_ref::<CFString>()
            .map(ToString::to_string);
        if depth > 0 && role.as_deref() == Some("AXStaticText") {
            let text = values[1]
                .downcast_ref::<CFString>()
                .map(ToString::to_string)
                .filter(|t| !t.trim().is_empty())
                .or_else(|| {
                    values[2]
                        .downcast_ref::<CFString>()
                        .map(ToString::to_string)
                        .filter(|t| !t.trim().is_empty())
                });
            texts.extend(text);
            return;
        }
        for child in elements(&values[3]) {
            walk(&child, depth + 1, seen, texts, budget);
        }
    }
    let mut texts = Vec::new();
    walk(item, 0, &mut 0, &mut texts, budget);
    if let Some(name) = agent_screen_model::real_click::item_name(&texts) {
        return Some(name.to_string());
    }
    ["AXTitle", "AXDescription"]
        .into_iter()
        .filter_map(|a| {
            budget
                .arm(item)
                .then(|| string_attribute(item, a))
                .flatten()
        })
        .find(|t| !t.trim().is_empty())
}

/// What `press_menu_item_at` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuPress {
    Pressed,
    /// No item there took a press: a posted click may still go out.
    NoItem,
    /// The menu is no longer what the press was aimed at: nothing may go out.
    Held,
}

/// Press the menu item at a global point of an open pop-up menu, as a
/// web page's select or an AppKit / `ExtensionKit` pop-up button shows (#205,
/// #207). A menu tracks the real pointer, not the events posted to its app,
/// so a posted click can't choose an item. Finding the item can wait on the
/// app, so `still_there` is asked after that, just before the press.
///
/// Hit-testing a menu item's label or checkmark can return a child element
/// rather than the `AXMenuItem` itself, and an `ExtensionKit` `.appex` pane's
/// menu may answer through either the `.appex` pid or the host app's pid.
pub(crate) fn press_menu_item_at(
    pids: &[i32],
    at: (f64, f64),
    allowed: impl Fn() -> bool,
    still_there: impl FnMut() -> bool,
) -> MenuPress {
    let arm = |e: &AXUIElement| {
        // SAFETY: `e` is a live AX element, and setting its messaging timeout only stores the value on it.
        unsafe { e.set_messaging_timeout(0.15) };
    };
    press_walk(
        pids.iter().map(|&pid| {
            let app = application(pid);
            arm(&app);
            element_at_in(&app, at).inspect(|el| arm(el))
        }),
        |el| string_attribute(el, "AXRole"),
        |el| element_attribute(el, "AXParent").inspect(|el| arm(el)),
        allowed,
        still_there,
        |el| {
            // SAFETY: the action name is a live CFString and the element is live; a busy or gone app only makes the request return an error.
            let answer = unsafe { el.perform_action(&CFString::from_static_str("AXPress")) };
            answer == AXError::Success
        },
    )
}

/// `press_menu_item_at` over what each process finds at the point, asked one
/// process at a time.
pub(crate) fn press_walk<T>(
    mut hits: impl Iterator<Item = Option<T>>,
    role: impl Fn(&T) -> Option<String>,
    parent: impl Fn(&T) -> Option<T>,
    allowed: impl Fn() -> bool,
    mut still_there: impl FnMut() -> bool,
    press: impl Fn(&T) -> bool,
) -> MenuPress {
    while allowed()
        && let Some(hit) = hits.next()
    {
        let mut el = hit;
        // At most 2 AXParent hops (the hit, parent, grandparent).
        for _ in 0..3 {
            let Some(e) = el else { break };
            if !allowed() {
                return MenuPress::NoItem;
            }
            match menu_item_walk_step(role(&e).as_deref()) {
                MenuWalkStep::Press => {
                    if !still_there() {
                        return MenuPress::Held;
                    }
                    if !allowed() {
                        return MenuPress::NoItem;
                    }
                    if press(&e) {
                        return MenuPress::Pressed;
                    }
                    break;
                }
                MenuWalkStep::Stop => break,
                MenuWalkStep::Up => el = parent(&e),
            }
        }
    }
    MenuPress::NoItem
}

/// Dismiss an open pop-up menu (`AXMenu`) at `at` through `AXCancel` when a
/// background or Viewer click lands outside the menu (#207). Modal `NSMenu`
/// tracking ignores posted mouse clicks outside its window until cancelled.
pub(crate) fn cancel_menu_at(pids: &[i32], at: (f64, f64), allowed: impl Fn() -> bool) -> bool {
    pids.iter().any(|&pid| {
        cancel_menu_until(pid, at, Instant::now() + MENU_ATTEMPT, &allowed) == Cancel::Requested
    })
}

const MENU_ATTEMPT: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cancel {
    /// `AXCancel` was accepted. Wait for the window to disappear.
    Requested,
    /// Accessibility answered and the window contains no menu.
    NotMenu,
    /// A failed read or cancellation leaves the window in doubt.
    Unconfirmed,
}

/// Share one deadline across the hit test, parent walk and cancellation.
/// One slow window gets at most one attempt before we visit its peers.
pub(crate) fn cancel_menu_until(
    pid: i32,
    at: (f64, f64),
    deadline: Instant,
    allowed: impl Fn() -> bool,
) -> Cancel {
    let budget = Budget(deadline.min(Instant::now() + MENU_ATTEMPT));
    let app = application(pid);
    if !allowed() || !budget.arm(&app) {
        return Cancel::Unconfirmed;
    }
    let arm = |e: &AXUIElement| {
        (allowed() && budget.arm(e))
            .then_some(())
            .ok_or(AXError::CannotComplete)
    };
    cancel_walk(
        try_element_at_in(&app, at),
        |e| {
            arm(e)?;
            try_string_attribute(e, "AXRole")
        },
        |e| {
            arm(e)?;
            try_element_attribute(e, "AXParent")
        },
        |e| {
            arm(e)?;
            // SAFETY: the retained hit and static action name are valid throughout the synchronous AX call.
            let answer = unsafe { e.perform_action(&CFString::from_static_str("AXCancel")) };
            (answer == AXError::Success).then_some(()).ok_or(answer)
        },
    )
}

pub(super) fn cancel_walk<T>(
    hit: Result<Option<T>, AXError>,
    role: impl Fn(&T) -> Result<Option<String>, AXError>,
    parent: impl Fn(&T) -> Result<Option<T>, AXError>,
    cancel: impl FnOnce(&T) -> Result<(), AXError>,
) -> Cancel {
    let mut el = match hit {
        Ok(Some(el)) => el,
        Ok(None) => return Cancel::NotMenu,
        Err(_) => return Cancel::Unconfirmed,
    };
    for _ in 0..4 {
        let Ok(role) = role(&el) else {
            return Cancel::Unconfirmed;
        };
        match role.as_deref() {
            Some("AXMenu") => {
                return match cancel(&el) {
                    Ok(()) => Cancel::Requested,
                    Err(_) => Cancel::Unconfirmed,
                };
            }
            Some("AXWindow" | "AXApplication") => return Cancel::NotMenu,
            _ => {}
        }
        el = match parent(&el) {
            Ok(Some(el)) => el,
            Ok(None) if role.as_deref() != Some("AXMenuItem") => return Cancel::NotMenu,
            Ok(None) | Err(_) => return Cancel::Unconfirmed,
        };
    }
    Cancel::Unconfirmed
}

/// The items of a menu bar title, numbered from `first`, or None when
/// `item` is not a menu bar title. Reading items leaves the menu closed;
/// `AXPress` on an item chooses it without opening anything. Electron takes
/// that press for the item's shortcut, so an item of its menu bar can go
/// through the Input Queue as a real click instead (ADR 0013).
pub(crate) fn menu_items(item: &AXUIElement, first: usize) -> Option<Snapshot> {
    if string_attribute(item, "AXRole")? != "AXMenuBarItem" {
        return None;
    }
    let menu = match try_elements_attribute(item, "AXChildren") {
        Ok(children) => children.into_iter().next()?,
        Err(AXError::AttributeUnsupported) => return None,
        Err(_) => {
            return Some(Snapshot {
                tree: String::new(),
                elements: Vec::new(),
                faces: Vec::new(),
                texts: Vec::new(),
                title: None,
                completeness: Completeness::Truncated(TruncationReasons::PARTIAL_READ),
                depth_limited: false,
            });
        }
    };
    let mut truncation = TruncationReasons::empty();
    let mut listed = Listed::default();
    list_menu(&menu, 0, first, &mut listed, &mut truncation);
    Some(Snapshot {
        tree: listed.lines.join("\n"),
        elements: listed.elements,
        texts: vec![(0, Ok(None)); listed.faces.len()],
        faces: listed.faces,
        title: None,
        completeness: Completeness::from_reasons(truncation),
        depth_limited: false,
    })
}

pub(super) const MENU_NAMES: [&str; 9] = [
    "AXTitle",
    "AXChildren",
    "AXMenuItemCmdChar",
    "AXMenuItemCmdModifiers",
    "AXEnabled",
    "AXMenuItemMarkChar",
    "AXRole",
    "AXSubrole",
    "AXDescription",
];

#[derive(Default)]
struct Listed {
    lines: Vec<String>,
    elements: Vec<Element>,
    faces: Vec<(Face, Option<Rect>)>,
}

fn list_menu(
    menu: &AXUIElement,
    depth: usize,
    first: usize,
    listed: &mut Listed,
    truncation: &mut TruncationReasons,
) {
    let indent = "  ".repeat(depth);
    let children = match try_elements_attribute(menu, "AXChildren") {
        Ok(children) => children,
        Err(AXError::AttributeUnsupported) => return,
        Err(_) => {
            *truncation |= TruncationReasons::PARTIAL_READ;
            return;
        }
    };
    for element in children {
        let Ok(values) = multiple_values_result(&element, &MENU_NAMES, &MENU_NAMES_ARRAY) else {
            *truncation |= TruncationReasons::PARTIAL_READ;
            continue;
        };
        let title = match string_from_slot(&values[0]) {
            Ok(Some(t)) if !t.is_empty() => t,
            Ok(_) => continue, // a separator
            Err(_) => {
                *truncation |= TruncationReasons::PARTIAL_READ;
                continue;
            }
        };
        let sub_children = children_from_slot(&values[1]).unwrap_or_else(|_| {
            *truncation |= TruncationReasons::PARTIAL_READ;
            Vec::new()
        });
        if let Some(sub) = sub_children.first() {
            if depth < 2 {
                listed.lines.push(format!("{indent}\"{title}\" submenu:"));
                list_menu(sub, depth + 1, first, listed, truncation);
            } else {
                *truncation |= TruncationReasons::DEPTH_CAP;
            }
            continue;
        }
        let face = match face_from([&values[6], &values[7], &values[0], &values[8]]) {
            Ok(face) if face.role != Face::UNKNOWN => face,
            _ => {
                *truncation |= TruncationReasons::PARTIAL_READ;
                continue;
            }
        };
        let mut line = format!(
            "{indent}[{}] menuitem \"{title}\"",
            first + listed.elements.len()
        );
        if let Some(key) = values[2]
            .downcast_ref::<CFString>()
            .map(ToString::to_string)
            .and_then(|key| {
                let mods = values[3]
                    .downcast_ref::<CFNumber>()
                    .and_then(CFNumber::as_i64)
                    .unwrap_or(0);
                format_shortcut(&key, mods)
            })
        {
            write!(line, " key=\"{key}\"").expect("writing to a String cannot fail");
        }
        if values[4]
            .downcast_ref::<CFBoolean>()
            .is_some_and(|b| !b.as_bool())
        {
            line += " disabled";
        }
        if values[5]
            .downcast_ref::<CFString>()
            .is_some_and(|m| !m.to_string().is_empty())
        {
            line += " checked";
        }
        listed.lines.push(line);
        listed.elements.push(element);
        listed.faces.push((face, None));
    }
}

/// What came of asking a running app for a new window through its menus.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum NewWindow {
    Pressed,
    /// The item is there but greyed out, as while a dialog is open.
    Disabled,
    /// No item opens a plain window.
    Missing,
    /// The menus can't be read or the press failed, as just after launch.
    NotReady,
}

pub(super) fn collect_new_window_entries(menus: &[Element]) -> (Vec<MenuEntry>, Vec<Element>) {
    let mut entries = Vec::new();
    let mut elements_out = Vec::new();
    let parse_item = |item: &AXUIElement, parent: Option<String>| {
        if let Some(values) = multiple_values_with(item, &NEW_WINDOW_NAMES, &NEW_WINDOW_NAMES_ARRAY)
        {
            let title_opt = values[0]
                .downcast_ref::<CFString>()
                .map(ToString::to_string);
            let submenu = elements(&values[1]);
            let shortcut = values[2]
                .downcast_ref::<CFString>()
                .map(ToString::to_string)
                .and_then(|key| {
                    let mods = values[3]
                        .downcast_ref::<CFNumber>()
                        .and_then(CFNumber::as_i64)
                        .unwrap_or(0);
                    format_shortcut(&key, mods)
                });
            let entry = MenuEntry {
                title: title_opt.clone().unwrap_or_default(),
                shortcut,
                parent,
                has_submenu: !submenu.is_empty(),
            };
            (entry, title_opt, submenu)
        } else {
            let title_opt = string_attribute(item, "AXTitle");
            let submenu = elements_attribute(item, "AXChildren");
            let entry = MenuEntry {
                title: title_opt.clone().unwrap_or_default(),
                shortcut: shortcut(item),
                parent,
                has_submenu: !submenu.is_empty(),
            };
            (entry, title_opt, submenu)
        }
    };
    for title in menus {
        for menu in elements_attribute(title, "AXChildren") {
            for item in elements_attribute(&menu, "AXChildren") {
                let (entry, parent, submenu) = parse_item(&item, None);
                entries.push(entry);
                elements_out.push(item);
                for sub in submenu {
                    for inner in elements_attribute(&sub, "AXChildren") {
                        let (mut inner_entry, _, _) = parse_item(&inner, parent.clone());
                        inner_entry.has_submenu = false;
                        entries.push(inner_entry);
                        elements_out.push(inner);
                    }
                }
            }
        }
    }
    (entries, elements_out)
}

/// Presses the item `pick_new_window` chooses in a running app's menus.
/// Find and press the app's New Window menu item, calling `before_press`
/// immediately before posting the shortcut or pressing the enabled item (never
/// when menus are unread, disabled, or have no New Window item) (#413).
pub(crate) fn press_new_window_with(pid: i32, before_press: impl FnOnce()) -> NewWindow {
    let Some(bar) = element_attribute(&application(pid), "AXMenuBar") else {
        return NewWindow::NotReady;
    };
    let menus = elements_attribute(&bar, "AXChildren");
    if menus.is_empty() {
        return NewWindow::NotReady;
    }
    let (entries, elements) = collect_new_window_entries(&menus);
    match pick_new_window(&entries) {
        None => NewWindow::Missing,
        Some(i) => {
            let enabled = attribute(&elements[i], "AXEnabled")
                .and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
                .unwrap_or(true);
            // The item's own shortcut, where it has one: the app makes the
            // window as for a key press, and tells the catch at once. A
            // press through accessibility reports the window only after.
            // Not while the app's focused window is the user's, as in a
            // browser they type in (#110): the posted key would reach
            // their window and its page.
            let chord = entries[i]
                .shortcut
                .as_deref()
                .and_then(|s| crate::keychord::KeyChord::parse(s).ok())
                .filter(|_| crate::mac::input::keys_stay_on_agent_displays(pid));
            if !enabled {
                NewWindow::Disabled
            } else if let Some(chord) = chord {
                before_press();
                crate::mac::input::post_key_to_pid(pid, chord);
                NewWindow::Pressed
            } else {
                before_press();
                if try_action(&elements[i], "AXPress") {
                    // A busy app may answer CannotComplete for a press that ran:
                    // pressing again could open a second window, so the catch
                    // decides whether one came.
                    NewWindow::Pressed
                } else {
                    NewWindow::NotReady
                }
            }
        }
    }
}

/// Press the Window menu item that shows a running app's main window
/// again (`launch::pick_reopen_item`), as WeChat's "Weixin" or WeCom's
/// "WeCom": the last step of a reopen (#413). Reading the menus opens
/// nothing, and `AXPress` on an item chooses it without opening its menu.
/// False when the app has no such item or the press failed. Blocking.
pub(crate) fn press_reopen_item(pid: i32, app_names: &[String]) -> bool {
    use agent_screen_model::launch::{MenuBarItem, pick_reopen_item};
    let Some(bar) = element_attribute(&application(pid), "AXMenuBar") else {
        return false;
    };
    let mut items = Vec::new();
    let mut elements = Vec::new();
    for title in elements_attribute(&bar, "AXChildren") {
        let menu_title = string_attribute(&title, "AXTitle").unwrap_or_default();
        if menu_title.is_empty() {
            continue;
        }
        for menu in elements_attribute(&title, "AXChildren") {
            for item in elements_attribute(&menu, "AXChildren") {
                let enabled = attribute(&item, "AXEnabled")
                    .and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
                    .unwrap_or(false);
                items.push(MenuBarItem {
                    menu: menu_title.clone(),
                    title: string_attribute(&item, "AXTitle").unwrap_or_default(),
                    enabled,
                });
                elements.push(item);
            }
        }
    }
    let names: Vec<&str> = app_names.iter().map(String::as_str).collect();
    let Some(i) = pick_reopen_item(&items, &names) else {
        tracing::info!("reopen: pid {pid} has no Window menu item for its main window");
        return false;
    };
    tracing::info!(
        "reopen: pressing {:?} > {:?} of pid {pid}",
        items[i].menu,
        items[i].title
    );
    try_action(&elements[i], "AXPress")
}

/// A menu item's key equivalent in the computer tool's key syntax, such as
/// "cmd+shift+n". `AXMenuItemCmdModifiers`: bit 3 means no Command; bits 0-2
/// add Shift, Option and Control.
pub(super) fn shortcut(element: &AXUIElement) -> Option<String> {
    let key = string_attribute(element, "AXMenuItemCmdChar")?;
    let mods = attribute(element, "AXMenuItemCmdModifiers")
        .and_then(|v| v.downcast_ref::<CFNumber>().and_then(CFNumber::as_i64))
        .unwrap_or(0);
    format_shortcut(&key, mods)
}

fn format_shortcut(key: &str, mods: i64) -> Option<String> {
    let key = key.trim();
    if key.chars().count() != 1 || !key.chars().all(|c| c.is_ascii_graphic()) {
        return None;
    }
    // Higher bits, such as Fn for Enter Full Screen, have no key name here.
    if mods & !0xF != 0 {
        return None;
    }
    let mut parts = Vec::new();
    if mods & 4 != 0 {
        parts.push("ctrl");
    }
    if mods & 2 != 0 {
        parts.push("alt");
    }
    if mods & 1 != 0 {
        parts.push("shift");
    }
    if mods & 8 == 0 {
        parts.push("cmd");
    }
    let key = key.to_lowercase();
    parts.push(&key);
    Some(parts.join("+"))
}

/// The app whose Dock icon is at the global point `at`: its name, as the
/// Dock shows it. None off the Dock and for its other items, such as
/// folders and the Trash.
pub(crate) fn dock_app_at(dock: i32, at: (f64, f64)) -> Option<String> {
    let mut element = element_at(dock, at)?;
    // The icon, or a part of it, such as its running indicator.
    for _ in 0..4 {
        let values = multiple_values_with(&element, &DOCK_NAMES, &DOCK_NAMES_ARRAY)?;
        if values[0]
            .downcast_ref::<CFString>()
            .is_some_and(|s| s.to_string() == "AXDockItem")
        {
            let is_app = values[1]
                .downcast_ref::<CFString>()
                .is_some_and(|s| s.to_string() == "AXApplicationDockItem");
            return is_app
                .then(|| {
                    values[2]
                        .downcast_ref::<CFString>()
                        .map(ToString::to_string)
                })
                .flatten();
        }
        let parent = values[3].downcast_ref::<AXUIElement>()?;
        // SAFETY: `parent` is a live reference, so the pointer is non-null and valid; `retain` takes its own reference.
        element = unsafe { CFRetained::retain(NonNull::from(parent)) };
    }
    None
}
