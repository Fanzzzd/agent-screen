use super::actions::{actions, element_at};
use super::ffi::{
    FACE_NAMES, FACE_NAMES_ARRAY, application, ask_for_web_tree, attribute, children_from_slot,
    element_attribute, elements, elements_attribute, face_from, multiple_values,
    multiple_values_checked, multiple_values_result, string_attribute, string_from_slot, text_from,
    try_element_attribute, try_elements_attribute,
};
use super::window::{frame, frame_from, window_element};
use super::{Element, belongs, window_or_sheet};
use crate::model::{Rect, WindowTarget};
use crate::numbers::Face;
use agent_screen_model::tree::name::Entry;
use agent_screen_model::tree::{Completeness, TruncationReasons};
use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{CFBoolean, CFNumber, CFRetained, CFString, CFType};
use std::fmt::Write as _;
use std::ptr::NonNull;

/// Each element of the first web area of `target`'s window, breadth
/// first, at most `limit`: its role, its label and the actions it lists.
pub(crate) fn web_actions(
    target: WindowTarget,
    limit: usize,
) -> Vec<(String, String, Vec<String>)> {
    let Some(area) = window_element(target).and_then(|w| web_area(&w)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut queue = std::collections::VecDeque::from([area]);
    while let Some(element) = queue.pop_front() {
        if out.len() >= limit {
            break;
        }
        let role = string_attribute(&element, "AXRole").unwrap_or_default();
        let label = ["AXTitle", "AXDescription", "AXValue"]
            .iter()
            .filter_map(|a| string_attribute(&element, a))
            .find(|t| !t.trim().is_empty())
            .unwrap_or_default();
        out.push((role, label, actions(&element)));
        queue.extend(elements_attribute(&element, "AXChildren"));
    }
    out
}

/// The address of the page in `target`'s window: its first web area's
/// AXURL, which Chromium and `WebKit` give as a URL. None where the window
/// shows no page or the app doesn't say.
pub(crate) fn web_url(target: WindowTarget) -> Option<String> {
    let window = window_element(target)?;
    let area = web_area(&window)?;
    let value = attribute(&area, "AXURL")?;
    if let Some(url) = value.downcast_ref::<objc2_core_foundation::CFURL>() {
        return Some(url.string().to_string());
    }
    value.downcast_ref::<CFString>().map(ToString::to_string)
}

/// The window's first web area, breadth first.
pub(crate) fn web_area(window: &AXUIElement) -> Option<Element> {
    // SAFETY: `window` is a live reference, so the pointer is non-null and valid; `retain` takes its own reference.
    let window = unsafe { CFRetained::retain(NonNull::from(window)) };
    let mut queue = std::collections::VecDeque::from([(window, 0)]);
    let mut visited = 0;
    while let Some((element, depth)) = queue.pop_front() {
        visited += 1;
        if visited > 3000 {
            return None;
        }
        if string_attribute(&element, "AXRole").as_deref() == Some("AXWebArea") {
            return Some(element);
        }
        if depth < 40 {
            queue.extend(
                elements_attribute(&element, "AXChildren")
                    .into_iter()
                    .map(|c| (c, depth + 1)),
            );
        }
    }
    None
}

/// The frame of the web page at a global point of a window: the outermost
/// web area there, whose frame is the page's viewport, an iframe's own web
/// area inside it left aside. None where the point is on anything else,
/// such as a toolbar, a native control or a title bar, and where the app
/// publishes no page tree at all. Chromium and `WebKit` both report web
/// content as `AXWebArea`.
pub(crate) fn web_area_at(target: WindowTarget, at: (f64, f64)) -> Option<Rect> {
    let window = window_element(target)?;
    ask_for_web_tree(target.pid, &window);
    let mut element = element_at(target.pid, at)?;
    let mut outermost = None;
    for _ in 0..200 {
        match string_attribute(&element, "AXRole").as_deref() {
            Some("AXWebArea") => outermost = Some(element.clone()),
            Some("AXWindow" | "AXSheet" | "AXApplication") => break,
            _ => {}
        }
        match element_attribute(&element, "AXParent") {
            Some(parent) => element = parent,
            None => break,
        }
    }
    let outermost = outermost?;
    frame(&outermost)
}

/// A browser window's page, by its first web area's `AXLoaded`, as Chromium
/// and `WebKit` browsers publish it.
#[derive(Debug, PartialEq)]
pub(crate) enum Page {
    Loading,
    Loaded,
    /// A web page that doesn't say.
    Unknown,
    /// No web page in the window, or none yet: Chromium builds a new
    /// window's page tree a moment after it opens.
    Blank,
    /// Accessibility doesn't list the window yet, as just after it opened.
    NoWindow,
}

pub(crate) fn page(target: WindowTarget) -> Page {
    let Some(window) = window_element(target) else {
        return Page::NoWindow;
    };
    ask_for_web_tree(target.pid, &window);
    let Some(area) = web_area(&window) else {
        return Page::Blank;
    };
    // Chromium answers a number, WebKit a boolean.
    let loaded = attribute(&area, "AXLoaded").and_then(|v| {
        v.downcast_ref::<CFBoolean>()
            .map(CFBoolean::as_bool)
            .or_else(|| v.downcast_ref::<CFNumber>()?.as_i64().map(|n| n != 0))
    });
    match loaded {
        Some(true) => Page::Loaded,
        Some(false) => Page::Loading,
        None => Page::Unknown,
    }
}

/// A window as an agent that works per window sees it: numbered elements it
/// can act on. Coordinates are points from the window's top-left corner.
pub(crate) struct Snapshot {
    pub tree: String,
    pub elements: Vec<Element>,
    /// Each element's face and global frame.
    pub faces: Vec<(Face, Option<Rect>)>,
    /// Each element's depth in the tree, and its text where it has no label:
    /// an error where the app didn't answer for it.
    pub texts: Vec<(usize, Result<Option<String>, AXError>)>,
    /// The window's title as the walk began.
    pub title: Option<String>,
    pub completeness: Completeness,
    pub depth_limited: bool,
}
// See Sendable.
// SAFETY: `Snapshot` holds plain data and AX elements, which are thread-safe CF objects the AX API accepts calls on from any thread (see `Sendable`).
unsafe impl Send for Snapshot {}

impl Snapshot {
    /// What the agent sees in this tree, for [`crate::numbers::Numbers::saw`]:
    /// `numbers[i]` is the number the tree gives element `i`.
    pub(crate) fn shown(&self, numbers: &[usize]) -> Vec<(usize, Face, Option<Rect>)> {
        numbers
            .iter()
            .zip(&self.faces)
            .map(|(n, (face, frame))| (*n, face.clone(), *frame))
            .collect()
    }

    /// The elements as a name is looked up among them. None when the app
    /// didn't answer for one of their names, which could be the same one.
    pub(crate) fn entries(&self) -> Option<Vec<Entry<'_>>> {
        self.faces
            .iter()
            .zip(&self.texts)
            .map(|((face, _), (depth, text))| {
                let text = text.as_ref().ok()?;
                Some(Entry {
                    role: &face.role,
                    words: face.label.as_deref().or(text.as_deref()),
                    depth: *depth,
                })
            })
            .collect()
    }
}

/// The window's elements, positioned by their centers in display points
/// from `origin`, the display's top-left corner: the space the computer
/// tool clicks in.
/// `origin` is the display's top-left corner; `scale` turns its points
/// into screenshot pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum SnapshotError {
    #[error("window unavailable to Accessibility")]
    WindowUnavailable,
    #[error("requested root element unavailable")]
    RootUnavailable,
}

pub(crate) fn snapshot(
    target: WindowTarget,
    origin: (f64, f64),
    scale: f64,
    root: Option<Element>,
    max_depth: Option<usize>,
) -> Result<Snapshot, SnapshotError> {
    let window = window_or_sheet(target).ok_or(SnapshotError::WindowUnavailable)?;
    if let Some(root) = &root {
        belongs(root, target, false).as_root()?;
    }
    Ok(walked(target, window, origin, scale, root, max_depth))
}

/// As [`snapshot`], in the target's `window`, but takes any `root`: also one
/// in a menu, which has no window.
fn walked(
    target: WindowTarget,
    window: Element,
    origin: (f64, f64),
    scale: f64,
    root: Option<Element>,
    max_depth: Option<usize>,
) -> Snapshot {
    ask_for_web_tree(target.pid, &window);
    let title = string_attribute(&window, "AXTitle");
    let mut walker = TreeWalker {
        origin,
        scale,
        lines: Vec::new(),
        elements: Vec::new(),
        faces: Vec::new(),
        texts: Vec::new(),
        partial_read: false,
    };
    let scoped = root.is_some();
    let read =
        agent_screen_model::tree::walk(root.unwrap_or(window), max_depth, |element, depth| {
            walker.read(element, depth)
        });
    // One line per named element so far: mark each cut branch under its
    // element, from the last so earlier places stay put.
    for cut in read.cuts.iter().rev() {
        walker
            .lines
            .insert(cut.after + 1, agent_screen_model::tree::cut_line(cut));
    }
    // The menu bar the agent's display shows belongs to the user's front
    // app, so list this app's menu titles here; pressing one lists its items.
    let titles = if scoped {
        Vec::new()
    } else {
        match try_element_attribute(&application(target.pid), "AXMenuBar") {
            Ok(Some(bar)) => match try_elements_attribute(&bar, "AXChildren") {
                Ok(children) => children,
                Err(AXError::AttributeUnsupported) => Vec::new(),
                Err(_) => {
                    walker.partial_read = true;
                    Vec::new()
                }
            },
            Ok(None) => Vec::new(),
            Err(_) => {
                walker.partial_read = true;
                Vec::new()
            }
        }
    };
    // The first title is the Apple menu.
    let mut menu_header = false;
    for item in titles.into_iter().skip(1) {
        let Ok(values) = multiple_values_result(&item, &FACE_NAMES, &FACE_NAMES_ARRAY) else {
            walker.partial_read = true;
            continue;
        };
        let title = match string_from_slot(&values[2]) {
            Ok(Some(t)) if !t.is_empty() => t,
            Ok(_) => continue,
            Err(_) => {
                walker.partial_read = true;
                continue;
            }
        };
        let face = match face_from([&values[0], &values[1], &values[2], &values[3]]) {
            Ok(face) if face.role != Face::UNKNOWN => face,
            _ => {
                walker.partial_read = true;
                continue;
            }
        };
        if !menu_header {
            walker
                .lines
                .push("Menu bar (press a title to list its items):".into());
            menu_header = true;
        }
        walker.lines.push(format!(
            "[{}] menubaritem \"{title}\"",
            walker.elements.len()
        ));
        walker.elements.push(item);
        walker.faces.push((face, None));
        walker.texts.push((0, Ok(None)));
    }
    let mut truncation = read.truncation;
    if walker.partial_read {
        truncation |= TruncationReasons::PARTIAL_READ;
    }
    Snapshot {
        tree: walker.lines.join("\n"),
        elements: walker.elements,
        faces: walker.faces,
        texts: walker.texts,
        title,
        completeness: Completeness::from_reasons(truncation),
        depth_limited: read.depth_limited,
    }
}

/// Whether a page no longer shows an element its app still answers for.
/// `WebKit` keeps answering for what a modal dialog made inert, and takes a
/// press there that no pointer could make. Read from the page's own tree, so
/// false wherever that tree can't be read whole.
pub(crate) fn left_page(element: &AXUIElement, target: WindowTarget) -> bool {
    // Only what a page made has one, if an empty one.
    if attribute(element, "AXDOMIdentifier").is_none() {
        return false;
    }
    let listed = |by: &[Element]| by.iter().any(|e| &**e == element);
    if element_attribute(element, "AXParent")
        .is_none_or(|parent| listed(&elements_attribute(&parent, "AXChildren")))
    {
        return false;
    }
    snapshot(target, (0.0, 0.0), 1.0, None, None)
        .is_ok_and(|now| now.completeness.is_complete() && !listed(&now.elements))
}

/// Whether the element, or for a row something it holds, has the whole name
/// `name` now. Says nothing of where it is, which [`belongs`] tells.
pub(crate) fn says(element: &Element, target: WindowTarget, name: &str) -> bool {
    let row = string_attribute(element, "AXRole").as_deref() == Some("AXRow");
    let depth = (!row).then_some(0);
    let Some(window) = window_or_sheet(target) else {
        return false;
    };
    let now = walked(
        target,
        window,
        (0.0, 0.0),
        1.0,
        Some(element.clone()),
        depth,
    );
    now.completeness.is_complete()
        && now
            .entries()
            .is_some_and(|entries| agent_screen_model::tree::name::says(&entries, name))
}

/// Whether an element is in a web page: it has an `AXWebArea` above it,
/// below its window. None when that can't be told, as when a role or
/// parent read fails or times out before the window: callers that act on
/// a "no" must treat None as "maybe".
pub(crate) fn in_web_area(element: &AXUIElement) -> Option<bool> {
    let mut above = element_attribute(element, "AXParent")?;
    for _ in 0..200 {
        match string_attribute(&above, "AXRole")?.as_str() {
            "AXWebArea" => return Some(true),
            "AXWindow" | "AXSheet" | "AXApplication" => return Some(false),
            _ => {}
        }
        above = element_attribute(&above, "AXParent")?;
    }
    None
}

/// Depth-first walk that numbers every element worth naming. Unlabelled
/// containers are skipped but their children are kept, which keeps the tree
/// short without losing anything an agent could act on.
struct TreeWalker {
    origin: (f64, f64),
    scale: f64,
    lines: Vec<String>,
    elements: Vec<Element>,
    faces: Vec<(Face, Option<Rect>)>,
    texts: Vec<(usize, Result<Option<String>, AXError>)>,
    partial_read: bool,
}

const CONTAINERS: [&str; 7] = [
    "AXGroup",
    "AXSplitGroup",
    "AXScrollArea",
    "AXLayoutArea",
    Face::UNKNOWN,
    "AXSplitter",
    "AXLayoutItem",
];

impl TreeWalker {
    fn read(
        &mut self,
        element: &AXUIElement,
        depth: usize,
    ) -> Option<agent_screen_model::tree::Branch<Element>> {
        let Ok(values) = multiple_values_checked(element) else {
            self.partial_read = true;
            return None;
        };
        self.number(element, depth, &values)
    }

    /// `values` are the element's `NAMES` slots.
    fn number(
        &mut self,
        element: &AXUIElement,
        depth: usize,
        values: &[CFRetained<CFType>],
    ) -> Option<agent_screen_model::tree::Branch<Element>> {
        let string = |i: usize| {
            let text = values[i].downcast_ref::<CFString>()?.to_string();
            // Apps wrap numbers and names in invisible direction marks.
            let text: String = text.chars().filter(|c| !is_direction_mark(*c)).collect();
            agent_screen_model::tree::preview(&text)
        };
        let boolean = |i: usize| {
            values[i]
                .downcast_ref::<CFBoolean>()
                .map(CFBoolean::as_bool)
        };
        let role = string(0).unwrap_or_else(|| Face::UNKNOWN.into());
        // A ruler's tick marks: dozens of elements nobody acts on.
        if role == "AXRulerMarker" {
            return None;
        }
        let label = string(2).or_else(|| string(3));
        let value = values[4]
            .downcast_ref::<CFNumber>()
            .and_then(CFNumber::as_f64)
            .map(|n| {
                if n.fract() == 0.0 {
                    format!("{}", crate::num::round_i64(n))
                } else {
                    format!("{n}")
                }
            })
            .or_else(|| boolean(4).map(|b| if b { "1".into() } else { "0".into() }))
            .or_else(|| string(4));
        let children = children_from_slot(&values[9]).unwrap_or_else(|_| {
            self.partial_read = true;
            Vec::new()
        });

        let face = face_from([&values[0], &values[1], &values[2], &values[3]]);
        self.partial_read |= face.is_err();
        let face = face
            .ok()
            .filter(|_| !CONTAINERS.contains(&role.as_str()) || label.is_some());
        let named = face.is_some();
        if let Some(face) = face {
            let mut line = format!("[{}] {}", self.elements.len(), short(&role));
            if let Some(subrole) = string(1) {
                write!(line, "({})", short(&subrole)).expect("writing to a String cannot fail");
            }
            if let Some(label) = &label {
                write!(line, " \"{label}\"").expect("writing to a String cannot fail");
            }
            if let Some(value) = &value
                && Some(value) != label.as_ref()
            {
                write!(line, " value=\"{value}\"").expect("writing to a String cannot fail");
            }
            // Its tooltip, which no hover in the background opens.
            if label.is_none()
                && value.is_none()
                && let Some(help) = string(10)
            {
                write!(line, " help=\"{help}\"").expect("writing to a String cannot fail");
            }
            if boolean(5) == Some(false) {
                line += " disabled";
            }
            if boolean(6) == Some(true) {
                line += " focused";
            }
            let frame =
                frame_from(&values[7], &values[8]).filter(|f| f.width > 0.0 && f.height > 0.0);
            if let Some(f) = frame {
                let scale = self.scale;
                let x = crate::num::round_i64((f.x - self.origin.0 + f.width / 2.0) * scale);
                let y = crate::num::round_i64((f.y - self.origin.1 + f.height / 2.0) * scale);
                let (width, height) = (
                    crate::num::round_i64(f.width * scale),
                    crate::num::round_i64(f.height * scale),
                );
                write!(line, " at ({x},{y}) {width}×{height}")
                    .expect("writing to a String cannot fail");
            }
            self.lines.push(format!("{}{line}", "  ".repeat(depth)));
            self.elements
                // SAFETY: `element` is a live reference, so the pointer is non-null and valid; `retain` takes its own reference.
                .push(unsafe { CFRetained::retain(NonNull::from(element)) });
            let text = if face.label.is_none() {
                text_from(&values[4])
            } else {
                Ok(None)
            };
            self.texts.push((depth, text));
            self.faces.push((face, frame));
        }
        Some(agent_screen_model::tree::Branch { named, children })
    }
}

/// Left-to-right and right-to-left marks, embeddings and isolates.
fn is_direction_mark(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn short(name: &str) -> String {
    name.strip_prefix("AX").unwrap_or(name).to_lowercase()
}

/// A digest of what a page shows: each element's role, subrole, title,
/// description, value, enabled state and number of children, in tree
/// order, as far as `limit` elements go. Focus and frames are left out:
/// a press focuses what it presses, and a frame moves when the page
/// scrolls. The digest, and whether elements were left out past `limit`.
pub(crate) fn page_digest(root: &AXUIElement, limit: usize) -> (u64, bool) {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    // SAFETY: `root` is a live reference, so the pointer is non-null and valid; `retain` takes its own reference.
    let mut stack = vec![unsafe { CFRetained::retain(NonNull::from(root)) }];
    let mut visits = 0;
    while let Some(element) = stack.pop() {
        if visits >= limit {
            return (hasher.finish(), true);
        }
        visits += 1;
        let Some(values) = multiple_values(&element) else {
            0u8.hash(&mut hasher);
            continue;
        };
        for i in [0, 1, 2, 3, 4, 5] {
            let v = &values[i];
            if let Some(s) = v.downcast_ref::<CFString>() {
                s.to_string().hash(&mut hasher);
            } else if let Some(n) = v.downcast_ref::<CFNumber>().and_then(CFNumber::as_f64) {
                n.to_bits().hash(&mut hasher);
            } else if let Some(b) = v.downcast_ref::<CFBoolean>() {
                b.as_bool().hash(&mut hasher);
            } else {
                i.hash(&mut hasher);
            }
        }
        let children = elements(&values[9]);
        children.len().hash(&mut hasher);
        stack.extend(children.into_iter().rev());
    }
    (hasher.finish(), false)
}

#[cfg(test)]
mod tests {
    use super::super::ffi::{error_slot, text_slot};
    use super::*;
    use crate::numbers::{Live, Numbers, Stale};

    /// What one read gives of an element with these role, subrole, title and
    /// description.
    fn read(face: [&CFRetained<CFType>; 4]) -> Snapshot {
        let mut values: Vec<_> = face.into_iter().cloned().collect();
        values.resize_with(11, || error_slot(AXError::NoValue));
        read_all(&values)
    }

    fn read_all(values: &[CFRetained<CFType>]) -> Snapshot {
        let mut walker = TreeWalker {
            origin: (0.0, 0.0),
            scale: 1.0,
            lines: Vec::new(),
            elements: Vec::new(),
            faces: Vec::new(),
            texts: Vec::new(),
            partial_read: false,
        };
        let element = application(std::process::id().cast_signed());
        walker.number(&element, 0, values);
        Snapshot {
            tree: walker.lines.join("\n"),
            elements: walker.elements,
            faces: walker.faces,
            texts: walker.texts,
            title: Some("Untitled".into()),
            completeness: Completeness::from_reasons(if walker.partial_read {
                TruncationReasons::PARTIAL_READ
            } else {
                TruncationReasons::empty()
            }),
            depth_limited: false,
        }
    }

    /// The numbers after the agent got `snapshot`, as `get_window_state` and
    /// `wait_for_change` hand it out, and how many it lists.
    fn hand_out(mut snapshot: Snapshot) -> (Numbers<Element>, usize) {
        let mut numbers = Numbers::default();
        let epoch = numbers.epoch();
        let complete = snapshot.completeness.is_complete();
        let given = numbers.refresh(std::mem::take(&mut snapshot.elements), complete);
        numbers.saw(&snapshot.shown(&given), snapshot.title.as_deref(), epoch);
        (numbers, given.len())
    }

    #[test]
    fn a_text_area_whose_description_always_fails_takes_actions() {
        let role = text_slot("AXTextArea");
        let absent = error_slot(AXError::NoValue);
        let failed = error_slot(AXError::Failure);
        let snapshot = read([&role, &absent, &absent, &failed]);
        assert_eq!(snapshot.tree, "[0] textarea");
        assert!(snapshot.completeness.is_complete());
        let (numbers, listed) = hand_out(snapshot);
        assert_eq!(listed, 1);
        let now = |label| Live {
            face: Face::new("AXTextArea", None, None, label),
            title: Some("Untitled".into()),
        };
        let stamp = numbers.stamp(0).expect("a listed number has a stamp");
        assert_eq!(stamp.check(&now(None)), Ok(()));
        assert_eq!(stamp.check(&now(Some("Message Bob"))), Err(Stale::Face));
    }

    #[test]
    fn a_button_whose_subrole_always_fails_takes_actions() {
        let role = text_slot("AXButton");
        let title = text_slot("Mode");
        let absent = error_slot(AXError::NoValue);
        let failed = error_slot(AXError::Failure);
        let snapshot = read([&role, &failed, &title, &absent]);
        assert_eq!(snapshot.tree, "[0] button \"Mode\"");
        assert!(snapshot.completeness.is_complete());
        let (numbers, listed) = hand_out(snapshot);
        assert_eq!(listed, 1);
        assert!(numbers.stamp(0).is_some());
    }

    #[test]
    fn a_tooltip_shows_where_nothing_else_names_the_element() {
        let absent = error_slot(AXError::NoValue);
        let line = |title: &CFRetained<CFType>, value: &CFRetained<CFType>| {
            let mut values = vec![text_slot("AXButton")];
            values.resize_with(11, || absent.clone());
            values[2] = title.clone();
            values[4] = value.clone();
            values[10] = text_slot("Archive this conversation");
            read_all(&values).tree
        };
        assert_eq!(
            line(&absent, &absent),
            "[0] button help=\"Archive this conversation\""
        );
        assert_eq!(
            line(&text_slot("Archive"), &absent),
            "[0] button \"Archive\""
        );
        assert_eq!(line(&absent, &text_slot("1")), "[0] button value=\"1\"");
    }

    #[test]
    fn a_labelled_element_without_a_role_takes_actions() {
        let title = text_slot("Mode");
        let absent = error_slot(AXError::NoValue);
        let snapshot = read([&absent, &absent, &title, &absent]);
        assert_eq!(snapshot.tree, "[0] unknown \"Mode\"");
        let (numbers, listed) = hand_out(snapshot);
        assert_eq!(listed, 1);
        let stamp = numbers.stamp(0).expect("a listed number has a stamp");
        assert_eq!(stamp.face().role, "AXUnknown");
    }

    #[test]
    fn an_unlabelled_text_the_app_did_not_answer_for_leaves_names_unknown() {
        let absent = error_slot(AXError::NoValue);
        let text = |value: CFRetained<CFType>| {
            let mut values = vec![text_slot("AXStaticText")];
            values.resize_with(11, || absent.clone());
            values[4] = value;
            read_all(&values)
        };
        let lunch = text(text_slot("Lunch"));
        assert_eq!(lunch.entries().expect("read")[0].words, Some("Lunch"));
        for why in [AXError::NoValue, AXError::Failure] {
            let none = text(error_slot(why));
            assert_eq!(none.entries().expect("read")[0].words, None);
        }
        for why in [AXError::CannotComplete, AXError::InvalidUIElement] {
            assert!(text(error_slot(why)).entries().is_none());
        }
        let mut values = vec![text_slot("AXStaticText")];
        values.resize_with(11, || absent.clone());
        values[2] = text_slot("\u{200B}");
        values[4] = text_slot("Lunch");
        let invisible = read_all(&values);
        assert_eq!(invisible.entries().expect("read")[0].words, Some("Lunch"));
    }

    #[test]
    fn an_element_the_app_did_not_answer_for_gets_no_number() {
        let role = text_slot("AXButton");
        let title = text_slot("Mode");
        let absent = error_slot(AXError::NoValue);
        for why in [AXError::CannotComplete, AXError::InvalidUIElement] {
            let unread = error_slot(why);
            for face in [
                [&role, &unread, &title, &absent],
                [&role, &absent, &title, &unread],
                [&unread, &absent, &title, &absent],
            ] {
                let snapshot = read(face);
                assert!(snapshot.completeness.is_truncated());
                assert_eq!(snapshot.tree, "");
                assert_eq!(hand_out(snapshot).1, 0);
            }
        }
    }
}
