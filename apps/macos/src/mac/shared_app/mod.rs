//! Input for an agent's window of the user's front app, through
//! accessibility, with no events posted (#110; the rules are in
//! `agent_screen_model::shared_app`). Every call blocks on the app, so
//! everything here runs off the main thread.

use super::ax::{self, Element};
use crate::model::WindowTarget;
use agent_screen_model::shared_app::{self as rules, ElementUse};
use objc2_application_services::AXUIElement;
use objc2_core_foundation::{CFBoolean, CFString, CFURL};

mod edits;
#[cfg(test)]
mod poll_tests;

pub(crate) use edits::{cancel, confirm, delete_backward, insert, select_all, tab};

/// What a field holds after the agent's last edit there, and its
/// selection then. An unfocused field's own selection means nothing, as
/// no click placed a caret in it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Selection {
    pub value: String,
    pub range: (usize, usize),
}

/// What is under a click in the agent's window.
pub(crate) enum Hit {
    Text(Element),
    Press(Element),
    /// A control whose press opens a menu, as a page's select.
    Menu(Element),
    /// Nothing that takes a press or text: the role and actions of the
    /// element under the point.
    Nothing(String, Vec<String>),
    /// Accessibility named no element of that window there.
    Unknown,
}

/// What an element is called, for a message: its title, description or
/// placeholder, else its role.
pub(crate) fn label(element: &Element) -> String {
    ["AXTitle", "AXDescription", "AXPlaceholderValue"]
        .into_iter()
        .find_map(|name| ax::string_attribute(element, name).filter(|s| !s.trim().is_empty()))
        .or_else(|| ax::string_attribute(element, "AXRoleDescription"))
        .unwrap_or_else(|| "element".into())
}

fn role(element: &Element) -> String {
    ax::string_attribute(element, "AXRole").unwrap_or_default()
}

/// Whether pressing `element` opens a menu, which takes the user's
/// keyboard while it is open (`rules::opens_menu`).
pub(crate) fn opens_menu(element: &Element) -> bool {
    let role = role(element);
    if !rules::may_open_menu(&role) {
        return false;
    }
    rules::opens_menu(&role, ax::in_web_area(element), holds_menu(element))
}

/// Whether `element` holds a menu among its children: Chromium lists a
/// select's options as menu items right under it, and a page's button with
/// aria-haspopup, also a pop-up button, holds none.
pub(crate) fn holds_menu(element: &Element) -> bool {
    ax::elements_attribute(element, "AXChildren")
        .iter()
        .any(|c| matches!(role(c).as_str(), "AXMenu" | "AXMenuItem"))
}

/// Where a press's effect is read: the agent's window, its page, or the
/// window itself where it shows none, and the element pressed.
#[derive(Clone)]
pub(crate) struct Page {
    window: Element,
    root: Element,
    pressed: Element,
}

// SAFETY: accessibility elements are CF objects that may be used from any thread, as `ax::Sendable` does.
unsafe impl Send for Page {}

/// Elements of the page a digest reads, and of the pressed element: a
/// read takes about 50 µs an element in Chromium.
const PAGE_ELEMENTS: usize = 1000;
const PRESSED_ELEMENTS: usize = 200;

pub(crate) fn page(target: WindowTarget, pressed: &Element) -> Option<Page> {
    let window = ax::window_element(target)?;
    let root = ax::web_area(&window).unwrap_or_else(|| window.clone());
    Some(Page {
        window,
        root,
        pressed: pressed.clone(),
    })
}

/// A digest of the page's first `PAGE_ELEMENTS`: read before a press and
/// once at the end, as it keeps the app busy for tens of milliseconds.
pub(crate) fn page_digest(page: &Page) -> u64 {
    ax::page_digest(&page.root, PAGE_ELEMENTS).0
}

/// A digest of what changes cheaply read while waiting for a press's
/// effect: the page's address, the window's title and the pressed
/// element's own tree.
pub(crate) fn quick_digest(page: &Page) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for (element, name) in [(&page.root, "AXURL"), (&page.window, "AXTitle")] {
        text(element, name).hash(&mut hasher);
    }
    ax::page_digest(&page.pressed, PRESSED_ELEMENTS)
        .0
        .hash(&mut hasher);
    hasher.finish()
}

/// The app's focused element, when it is in the agent's window `window`:
/// the pressed element, which a press focuses, reads as one value. None
/// when the read timed out or focus is elsewhere, as in the user's
/// window, where they may move it while the press is watched.
pub(crate) fn focus_digest(page: &Page, pid: i32, window: u32) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let app = ax::application(pid);
    // SAFETY: `app` is a live AX element, and setting its messaging timeout only stores the value on it.
    unsafe { app.set_messaging_timeout(0.2) };
    let focused = ax::element_attribute(&app, "AXFocusedUIElement")?;
    if ax::same(&focused, &page.pressed) {
        return Some(1);
    }
    if ax::window_of(&focused) != Some(window) {
        return None;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let f: &objc2_core_foundation::CFType = &focused;
    f.hash(&mut hasher);
    Some(hasher.finish())
}

/// How many windows of `pid` are on Agent Displays: the user opening or
/// closing a window of their own doesn't count as a press's effect.
pub(crate) fn agent_windows(pid: i32) -> usize {
    super::windows::all()
        .iter()
        .filter(|w| w.target.pid == pid && super::input::on_agent_display_at(w.bounds))
        .count()
}

/// Whether window `focused` is on the Agent Display that window `target`
/// is on, the Agent Session's own: a Handover or the agent's window
/// (#162), or a stray of the user's under ADR 0007. False when either isn't
/// on screen, or `target` isn't on an Agent Display.
pub(crate) fn on_display_of(target: u32, focused: u32) -> bool {
    let all = super::windows::all();
    let mid = |id: u32| {
        all.iter()
            .find(|w| w.target.window_id == id)
            .map(|w| w.bounds.mid())
    };
    let (Some(target), Some(focused)) = (mid(target), mid(focused)) else {
        return false;
    };
    super::cg::active_displays()
        .into_iter()
        .filter(|&d| super::cg::is_agent_screen(d))
        .map(super::cg::display_bounds)
        .any(|area| area.contains(target) && area.contains(focused))
}

/// Whether `pid` has a window on the user's screens, off the Agent
/// Displays, where the user may be working.
pub(crate) fn user_window(pid: i32) -> bool {
    super::windows::all()
        .iter()
        .any(|w| w.target.pid == pid && !super::input::on_agent_display_at(w.bounds))
}

/// Test hook (`debugFocusUnknown`): the front app's focused window reads
/// as unknown, as when the app doesn't answer in time.
static FOCUS_UNKNOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn force_focus_unknown(on: bool) {
    FOCUS_UNKNOWN.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn focus_forced_unknown() -> bool {
    FOCUS_UNKNOWN.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether posted input reaches `target` and no window of the user's, read
/// now: its app isn't the front app, or its focused window is `target` or
/// another of the agent's on the same display, or focus is unknown and the
/// app has no window on the user's screens (`Front::shared`), as
/// `control::shared_app::posted_press_allowed` decides before a click.
pub(crate) fn posts_to(target: WindowTarget) -> bool {
    let pid = target.pid;
    let in_front = super::input::front() == Some(pid);
    let focused = (in_front && !focus_forced_unknown())
        .then(|| ax::focused_window_id(pid))
        .flatten()
        .map(|window| rules::Focused {
            window,
            on_target_display: window != target.window_id
                && on_display_of(target.window_id, window),
            user_window: user_window(pid),
        });
    let front = rules::Front::of(in_front, focused, target.window_id);
    !front.shared(front == rules::Front::FocusUnknown && user_window(pid))
}

/// A string or URL attribute as text; empty when it is neither.
fn text(element: &Element, name: &str) -> String {
    let Some(value) = ax::attribute(element, name) else {
        return String::new();
    };
    if let Some(s) = value.downcast_ref::<CFString>() {
        return s.to_string();
    }
    value
        .downcast_ref::<CFURL>()
        .map(|u| u.string().to_string())
        .unwrap_or_default()
}

/// Whether Return on `element` would press or confirm it, as `confirm`
/// does, rather than fail.
pub(crate) fn confirm_acts(element: &Element) -> bool {
    if opens_menu(element) {
        return false;
    }
    let actions = ax::actions(element);
    let field = rules::element_use(&role(element), &actions, false) == ElementUse::Text;
    actions.iter().any(|a| a == "AXConfirm") || (!field && actions.iter().any(|a| a == "AXPress"))
}

/// Why a control that opens a menu isn't pressed beside the user's
/// window, for the agent.
pub(crate) fn menu_refusal(element: &Element) -> String {
    format!(
        "\"{}\" opens a menu when pressed, as a web page's select does, and an open menu takes the user's keyboard, so it was not pressed and no menu was opened. To choose one of its items, call act_on_element with action set_value and the item's exact title, which chooses it without opening the menu where Agent Screen can, and otherwise says why not and what to do instead",
        label(element)
    )
}

fn flag(element: &AXUIElement, name: &str) -> Option<bool> {
    ax::attribute(element, name).and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
}

/// The elements up from `element` to its window, nearest first.
fn ancestors(element: &Element) -> Vec<Element> {
    let mut out = Vec::new();
    let mut at = element.clone();
    while out.len() < 64 {
        let Some(parent) = ax::element_attribute(&at, "AXParent") else {
            break;
        };
        if role(&parent) == "AXWindow" {
            break;
        }
        out.push(parent.clone());
        at = parent;
    }
    out
}

/// The elements under `scope` in tree order, as far as `MAX` visits go,
/// that `keep` takes.
fn descendants(scope: &Element, keep: impl Fn(&Element) -> bool) -> Vec<Element> {
    const MAX: usize = 5000;
    let mut out = Vec::new();
    let mut stack: Vec<Element> = ax::elements_attribute(scope, "AXChildren")
        .into_iter()
        .rev()
        .collect();
    let mut visits = 0;
    while let Some(element) = stack.pop() {
        visits += 1;
        if visits > MAX {
            break;
        }
        if keep(&element) {
            out.push(element.clone());
        }
        stack.extend(
            ax::elements_attribute(&element, "AXChildren")
                .into_iter()
                .rev(),
        );
    }
    out
}

/// The element at `at` in `target`'s window: a field, or the nearest
/// element up from there that takes a press, as a link around its text.
pub(crate) fn hit(target: WindowTarget, at: (f64, f64)) -> Hit {
    ax::ensure_web_tree(target);
    let Some(mut element) = ax::element_at(target.pid, at) else {
        return Hit::Unknown;
    };
    if ax::window_of(&element) != Some(target.window_id) {
        return Hit::Unknown;
    }
    let first = role(&element);
    let mut first_actions = Vec::new();
    // The nearest element up from the point drawn as something to press,
    // as a link around its text: Dia lists AXPress on none of a page's
    // elements, so a click on a link's text found nothing to press.
    let mut press_role = None;
    for level in 0..8 {
        let role = role(&element);
        if matches!(role.as_str(), "AXWindow" | "AXWebArea" | "AXSheet") {
            break;
        }
        let actions = ax::actions(&element);
        if level == 0 {
            first_actions.clone_from(&actions);
        }
        match rules::element_use(&role, &actions, opens_menu(&element)) {
            ElementUse::Text => return Hit::Text(element),
            ElementUse::Press => return Hit::Press(element),
            ElementUse::Menu => return Hit::Menu(element),
            ElementUse::Nothing => {}
        }
        if press_role.is_none() && rules::press_anyway(&role) {
            press_role = Some(element.clone());
        }
        let Some(parent) = ax::element_attribute(&element, "AXParent") else {
            break;
        };
        element = parent;
    }
    // No press role opens a menu (`rules::press_anyway`), so this takes no
    // more reads.
    if let Some(element) = press_role {
        return Hit::Press(element);
    }
    Hit::Nothing(first, first_actions)
}

/// Whether `field` is a text field of `target`'s window that takes text
/// and says what it holds.
pub(crate) fn takes_text(field: &Element, target: WindowTarget) -> bool {
    ax::window_of(field) == Some(target.window_id)
        && rules::takes_text(
            &role(field),
            ax::string_attribute(field, "AXValue").is_some(),
            ax::settable(field, "AXValue"),
        )
}

/// Outcome of an accessibility mutation beside the user's window.
/// `Stopped` means Takeover stopped the display before or during the action;
/// `Refused` means the app rejected the write before mutating (safe to retry);
/// `Unverified` means the app accepted the write or returned an error after
/// attempting it, so the caller must check focus and must not retry blindly.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum WriteError {
    #[error("stopped by display takeover")]
    Stopped,
    #[error("write refused: {0}")]
    Refused(String),
    #[error("write unverified: {0}")]
    Unverified(String),
}
