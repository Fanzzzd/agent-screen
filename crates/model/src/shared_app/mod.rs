//! Input for a window of the user's front app (#110). The user works in one
//! window of an app, such as a browser, while the agent works in another of
//! its windows on an Agent Display. Posted keys reach the app's key window,
//! which is the user's, and a posted click on another window of the front
//! app makes that window key, so the user's typing would go there.
//!
//! In that state Agent Screen posts nothing. Text goes into the field the
//! agent last clicked through accessibility, read back after; Return and
//! Escape become that element's confirm, press and cancel actions; Tab and
//! shift+Tab set focus on the next or previous element of the page; a left
//! click becomes a press or picks a field. A control whose press opens a
//! menu, as a select, is never pressed: an open menu takes the user's
//! keyboard. Everything else fails and names the window that holds focus.

use crate::keychord::KeyChord;
#[cfg(not(test))]
use crate::prelude::*;

/// The target app's state as the user sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Front {
    /// Not the front app: posted input and the focus record reach the
    /// agent's window.
    No,
    /// The front app, with a window of the agent's focused, as when an app
    /// the agent started brought itself forward: the target, or another
    /// window on the target's Agent Display with no user window on the user's
    /// screens (#162). Posted input reaches the agent's windows only.
    TargetFocused,
    /// The front app, with another window or sheet on the target's Agent
    /// Display focused (such as an `NSOpenPanel` Go-to-Folder sheet) while
    /// the app also has a window on the user's screens (#696). Discrete keys
    /// and clicks post directly onto the Agent Display, while multi-character
    /// `type` streams keep `#162` protection.
    AgentDisplayFocused,
    /// The front app, with another window off the target's Agent Display
    /// focused, the user's: posted input would reach that window or take its
    /// focus.
    OtherFocused,
    /// The front app, and accessibility didn't say which window has focus.
    FocusUnknown,
}

/// The front app's focused window, as accessibility reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Focused {
    pub window: u32,
    /// Whether it is on the Agent Display the target window is on, the
    /// Agent Session's own: a Handover there, or another window of the
    /// agent's. Such a window isn't the user's, even when the app is their
    /// front app, as `WeCom` was with its only window handed over (#162).
    pub on_target_display: bool,
    /// Whether the app also has a window on the user's screens. The user
    /// may click it during a long `type`, and the keys still going out
    /// would reach it, so then a focused window on the target's display
    /// counts as the user's too.
    pub user_window: bool,
}

impl Front {
    /// From what the system says: whether the target's app is in front, and
    /// its focused window, if accessibility answered. A focused window
    /// anywhere off the target's display, on the user's screen, is the
    /// user's (#110).
    pub fn of(target_is_front: bool, focused: Option<Focused>, target_window: u32) -> Self {
        match (target_is_front, focused) {
            (false, _) => Self::No,
            (true, Some(f))
                if f.window == target_window || (f.on_target_display && !f.user_window) =>
            {
                Self::TargetFocused
            }
            (true, Some(f)) if f.on_target_display => Self::AgentDisplayFocused,
            (true, Some(_)) => Self::OtherFocused,
            (true, None) => Self::FocusUnknown,
        }
    }

    /// Same as [`Self::of`] for an out-of-process hosted panel (`target.pid != host.pid`,
    /// such as `NSOpenPanel` / `NSSavePanel`, #696). Frontmost state is evaluated
    /// against the host app; whenever the host app also has a user window off the
    /// Agent Display (`user_window`), focus on the Agent Display (including the
    /// panel host proxy or its Go-to-Folder sub-sheet) classifies as
    /// `AgentDisplayFocused` so multi-character streams keep `#162` protection
    /// while single discrete keys post cleanly.
    pub fn of_remote(host_is_front: bool, focused: Option<Focused>) -> Self {
        match (host_is_front, focused) {
            (false, _) => Self::No,
            (true, Some(f)) if f.on_target_display && !f.user_window => Self::TargetFocused,
            (true, Some(f)) if f.on_target_display => Self::AgentDisplayFocused,
            (true, Some(_)) => Self::OtherFocused,
            (true, None) => Self::FocusUnknown,
        }
    }

    /// Whether posted events (including multi-character streams) reach the
    /// target window and nothing else.
    pub fn posts(self) -> bool {
        matches!(self, Self::No | Self::TargetFocused)
    }

    /// Whether the user may be working in another window of the target's
    /// app, so a posted click or press could take their focus: one of its
    /// windows off the target display has focus, or none is known to and the
    /// app has a window on the user's screens (`user_window`). An app whose
    /// focused window sits on the target Agent Display (`AgentDisplayFocused`)
    /// is not focused on the user's window.
    pub fn shared(self, user_window: bool) -> bool {
        match self {
            Self::OtherFocused => true,
            Self::FocusUnknown => user_window,
            Self::No | Self::TargetFocused | Self::AgentDisplayFocused => false,
        }
    }
}

/// How a `type` call's text goes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextRoute {
    Post,
    /// Into the remembered field through accessibility. No key events.
    Insert,
    /// Return and Tab are keys, and no field takes them as text.
    RefuseKeysInText,
    Refuse,
}

pub fn text_route(front: Front, text: &str) -> TextRoute {
    match front {
        Front::No | Front::TargetFocused => TextRoute::Post,
        Front::AgentDisplayFocused | Front::OtherFocused if text.contains(['\n', '\r', '\t']) => {
            TextRoute::RefuseKeysInText
        }
        Front::AgentDisplayFocused | Front::OtherFocused => TextRoute::Insert,
        Front::FocusUnknown => TextRoute::Refuse,
    }
}

/// How one key chord of a `key` call goes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyRoute {
    Post,
    /// Return: the remembered element's confirm action, or its press.
    Confirm,
    /// Escape: the remembered element's cancel action.
    Cancel,
    /// cmd+a: select the remembered field's text.
    SelectAll,
    /// Backspace: delete in the remembered field.
    DeleteBackward,
    /// Tab: focus the page's next element that takes focus.
    FocusNext,
    /// shift+Tab: focus the previous one.
    FocusPrevious,
    Refuse,
}

const RETURN: u16 = 36;
const KEYPAD_ENTER: u16 = 76;
const ESCAPE: u16 = 53;
const BACKSPACE: u16 = 51;
const TAB: u16 = 48;
const A: u16 = 0;

pub fn key_route(front: Front, chord: KeyChord) -> KeyRoute {
    match front {
        Front::No | Front::TargetFocused | Front::AgentDisplayFocused => return KeyRoute::Post,
        Front::FocusUnknown => return KeyRoute::Refuse,
        Front::OtherFocused => {}
    }
    let m = chord.modifiers;
    let plain = !(m.control || m.alt || m.command || m.function || m.shift);
    let only_command = m.command && !(m.control || m.alt || m.function || m.shift);
    let only_shift = m.shift && !(m.control || m.alt || m.command || m.function);
    match chord.code {
        RETURN | KEYPAD_ENTER if plain => KeyRoute::Confirm,
        ESCAPE if plain => KeyRoute::Cancel,
        BACKSPACE if plain => KeyRoute::DeleteBackward,
        A if only_command => KeyRoute::SelectAll,
        TAB if plain => KeyRoute::FocusNext,
        TAB if only_shift => KeyRoute::FocusPrevious,
        _ => KeyRoute::Refuse,
    }
}

/// How a click goes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickRoute {
    Post,
    /// A single left click without modifiers: press what is under the
    /// point, or remember the field there, through accessibility.
    Accessibility,
    /// Right clicks, double clicks and clicks with modifiers have no
    /// accessibility action.
    Refuse,
}

/// `user_window`: whether the app has a window on the user's screens.
pub fn click_route(
    front: Front,
    user_window: bool,
    left: bool,
    count: i64,
    modifiers: bool,
) -> ClickRoute {
    match front.shared(user_window) {
        false => ClickRoute::Post,
        // With no window known to hold focus, the user's may: a posted
        // click could take it, so nothing is posted, as beside it.
        true if left && count <= 1 && !modifiers => ClickRoute::Accessibility,
        true => ClickRoute::Refuse,
    }
}

/// What an element under a click is good for, by its accessibility role
/// and actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElementUse {
    /// Text goes in through its value.
    Text,
    Press,
    /// A press opens a menu, which takes the user's keyboard while it is
    /// open: nothing presses it.
    Menu,
    Nothing,
}

const TEXT_ROLES: [&str; 4] = ["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"];

/// Roles whose press can open a menu: a pop-up button, as `AppKit`'s and a
/// web page's select, and a pull-down menu button.
const MENU_ROLES: [&str; 2] = ["AXPopUpButton", "AXMenuButton"];

/// Whether an element's role is one whose press can open a menu.
pub fn may_open_menu(role: &str) -> bool {
    MENU_ROLES.contains(&role)
}

/// Whether pressing an element opens a menu. Chromium also calls a page's
/// button with aria-haspopup a pop-up button, and the page draws the menu
/// that one opens; a select holds its menu among its children. So in a
/// web page a pop-up button without a menu child takes a press, and
/// everywhere else, or where accessibility can't tell the page, it opens
/// a menu.
pub fn opens_menu(role: &str, in_web_page: Option<bool>, holds_menu: bool) -> bool {
    MENU_ROLES.contains(&role) && (in_web_page != Some(true) || holds_menu)
}

/// Roles drawn as something to press. A click on one is pressed through
/// accessibility even when it lists no `AXPress`, as `act_on_element`'s press
/// already does: a click on a GitHub expander in Dia was refused, its
/// element an `AXButton` where neither it nor its parents listed `AXPress`.
const PRESS_ROLES: [&str; 5] = [
    "AXButton",
    "AXLink",
    "AXCheckBox",
    "AXRadioButton",
    "AXDisclosureTriangle",
];

/// Whether a click on the element under the point, which neither it nor
/// its parents says takes a press, is tried as a press all the same.
pub fn press_anyway(role: &str) -> bool {
    PRESS_ROLES.contains(&role)
}

/// `menu` is what `opens_menu` says of the element.
pub fn element_use(role: &str, actions: &[String], menu: bool) -> ElementUse {
    if TEXT_ROLES.contains(&role) {
        return ElementUse::Text;
    }
    if menu {
        return ElementUse::Menu;
    }
    if actions.iter().any(|a| a == "AXPress") {
        return ElementUse::Press;
    }
    ElementUse::Nothing
}

/// What Agent Screen sees of the agent's window around a press. Each is
/// None when it couldn't be read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Watch {
    /// Visible changes counted on its display so far. A small change, as
    /// one digit of a counter, can stay under the count's threshold.
    pub display_changes: Option<u64>,
    /// How many windows its app has.
    pub windows: Option<usize>,
    /// A digest of what can be read cheaply while waiting: the page's
    /// address and title, its focused element and the pressed element's
    /// own tree.
    pub quick: Option<u64>,
    /// The focused element in the agent's window, while one there has
    /// focus. None, no information, as when the read timed out or focus
    /// is in the user's window, where they may move it: never a change.
    pub focus: Option<u64>,
    /// A digest of its page's accessibility tree, which shows a changed
    /// text or value however small; read before the press and once at the
    /// end, as it costs the app tens of milliseconds.
    pub page: Option<u64>,
}

/// What a press did, as far as the display, the page and the app's
/// windows show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Seen,
    /// The page was read before and after, and neither it, the display
    /// nor the app's windows changed.
    NoneSeen,
    /// Nothing changed that could be read, but the page couldn't be.
    Unknown,
}

pub fn effect(before: Watch, after: Watch) -> Effect {
    let differ = |a: Option<u64>, b: Option<u64>| matches!((a, b), (Some(a), Some(b)) if a != b);
    if differ(before.display_changes, after.display_changes)
        || differ(before.quick, after.quick)
        || differ(before.focus, after.focus)
        || differ(before.page, after.page)
        || differ(
            before.windows.map(|w| w as u64),
            after.windows.map(|w| w as u64),
        )
    {
        return Effect::Seen;
    }
    // The display's count alone misses small changes, so only a page
    // read on both sides tells that nothing happened.
    match (before.page, after.page) {
        (Some(_), Some(_)) => Effect::NoneSeen,
        _ => Effect::Unknown,
    }
}

/// Whether a click beside the user's window goes in as a press on the
/// element under it: only when the element lists `AXPress`. An element
/// found only by its role (`press_anyway`) may ignore the press: Dia lists
/// no `AXPress` on a page's elements and ignored every press, 0 of 14
/// (#219). Pressing it anyway left the agent unable to tell whether it
/// acted, and a retry could submit twice. Such a click waits in the
/// Input Queue for the app to leave the front instead, and then goes in
/// as a posted click.
pub fn press_goes_in(listed: bool) -> bool {
    listed
}

/// How `act_on_element`'s press reaches an element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElementPress {
    /// The element lists `AXPress`: press it through accessibility.
    Ax,
    /// It lists none and the app takes posted input: a posted click at its
    /// center, as press already does when `AXPress` is refused.
    PostedClick,
    /// It lists none and the user's window of the app may have focus: wait
    /// in the Input Queue as a click at its center.
    WaitForFront,
    /// It lists none, and a click at its center can't reach it.
    Refuse(Center),
}

/// What is at an element's center, for a click that stands for its press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Center {
    /// The center is off the element's Agent Display.
    OffDisplay,
    /// No window is there that takes a click, or none could be read.
    NoWindow,
    /// Another window covers it: the click would land there.
    Covered,
    /// The element's own window, the one the agent asked for.
    Window,
}

impl Center {
    /// From the element's center, if it is on the display, the window
    /// there, by the window its panels belong to, and the element's own
    /// windows: the one the agent asked for and the one accessibility puts
    /// the element in, as a sheet of it.
    pub fn of(on_display: bool, at_center: Option<u32>, own: &[u32]) -> Self {
        match (on_display, at_center) {
            (false, _) => Self::OffDisplay,
            (true, None) => Self::NoWindow,
            (true, Some(w)) if own.contains(&w) => Self::Window,
            (true, Some(_)) => Self::Covered,
        }
    }
}

/// Whether a click bound to an element's own windows (`Center::of`) may go
/// to the window at its point: the topmost window there, by the window
/// that hosts it, as a panel another process draws in the element's
/// window is that window's. One rule for every step of such a click: the
/// check before it, the window the Input Queue keeps when it waits, the
/// check as it replays, and the press as it goes out.
pub fn bound_click_reaches(host_at_point: Option<u32>, own: &[u32]) -> bool {
    Center::of(true, host_at_point, own) == Center::Window
}

/// Whether a bound click's press may still go out after the waits before
/// it (another display's input, the focus, a real-input loan): the point,
/// hit-tested again, shows the window the press is aimed at, by its
/// `(target, host)` window IDs, and that host is one of the element's own
/// (`bound_click_reaches`). A window that came over the point meanwhile,
/// or one that moved away, gets nothing.
pub fn press_still_bound(aimed: (u32, u32), now: Option<(u32, u32)>, own: &[u32]) -> bool {
    now == Some(aimed) && bound_click_reaches(Some(aimed.1), own)
}

/// How a click checked as it goes out ended, from whether any press of it
/// went out (`delivered`), whether one was held back because the user's
/// window of the app took focus (`front_took`), and whether one was held
/// back because the element's window was no longer at the point
/// (`moved`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickEnd {
    /// Every press went out.
    Sent,
    /// Nothing went out and the user's window has focus: the whole click
    /// waits in the Input Queue.
    Wait,
    /// Some presses went out, as the first of a double click, then one was
    /// held back. Final: waiting and sending the whole click again would
    /// press more times than asked.
    Partial,
    /// Nothing went out: no window, or not the element's own, at the point.
    Nothing,
}

pub fn click_end(delivered: bool, front_took: bool, moved: bool) -> ClickEnd {
    match (delivered, front_took, moved) {
        (false, true, _) => ClickEnd::Wait,
        (false, false, _) => ClickEnd::Nothing,
        (true, true, _) | (true, _, true) => ClickEnd::Partial,
        (true, false, false) => ClickEnd::Sent,
    }
}

/// How `act_on_element`'s press goes in. `listed`: the element lists
/// `AXPress`. Dia answers `AXPress` with success on an element that lists
/// none and does nothing, 0 of 14 (#219), so an unlisted press is a click
/// at the element's center instead, which waits while a posted click
/// could take the user's focus (`Front::shared`). The click, now or from
/// the queue, goes only to the element's own window: never to one that
/// covers it, nor to no window. `user_window`: whether the app has a
/// window on the user's screens.
pub fn element_press(
    listed: bool,
    front: Front,
    user_window: bool,
    center: Center,
) -> ElementPress {
    if listed {
        ElementPress::Ax
    } else if center != Center::Window {
        ElementPress::Refuse(center)
    } else if front.shared(user_window) {
        ElementPress::WaitForFront
    } else {
        ElementPress::PostedClick
    }
}

/// Whether Tab stops at an element: one that is enabled and lets a client
/// set its focus. The page itself and the scroll area around it take
/// focus too, but Tab moves among what is in them. An element a page
/// keeps out of its tab order with tabindex="-1" still takes focus, so
/// this order is only close to a browser's.
pub fn tab_stop(role: &str, focus_settable: bool, enabled: bool) -> bool {
    focus_settable && enabled && !matches!(role, "AXWebArea" | "AXScrollArea")
}

/// Where Tab (`forward`) or shift+Tab goes among `count` stops in tree
/// order, from the stop at `from`, or from none. None past either end,
/// where a browser moves into its own controls.
pub fn next_stop(count: usize, from: Option<usize>, forward: bool) -> Option<usize> {
    match (from, forward) {
        _ if count == 0 => None,
        (None, true) => Some(0),
        (None, false) => Some(count - 1),
        (Some(i), true) => (i + 1 < count).then_some(i + 1),
        (Some(i), false) => i.checked_sub(1).filter(|&p| p < count),
    }
}

/// Whether an element is a web form as Chromium shows it: a group whose
/// subrole is `AXLandmarkForm` when the form has a name, else whose role
/// description is "form". Chromium translates role descriptions, so in
/// another language an unnamed form isn't recognised.
pub fn is_form(role: &str, subrole: &str, role_description: &str) -> bool {
    role == "AXGroup" && (subrole == "AXLandmarkForm" || role_description == "form")
}

/// Whether text can go into an element through accessibility: a field
/// that says what it holds and lets its value be set. A password field
/// says nothing, so what went in can't be read back.
pub fn takes_text(role: &str, value_known: bool, value_settable: bool) -> bool {
    TEXT_ROLES.contains(&role) && value_known && value_settable
}

/// `value` with `text` in place of the selection, a UTF-16 range as
/// accessibility gives it, or at the end when there is none, and the
/// caret after it, in UTF-16 units.
pub fn insert(value: &str, selection: Option<(usize, usize)>, text: &str) -> (String, usize) {
    let units: Vec<u16> = value.encode_utf16().collect();
    let (start, length) = selection.unwrap_or((units.len(), 0));
    let start = start.min(units.len());
    let end = start.saturating_add(length).min(units.len());
    let mut out: Vec<u16> = units[..start].to_vec();
    out.extend(text.encode_utf16());
    let caret = out.len();
    out.extend_from_slice(&units[end..]);
    (String::from_utf16_lossy(&out), caret)
}

/// `value` after a Backspace: the selection deleted, or the character
/// before the caret, and the caret after.
pub fn delete_backward(value: &str, selection: Option<(usize, usize)>) -> (String, usize) {
    let units: Vec<u16> = value.encode_utf16().collect();
    let (start, length) = selection.unwrap_or((units.len(), 0));
    let start = start.min(units.len());
    if length > 0 {
        return insert(value, Some((start, length)), "");
    }
    if start == 0 {
        return (value.to_string(), 0);
    }
    // A character outside the BMP is two units.
    let back = if start >= 2 && (0xDC00..0xE000).contains(&units[start - 1]) {
        2
    } else {
        1
    };
    insert(value, Some((start - back, back)), "")
}

/// The window of a shared app to hand key focus back to once the agent's
/// input is done: the app's focused window as the agent starts, when it is
/// the user's, not one on an Agent Display. Read before anything is sent,
/// since a posted click or the wake click makes the agent's window key.
pub fn user_window_to_remember(focused: Option<u32>, on_agent_display: bool) -> Option<u32> {
    focused.filter(|_| !on_agent_display)
}

/// Whether a focus record may go to a window of an app in the background
/// whose key window, as Accessibility names it, is `key`.
///
/// The record is `AppKit`'s "application activated" event. `AppKit` in the
/// app takes it for its app becoming active, posts that to the app, and
/// Electron apps report it as `did-become-active`, though `WindowServer`
/// keeps the user's app in front (#273). When another window of the app
/// is key, it moves nothing: a click or accessibility moves key status.
/// When the target is key already, keys reach it without the record, and
/// after the front app changed the wake click makes its page take clicks
/// again (electronfront and nativeclick, measured with and without it).
/// So it goes out only where the app `answered` and named no key window,
/// as for a new window. Never where the read failed, as when a busy app
/// let it time out: the app may have a key window of its own, and a
/// record on each of an agent's actions made it the active app over the
/// user's front window again and again (the 10-agent benchmark, Finder
/// under load). The worker reads again before the next input.
pub fn focus_record_needed(key: Option<u32>, answered: bool) -> bool {
    answered && key.is_none()
}

/// What to do with a remembered user window once the agent's input is
/// done, by the app's focused window now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandBack {
    /// The user's window still has focus: keep it for a later hand-back.
    Keep,
    /// The app didn't say: try again on the next hand-back.
    Retry,
    /// Another window of the user's has focus, as one they picked since.
    Leave,
    /// The agent's window took focus: give it back to the user's.
    Restore,
}

/// `agent_main`: the agent's window, on its Agent Display, says it is the
/// app's main window. Chromium apps such as Dia keep naming the user's
/// window as focused after a click made the agent's window key, so that
/// counts as the agent's window having focus.
pub fn hand_back(
    user: u32,
    focused: Option<u32>,
    focused_on_agent_display: bool,
    agent_main: bool,
) -> HandBack {
    match focused {
        Some(id) if id == user && agent_main => HandBack::Restore,
        Some(id) if id == user => HandBack::Keep,
        None => HandBack::Retry,
        Some(_) if focused_on_agent_display => HandBack::Restore,
        Some(_) => HandBack::Leave,
    }
}

/// Hand-back passes in a row that may fail to make the user's window
/// main again, before it is let go.
pub const HAND_BACK_TRIES: u8 = 3;

/// How long after a failed hand-back the next pass runs, in milliseconds,
/// when no other input asks for one sooner.
pub const HAND_BACK_RETRY_MS: u64 = 300;

/// What becomes of a remembered user window after a hand-back pass:
/// `None` to forget it, or its count of failed passes to keep it with.
/// More than 0 asks for another pass after `HAND_BACK_RETRY_MS`.
///
/// `step` is `hand_back` read just now, so a pass after a failure checks
/// the app's focus again first: a window the user picked meanwhile is
/// left alone. `written`, read for `HandBack::Restore` only: whether
/// making the user's window main through accessibility succeeded. A busy
/// app can time out on that write, and the agent's window would then stay
/// key until the user switches back to the app (#273).
pub fn after_hand_back(step: HandBack, written: bool, failures: u8) -> Option<u8> {
    let failed = || Some(failures + 1).filter(|&f| f < HAND_BACK_TRIES);
    match step {
        HandBack::Leave => None,
        // The user's window has focus again: nothing to retry.
        HandBack::Keep => Some(0),
        // The app didn't say. Before any failure, wait for the next
        // hand-back as always; after one, this pass counts.
        HandBack::Retry if failures == 0 => Some(0),
        HandBack::Retry => failed(),
        HandBack::Restore if written => None,
        HandBack::Restore => failed(),
    }
}

#[cfg(test)]
mod tests;
