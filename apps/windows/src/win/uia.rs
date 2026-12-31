//! Windows UI Automation (`IUIAutomation`) accessibility tree reader and
//! background semantic action executor.
//!
//! Tree traversal, depth cuts, and text previews delegate directly to
//! `agent_screen_model::tree`. Element indices stay bound to each element's
//! UIA runtime ID across snapshots so stale indices fail closed instead of
//! acting on an unrelated control.

use crate::win::background::{Began, Step};
use crate::win::ccd::ScreenRect;
use agent_screen_model::tree::{
    Branch, Completeness, Scope, TruncationReasons, cut_line, preview, walk,
};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::Duration;
use thiserror::Error;

/// Stable Windows UIA runtime identifier (`GetRuntimeId`).
pub type UiaRuntimeId = Vec<i32>;

/// Supported semantic UIA patterns reported on an element.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent UIA control-pattern flags"
)]
pub struct UiaPatterns {
    pub invoke: bool,
    pub toggle: bool,
    pub selection_item: bool,
    pub expand_collapse: bool,
    pub value: bool,
    pub value_read_only: bool,
    pub scroll_item: bool,
    pub range_value: bool,
    pub text: bool,
}

/// One node read from a Windows UIA tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiaNode {
    pub runtime_id: UiaRuntimeId,
    pub control_type: i32,
    pub name: String,
    pub value: Option<String>,
    pub bounds: Option<ScreenRect>,
    pub enabled: bool,
    pub focused: bool,
    pub is_password: bool,
    pub selected: Option<bool>,
    pub patterns: UiaPatterns,
    pub children: Vec<Self>,
}

/// Flattened numbered element entry stored in a window's snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiaElementEntry {
    pub index: usize,
    pub runtime_id: UiaRuntimeId,
    pub role: String,
    pub name: String,
    pub bounds: Option<ScreenRect>,
    pub is_password: bool,
    pub patterns: UiaPatterns,
}

/// A live UIA tree read paired with any truncation hit during COM traversal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiaTreeRead {
    pub root: UiaNode,
    pub truncation: TruncationReasons,
}

impl UiaTreeRead {
    pub const fn complete(root: UiaNode) -> Self {
        Self {
            root,
            truncation: TruncationReasons::empty(),
        }
    }
}

/// Rendered window accessibility snapshot returned by UIA.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiaSnapshot {
    pub tree: String,
    pub elements: Vec<UiaElementEntry>,
    pub completeness: Completeness,
    pub depth_limited: bool,
}

/// Whether an element of the control type shows its children only inside its
/// bounds: List, Tree, `DataGrid`, Document and Table.
#[cfg(windows)]
pub(crate) const fn hides_overflow(control_type: i32) -> bool {
    matches!(control_type, 50008 | 50023 | 50028 | 50030 | 50036)
}

/// Semantic element action mirroring `act_on_element` actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiaAction {
    Press,
    ShowMenu,
    Focus,
    SetValue(String),
    InsertText(String),
    ReadText,
    ScrollIntoView,
    Increment,
    Decrement,
    /// Where the element is now, without touching it.
    Locate,
}

impl UiaAction {
    /// Parse an `act_on_element` action string into a semantic [`UiaAction`], or
    /// `None` for pointer actions (`click`, `double_click`, `right_click`) routed
    /// through the coordinate input router.
    pub fn parse(action: &str, value: Option<String>) -> Result<Option<Self>, UiaError> {
        match action {
            "press" => Ok(Some(Self::Press)),
            "show_menu" => Ok(Some(Self::ShowMenu)),
            "focus" => Ok(Some(Self::Focus)),
            "set_value" => Ok(Some(Self::SetValue(text_for(action, value)?))),
            "insert_text" => Ok(Some(Self::InsertText(text_for(action, value)?))),
            "read_text" => Ok(Some(Self::ReadText)),
            "locate" => Ok(Some(Self::Locate)),
            "scroll_into_view" => Ok(Some(Self::ScrollIntoView)),
            "increment" => Ok(Some(Self::Increment)),
            "decrement" => Ok(Some(Self::Decrement)),
            "click" | "double_click" | "right_click" => Ok(None),
            other => Err(UiaError::InvalidArgument(format!(
                "unsupported element action: {other}"
            ))),
        }
    }
}

/// The text of `action`. Windows ends the text of a control at a NUL character, so what comes
/// after one would be lost, along with what the text replaces.
fn text_for(action: &str, value: Option<String>) -> Result<String, UiaError> {
    let text = value
        .ok_or_else(|| UiaError::InvalidArgument(format!("{action} requires a value string")))?;
    if text.contains('\0') {
        return Err(UiaError::InvalidArgument(format!(
            "{action} takes no NUL characters"
        )));
    }
    Ok(text)
}

/// Outcome of executing a UIA semantic action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiaActionOutcome {
    Done,
    /// The app was asked and has not finished yet.
    Pending,
    ReadText {
        text: Option<String>,
        selected: Option<String>,
    },
    /// Its bounds, and those of every list or scroll pane around it.
    Located {
        bounds: Option<ScreenRect>,
        around: Vec<ScreenRect>,
    },
}

/// Asked before each step of an action, with the control type and name the element has by then.
/// It gets `None` for [`Step::Write`] and [`Step::LetGo`], where the app must not be asked.
/// Nothing more happens once it refuses.
pub type Start<'a> = &'a dyn Fn(Step, Option<(i32, &str)>) -> Result<(), UiaError>;

/// How long an action on an element may go on. It changes nothing after that.
pub const ACTION_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Error)]
pub enum UiaError {
    #[error("UI Automation is only available on Windows")]
    UnsupportedPlatform,
    #[error("window {0} is unavailable to UI Automation")]
    WindowUnavailable(u64),
    #[error("requested root element no longer belongs to this window")]
    RootUnavailable,
    #[error("element [{0}] is no longer present in this window")]
    ElementStale(usize),
    #[error("invalid UIA argument: {0}")]
    InvalidArgument(String),
    #[error("element does not support action: {0}")]
    UnsupportedAction(String),
    #[error("cannot read or modify password field while restrictions are active")]
    PasswordProtected,
    #[error("the window did not answer UI Automation in time")]
    Unresponsive,
    #[error("UI Automation error: {0}")]
    Platform(String),
}

/// Map a Windows `UIA_*ControlTypeId` (`50000..=50040`) to a concise Agent Screen role.
pub fn control_type_role(control_type: i32) -> &'static str {
    match control_type {
        50000 => "button",
        50001 => "calendar",
        50002 => "checkbox",
        50003 => "combobox",
        50004 => "textfield",
        50005 => "link",
        50006 => "image",
        50007 => "listitem",
        50008 => "list",
        50009 => "menu",
        50010 => "menubar",
        50011 => "menuitem",
        50012 => "progressbar",
        50013 => "radiobutton",
        50014 => "scrollbar",
        50015 => "slider",
        50016 => "spinner",
        50017 => "statusbar",
        50018 => "tab",
        50019 => "tabitem",
        50020 => "text",
        50021 => "toolbar",
        50022 => "tooltip",
        50023 => "tree",
        50024 => "treeitem",
        50025 => "custom",
        50026 => "group",
        50027 => "thumb",
        50028 => "datagrid",
        50029 => "dataitem",
        50030 => "document",
        50031 => "splitbutton",
        50032 => "window",
        50033 => "pane",
        50034 => "header",
        50035 => "headeritem",
        50036 => "table",
        50037 => "titlebar",
        50038 => "separator",
        50039 => "semanticzoom",
        50040 => "appbar",
        _ => "element",
    }
}

/// Stable per-window mapping between element numbers and UIA runtime IDs.
///
/// Once an element receives number `N`, subsequent snapshots keep `N` for the
/// same `runtime_id`. When an element disappears in a complete read, its number
/// is retired rather than reassigned to another control.
#[derive(Default)]
pub struct ElementNumbers {
    pub(crate) ids: agent_screen_model::numbers::Numbers<UiaRuntimeId>,
    by_index: HashMap<usize, UiaElementEntry>,
}

impl ElementNumbers {
    /// Numbers of a window on the display `traffic` goes to.
    pub(crate) fn on(traffic: &agent_screen_model::numbers::Traffic) -> Self {
        Self {
            ids: agent_screen_model::numbers::Numbers::on(traffic),
            by_index: HashMap::new(),
        }
    }

    pub fn get(&self, index: usize) -> Option<&UiaElementEntry> {
        self.by_index.get(&index)
    }

    pub fn retire(&mut self) {
        self.ids.left();
        self.by_index.clear();
    }

    pub fn assign(&mut self, entries: &mut [UiaElementEntry], complete: bool) {
        let ids = entries.iter().map(|e| e.runtime_id.clone()).collect();
        if complete {
            self.by_index.clear();
        }
        for (entry, index) in entries.iter_mut().zip(self.ids.refresh(ids, complete)) {
            entry.index = index;
            self.by_index.insert(index, entry.clone());
        }
    }
}

pub(crate) fn face(role: &str, name: &str) -> agent_screen_model::numbers::Face {
    let role = if role == "text" { "statictext" } else { role };
    agent_screen_model::numbers::Face::from_tree_role(role, Some(name))
}

fn is_named_node(node: &UiaNode) -> bool {
    if node.runtime_id.is_empty() {
        return false;
    }
    let role = control_type_role(node.control_type);
    let interactive = node.patterns.invoke
        || node.patterns.toggle
        || node.patterns.selection_item
        || node.patterns.value
        || node.patterns.range_value
        || node.patterns.expand_collapse
        || matches!(
            role,
            "button"
                | "textfield"
                | "checkbox"
                | "radiobutton"
                | "combobox"
                | "link"
                | "menuitem"
                | "tabitem"
                | "listitem"
                | "treeitem"
                | "slider"
                | "window"
        );
    interactive
        || !node.name.trim().is_empty()
        || node.value.as_deref().is_some_and(|v| !v.trim().is_empty())
}

/// Find a node matching `target_id` inside `root` (depth-first, bounded).
pub fn find_node_by_runtime_id<'a>(root: &'a UiaNode, target_id: &[i32]) -> Option<&'a UiaNode> {
    if target_id.is_empty() {
        return None;
    }
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(node) = stack.pop() {
        if visited >= agent_screen_model::tree::MAX_VISITS {
            break;
        }
        visited += 1;
        if node.runtime_id == target_id {
            return Some(node);
        }
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    None
}

struct RawSnapshotNode {
    depth: usize,
    entry: UiaElementEntry,
    value: Option<String>,
    enabled: bool,
    focused: bool,
    selected: Option<bool>,
}

/// Classification of a UIA COM tree-walker step, separating a legitimate null
/// terminator (`S_OK`/`S_FALSE` mapped to `windows::core::Error::empty()`) from
/// a real COM failure HRESULT.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UiaWalkStep<T> {
    Element(T),
    End,
    Error,
}

#[cfg(any(windows, test))]
pub(super) fn classify_uia_hresult<T>(res: Result<T, i32>) -> UiaWalkStep<T> {
    match res {
        Ok(elem) => UiaWalkStep::Element(elem),
        Err(hr) if hr >= 0 => UiaWalkStep::End,
        Err(_) => UiaWalkStep::Error,
    }
}

/// Format a [`UiaTreeRead`] into the Agent Screen text snapshot, combining any
/// COM traversal truncation with `agent_screen_model::tree::walk` limits and
/// stable [`ElementNumbers`].
pub fn render_uia_read(
    read: &UiaTreeRead,
    display_origin: (i32, i32),
    scope: Scope,
    numbers: &mut ElementNumbers,
) -> Result<UiaSnapshot, UiaError> {
    let root = &read.root;
    let start_node = if let Some(root_index) = scope.root {
        let entry = numbers.get(root_index).ok_or(UiaError::RootUnavailable)?;
        find_node_by_runtime_id(root, &entry.runtime_id).ok_or(UiaError::RootUnavailable)?
    } else {
        root
    };

    let mut raw_entries: Vec<RawSnapshotNode> = Vec::new();
    let walk_res = walk(start_node, scope.max_depth, |node, depth| {
        let named = is_named_node(node);
        if named {
            let role = control_type_role(node.control_type).to_string();
            raw_entries.push(RawSnapshotNode {
                depth,
                entry: UiaElementEntry {
                    index: 0,
                    runtime_id: node.runtime_id.clone(),
                    role,
                    name: node.name.clone(),
                    bounds: node.bounds,
                    is_password: node.is_password,
                    patterns: node.patterns,
                },
                value: if node.is_password {
                    None
                } else {
                    node.value.clone()
                },
                enabled: node.enabled,
                focused: node.focused,
                selected: node.selected,
            });
        }
        Some(Branch {
            named,
            children: node.children.iter().collect(),
        })
    });

    let mut elements: Vec<UiaElementEntry> =
        raw_entries.iter().map(|raw| raw.entry.clone()).collect();
    let completeness = Completeness::from_reasons(read.truncation | walk_res.truncation);
    let complete = scope.root.is_none() && completeness.is_complete() && !walk_res.depth_limited;
    numbers.assign(&mut elements, complete);

    let mut cuts_by_after: HashMap<usize, Vec<&agent_screen_model::tree::Cut>> = HashMap::new();
    for cut in &walk_res.cuts {
        cuts_by_after.entry(cut.after).or_default().push(cut);
    }

    let mut lines = Vec::with_capacity(elements.len() + walk_res.cuts.len());
    for (pos, (raw, entry)) in raw_entries.iter().zip(elements.iter()).enumerate() {
        let mut line = format!("{}[{}] {}", "  ".repeat(raw.depth), entry.index, entry.role);
        if let Some(label) = preview(&entry.name) {
            line.push_str(" \"");
            line.push_str(&label);
            line.push('"');
        }
        if let Some(val) = raw.value.as_deref().and_then(preview) {
            line.push_str(" value=\"");
            line.push_str(&val);
            line.push('"');
        }
        if entry.is_password {
            line.push_str(" password");
        }
        if !raw.enabled {
            line.push_str(" disabled");
        }
        if raw.focused {
            line.push_str(" focused");
        }
        if raw.selected == Some(true) {
            line.push_str(" selected");
        }
        if let Some(rect) = entry.bounds
            && rect.width > 0
            && rect.height > 0
        {
            let half_w = i32::try_from(rect.width / 2).unwrap_or(0);
            let half_h = i32::try_from(rect.height / 2).unwrap_or(0);
            let cx = rect.x - display_origin.0 + half_w;
            let cy = rect.y - display_origin.1 + half_h;
            write!(line, " at ({cx},{cy}) {}×{}", rect.width, rect.height).unwrap_or(());
        }
        lines.push(line);
        if let Some(cuts) = cuts_by_after.get(&pos) {
            for cut in cuts {
                lines.push(cut_line(cut));
            }
        }
    }

    Ok(UiaSnapshot {
        tree: lines.join("\n"),
        elements,
        completeness,
        depth_limited: walk_res.depth_limited,
    })
}

/// Read the live UIA tree for top-level window `hwnd`.
pub fn read_window_uia_tree(hwnd: u64) -> Result<UiaTreeRead, UiaError> {
    #[cfg(windows)]
    {
        win_impl::read_window_uia_tree(hwnd)
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        Err(UiaError::UnsupportedPlatform)
    }
}

/// Perform a semantic UIA action on the element identified by `runtime_id` inside `hwnd`. An
/// action that clicks marks `began` once its press is out.
pub fn perform_uia_action(
    hwnd: u64,
    runtime_id: &[i32],
    action: &UiaAction,
    unrestricted: bool,
    start: Start<'_>,
    began: &Began,
) -> Result<UiaActionOutcome, UiaError> {
    #[cfg(windows)]
    {
        win_impl::perform_uia_action(hwnd, runtime_id, action, unrestricted, start, began)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, runtime_id, action, unrestricted, start, began);
        Err(UiaError::UnsupportedPlatform)
    }
}

/// How often to read a text that keeps changing.
#[cfg(any(windows, test))]
const EXTEND_TRIES: usize = 5;

/// What an element holds once `text` follows it, read right before the caller writes it. The app
/// may never answer the read, which leaves the element as it was, so only `Step::Write` says that
/// something changes. The app may also make it a password field meanwhile, which the second
/// `Step::Check` sees, or change its text, which the second read sees.
#[cfg(any(windows, test))]
pub(crate) fn extended(
    text: &str,
    start: impl Fn(Step) -> Result<(), UiaError>,
    read: impl Fn() -> Result<String, UiaError>,
) -> Result<String, UiaError> {
    for _ in 0..EXTEND_TRIES {
        start(Step::Check)?;
        let held = read()?;
        start(Step::Check)?;
        if read()? == held {
            start(Step::Write)?;
            return Ok(held + text);
        }
    }
    Err(UiaError::Platform(
        "the text of this control keeps changing, so nothing was written".into(),
    ))
}

#[cfg(windows)]
#[path = "uia_win.rs"]
mod win_impl;

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tree() -> UiaNode {
        UiaNode {
            runtime_id: vec![42, 1],
            control_type: 50032, // window
            name: "Notepad".into(),
            value: None,
            bounds: Some(ScreenRect::new(2600, 1500, 800, 600)),
            enabled: true,
            focused: false,
            is_password: false,
            selected: None,
            patterns: UiaPatterns::default(),
            children: vec![
                UiaNode {
                    runtime_id: vec![42, 2],
                    control_type: 50000, // button
                    name: "Save".into(),
                    value: None,
                    bounds: Some(ScreenRect::new(2640, 1520, 60, 30)),
                    enabled: true,
                    focused: false,
                    is_password: false,
                    selected: None,
                    patterns: UiaPatterns {
                        invoke: true,
                        ..UiaPatterns::default()
                    },
                    children: vec![],
                },
                UiaNode {
                    runtime_id: vec![42, 3],
                    control_type: 50004, // textfield
                    name: "Editor".into(),
                    value: Some("line1\nline2".into()),
                    bounds: Some(ScreenRect::new(2620, 1560, 760, 500)),
                    enabled: true,
                    focused: true,
                    is_password: false,
                    selected: None,
                    patterns: UiaPatterns {
                        value: true,
                        text: true,
                        ..UiaPatterns::default()
                    },
                    children: vec![],
                },
                UiaNode {
                    runtime_id: vec![42, 4],
                    control_type: 50004, // password textfield
                    name: "Secret".into(),
                    value: Some("hunter2".into()),
                    bounds: Some(ScreenRect::new(2620, 1600, 200, 24)),
                    enabled: true,
                    focused: false,
                    is_password: true,
                    selected: None,
                    patterns: UiaPatterns {
                        value: true,
                        ..UiaPatterns::default()
                    },
                    children: vec![],
                },
            ],
        }
    }

    fn whole(root: UiaNode) -> UiaTreeRead {
        UiaTreeRead {
            root,
            truncation: TruncationReasons::empty(),
        }
    }

    #[test]
    fn a_text_that_changes_while_it_is_read_is_not_overwritten() {
        use std::cell::Cell;
        let extend = |hides_at: usize, texts: fn(usize) -> &'static str| {
            let reads = Cell::new(0);
            let steps = Cell::new(0);
            let start = |step| {
                steps.set(steps.get() + usize::from(step == Step::Write));
                // `Step::Write` does not ask the app.
                if step != Step::Write && reads.get() >= hides_at {
                    return Err(UiaError::PasswordProtected);
                }
                Ok(())
            };
            let read = || {
                reads.set(reads.get() + 1);
                Ok(texts(reads.get()).to_owned())
            };
            (extended("+", start, read), steps.get())
        };
        let (all, writes) = extend(usize::MAX, |_| "a");
        assert_eq!((all.unwrap().as_str(), writes), ("a+", 1));
        // The user types once meanwhile.
        let (all, writes) = extend(usize::MAX, |nth| if nth == 1 { "a" } else { "ab" });
        assert_eq!((all.unwrap().as_str(), writes), ("ab+", 1));
        let (all, writes) = extend(usize::MAX, |nth| if nth % 2 == 0 { "a" } else { "b" });
        assert!(matches!(all, Err(UiaError::Platform(_))));
        assert_eq!(writes, 0);
        let (all, writes) = extend(1, |_| "a");
        assert!(matches!(all, Err(UiaError::PasswordProtected)));
        assert_eq!(writes, 0);
    }

    #[test]
    fn a_text_with_a_nul_character_is_refused() {
        for action in ["set_value", "insert_text"] {
            for text in ["\0", "\0rest", "text\0"] {
                let refused = UiaAction::parse(action, Some(text.into()));
                assert!(matches!(refused, Err(UiaError::InvalidArgument(_))));
            }
            assert!(UiaAction::parse(action, Some("text".into())).is_ok());
        }
    }

    #[test]
    fn renders_display_local_coords_redacts_passwords_and_preserves_stable_numbers() {
        let mut numbers = ElementNumbers::default();
        let tree = sample_tree();
        let snap1 =
            render_uia_read(&whole(tree), (2560, 1440), Scope::default(), &mut numbers).unwrap();
        assert_eq!(snap1.elements.len(), 4);
        assert_eq!(snap1.completeness, Completeness::Complete);
        assert!(!snap1.depth_limited);
        // Save button center: (2640-2560+30, 1520-1440+15) = (110, 95)
        assert!(snap1.tree.contains("[1] button \"Save\" at (110,95) 60×30"));
        // Multi-line value flattened to one line
        assert!(snap1.tree.contains("value=\"line1 line2\""));
        // Password value MUST NEVER appear in the rendered tree
        assert!(!snap1.tree.contains("hunter2"));
        assert!(snap1.tree.contains("password"));

        // Second snapshot removes Save button [1] and adds a new Cancel button:
        // Editor must keep [2], Secret keeps [3], Cancel gets [4], and [1] is retired.
        let mut tree2 = sample_tree();
        tree2.children.remove(0);
        tree2.children.push(UiaNode {
            runtime_id: vec![42, 99],
            control_type: 50000,
            name: "Cancel".into(),
            value: None,
            bounds: Some(ScreenRect::new(2700, 1520, 60, 30)),
            enabled: true,
            focused: false,
            is_password: false,
            selected: None,
            patterns: UiaPatterns {
                invoke: true,
                ..UiaPatterns::default()
            },
            children: vec![],
        });

        let snap2 =
            render_uia_read(&whole(tree2), (2560, 1440), Scope::default(), &mut numbers).unwrap();
        assert!(numbers.get(1).is_none(), "vanished element must retire");
        assert_eq!(numbers.get(2).unwrap().name, "Editor");
        assert_eq!(numbers.get(4).unwrap().name, "Cancel");
        assert!(snap2.tree.contains("[4] button \"Cancel\""));
    }

    #[test]
    fn depth_limit_and_subtree_root_work_via_model_tree_walk() {
        let mut numbers = ElementNumbers::default();
        let tree = whole(sample_tree());
        let shallow = render_uia_read(
            &tree,
            (2560, 1440),
            Scope {
                root: None,
                max_depth: Some(0),
            },
            &mut numbers,
        )
        .unwrap();
        assert!(shallow.depth_limited);
        assert_eq!(shallow.elements.len(), 1);
        assert!(shallow.tree.contains("3 children not read"));

        // Reading subtree rooted at an unknown index fails closed.
        let err = render_uia_read(
            &tree,
            (2560, 1440),
            Scope {
                root: Some(999),
                max_depth: None,
            },
            &mut numbers,
        )
        .unwrap_err();
        assert!(matches!(err, UiaError::RootUnavailable));
    }

    #[test]
    fn prior_truncation_propagates_completeness_and_keeps_unseen_numbers() {
        let mut numbers = ElementNumbers::default();
        let full = sample_tree();
        let snap1 =
            render_uia_read(&whole(full), (2560, 1440), Scope::default(), &mut numbers).unwrap();
        assert_eq!(snap1.completeness, Completeness::Complete);
        assert!(numbers.get(1).is_some());

        let mut partial_tree = sample_tree();
        partial_tree.children.remove(0); // Save [1] omitted by a truncated COM walk
        let read = UiaTreeRead {
            root: partial_tree,
            truncation: TruncationReasons::NODE_CAP,
        };
        let snap2 = render_uia_read(&read, (2560, 1440), Scope::default(), &mut numbers).unwrap();
        assert_eq!(
            snap2.completeness,
            Completeness::Truncated(TruncationReasons::NODE_CAP)
        );
        assert!(
            numbers.get(1).is_some(),
            "truncated walk must not retire unseen element numbers"
        );
    }

    #[test]
    fn uia_hresult_classifier_distinguishes_null_end_from_com_errors() {
        assert_eq!(classify_uia_hresult(Ok(7)), UiaWalkStep::Element(7));
        // S_OK (0) and S_FALSE (1) with null interface out-pointer mean no more siblings/children.
        assert_eq!(classify_uia_hresult::<i32>(Err(0)), UiaWalkStep::End);
        assert_eq!(classify_uia_hresult::<i32>(Err(1)), UiaWalkStep::End);
        // E_FAIL (0x80004005) and UIA_E_ELEMENTNOTAVAILABLE (0x80040201) are COM errors.
        assert_eq!(
            classify_uia_hresult::<i32>(Err(-2_147_467_259)),
            UiaWalkStep::Error
        );
        assert_eq!(
            classify_uia_hresult::<i32>(Err(-2_147_220_991)),
            UiaWalkStep::Error
        );
    }
}
