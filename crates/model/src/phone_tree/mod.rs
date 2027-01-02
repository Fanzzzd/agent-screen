//! Android UI Automator tree parser.

use crate::host::HashMap;
#[cfg(not(test))]
use crate::prelude::*;
use crate::tree::{Completeness, TreeSnapshot, TruncationReasons};
use core::fmt::Write as _;
use quick_xml::XmlVersion;
use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;

/// One node in a phone's UI accessibility tree.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "PhoneNode mirrors Android accessibility flags constructed by apps/macos/src/phone"
)]
pub struct PhoneNode {
    /// 1-based handle for interactive/labeled elements (`act_on_element`).
    pub number: Option<usize>,
    /// UI Automator's original identity, before mapping classes to display roles.
    pub package: Option<String>,
    pub class: String,
    /// Short readable role: `button`, `text_field`, `text`, `switch`, etc.
    pub role: String,
    pub label: Option<String>,
    pub value: Option<String>,
    pub resource_id: Option<String>,
    /// Bounding box `[x1, y1, x2, y2]` in screenshot pixels.
    pub bounds: [i32; 4],
    pub clickable: bool,
    pub scrollable: bool,
    pub editable: bool,
    pub password: bool,
    pub checked: Option<bool>,
    pub focused: bool,
    pub enabled: bool,
    pub children: Vec<Self>,
}

impl PhoneNode {
    pub fn center(&self) -> (f64, f64) {
        let [x1, y1, x2, y2] = self.bounds;
        (
            f64::midpoint(f64::from(x1), f64::from(x2)),
            f64::midpoint(f64::from(y1), f64::from(y2)),
        )
    }

    fn has_area(&self) -> bool {
        self.bounds[2] > self.bounds[0] && self.bounds[3] > self.bounds[1]
    }

    fn is_meaningful(&self) -> bool {
        self.clickable
            || self.editable
            || self.scrollable
            || self.checked.is_some()
            || self.label.as_deref().is_some_and(|s| !s.is_empty())
            || self.value.as_deref().is_some_and(|s| !s.is_empty())
    }
}

/// Parsed mobile UI tree with element lookup by number.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhoneTree {
    pub roots: Vec<PhoneNode>,
    pub total_numbered: usize,
}

impl PhoneTree {
    /// UI Automator reports walk positions, which name another control once
    /// anything on screen changes. Only an identical dump keeps its numbers.
    /// Returns the last number issued.
    pub(crate) fn renumber(&mut self, previous: Option<&Self>, issued: usize) -> usize {
        fn shift(nodes: &mut [PhoneNode], by: usize) {
            for node in nodes {
                node.number = node.number.map(|n| n + by);
                shift(&mut node.children, by);
            }
        }
        let start = previous.map_or(issued, |tree| issued - tree.total_numbered);
        shift(&mut self.roots, start);
        if previous == Some(&*self) {
            return issued;
        }
        shift(&mut self.roots, issued - start);
        issued + self.total_numbered
    }

    pub fn find(&self, number: usize) -> Option<&PhoneNode> {
        find_node(&self.roots, number)
    }

    /// Render the tree into the concise indented format Agent Screen uses for
    /// `get_window_state`, with optional `root` element filter and `max_depth`.
    pub fn format(
        &self,
        root: Option<usize>,
        max_depth: Option<usize>,
        max_lines: usize,
    ) -> Result<String, String> {
        self.format_snapshot(root, max_depth, max_lines)
            .map(|snapshot| snapshot.tree)
    }

    /// Render the tree into a [`TreeSnapshot`] carrying explicit truncation
    /// completeness when `max_lines` cuts the output short.
    pub fn format_snapshot(
        &self,
        root: Option<usize>,
        max_depth: Option<usize>,
        max_lines: usize,
    ) -> Result<TreeSnapshot, String> {
        let start_nodes: Vec<&PhoneNode> = match root {
            Some(n) => {
                let Some(found) = self.find(n) else {
                    return Err(format!("element [{n}] not found in current phone UI tree"));
                };
                vec![found]
            }
            None => self.roots.iter().collect(),
        };

        let mut writer = Formatter {
            max_depth,
            limit: max_lines.max(1),
            lines: Vec::new(),
            truncated: false,
        };
        for node in start_nodes {
            writer.emit(node, 0);
        }
        let completeness = if writer.truncated {
            writer.lines.push(format!(
                "... truncated at {} lines (use root or max_depth to inspect a subtree)",
                writer.limit
            ));
            Completeness::Truncated(TruncationReasons::NODE_CAP)
        } else {
            Completeness::Complete
        };
        let tree = if writer.lines.is_empty() {
            "(no accessible elements found)".into()
        } else {
            writer.lines.join("\n")
        };
        Ok(TreeSnapshot::new(tree, completeness))
    }
}

fn find_node(nodes: &[PhoneNode], target: usize) -> Option<&PhoneNode> {
    for node in nodes {
        if node.number == Some(target) {
            return Some(node);
        }
        if let Some(found) = find_node(&node.children, target) {
            return Some(found);
        }
    }
    None
}

struct Formatter {
    max_depth: Option<usize>,
    limit: usize,
    lines: Vec<String>,
    truncated: bool,
}

impl Formatter {
    fn emit(&mut self, node: &PhoneNode, depth: usize) {
        let collapse_wrapper = node.number.is_none() && !node.is_meaningful();
        let next_depth = if collapse_wrapper {
            depth
        } else {
            if self.lines.len() >= self.limit {
                self.truncated = true;
                return;
            }
            let mut line = format_node_line(node, depth);
            if self.max_depth.is_some_and(|max| depth >= max) && !node.children.is_empty() {
                line.push_str(" (more inside)");
                self.lines.push(line);
                return;
            }
            self.lines.push(line);
            depth + 1
        };
        for child in &node.children {
            self.emit(child, next_depth);
            if self.truncated {
                return;
            }
        }
    }
}

fn format_node_line(node: &PhoneNode, depth: usize) -> String {
    let mut line = "  ".repeat(depth);
    if let Some(n) = node.number {
        write!(line, "[{n}] ").expect("writing to a String cannot fail");
    }
    line.push_str(&node.role);
    if let Some(label) = &node.label
        && !label.is_empty()
    {
        write!(line, " \"{}\"", escape_inline(label)).expect("writing to a String cannot fail");
    }
    if let Some(value) = &node.value
        && !value.is_empty()
        && node.label.as_deref() != Some(value.as_str())
    {
        write!(line, " value=\"{}\"", escape_inline(value))
            .expect("writing to a String cannot fail");
    }
    let mut flags = Vec::new();
    if node.clickable {
        flags.push("clickable");
    }
    if node.editable {
        flags.push("editable");
    }
    if node.password {
        flags.push("password");
    }
    if node.scrollable {
        flags.push("scrollable");
    }
    if let Some(c) = node.checked {
        flags.push(if c { "checked" } else { "unchecked" });
    }
    if node.focused {
        flags.push("focused");
    }
    if !node.enabled {
        flags.push("disabled");
    }
    if !flags.is_empty() {
        write!(line, " ({})", flags.join(", ")).expect("writing to a String cannot fail");
    }
    if let Some(rid) = &node.resource_id
        && !rid.is_empty()
    {
        let name = rid.rsplit('/').next().unwrap_or(rid);
        write!(line, " #{name}").expect("writing to a String cannot fail");
    }
    if node.has_area() {
        let [x1, y1, x2, y2] = node.bounds;
        write!(line, " [{x1},{y1},{x2},{y2}]").expect("writing to a String cannot fail");
    }
    line
}

const MAX_XML_DEPTH: usize = 256;

/// Parse Android `uiautomator dump` XML into a numbered `PhoneTree`.
pub fn parse_android_xml(xml: &str) -> Result<PhoneTree, String> {
    // Some Android devices print a line like `UI hierchary dumped to: /dev/tty`
    // before or after the document.
    let start = xml.find('<').ok_or("no XML content found in UI dump")?;
    let mut reader = Reader::from_str(&xml[start..]);
    let mut open: Vec<PhoneNode> = Vec::new();
    let mut roots = Vec::new();
    let mut total_numbered = 0;
    // Whether the current top element is the `<hierarchy>` wrapper; None before any.
    let mut wrapper = None;
    loop {
        let event = reader.read_event().map_err(invalid_dump)?;
        match &event {
            Event::Start(el) | Event::Empty(el) => {
                if open.len() >= MAX_XML_DEPTH {
                    return Err(format!("XML nesting exceeds {MAX_XML_DEPTH} levels"));
                }
                if open.is_empty() {
                    wrapper = Some(el.name().as_ref() == "hierarchy");
                }
                open.push(android_node(el)?);
            }
            Event::Eof if !open.is_empty() => return Err("truncated UI dump".into()),
            Event::Eof if wrapper.is_none() => return Err("no elements in UI dump".into()),
            Event::Eof => {
                return Ok(PhoneTree {
                    roots,
                    total_numbered,
                });
            }
            _ => {}
        }
        if matches!(event, Event::Empty(_) | Event::End(_))
            && let Some(mut node) = open.pop()
        {
            if open.is_empty() && wrapper == Some(true) {
                roots.append(&mut node.children);
                continue;
            }
            if node.has_area() && node.is_meaningful() {
                total_numbered += 1;
                node.number = Some(total_numbered);
            }
            open.last_mut()
                .map_or(&mut roots, |up| &mut up.children)
                .push(node);
        }
    }
}

fn invalid_dump(error: impl core::fmt::Display) -> String {
    format!("invalid XML in UI dump: {error}")
}

fn android_node(el: &BytesStart<'_>) -> Result<PhoneNode, String> {
    let mut attrs: HashMap<String, String> = HashMap::default();
    for attr in el.attributes() {
        let attr = attr.map_err(invalid_dump)?;
        let value = attr
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(invalid_dump)?;
        attrs.insert(attr.key.as_ref().to_string(), value.into_owned());
    }
    let mut take = |name: &str| attrs.remove(name);
    let mut filled = |name| {
        let value = take(name)?;
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_string())
    };
    let (label, value) = match (filled("content-desc"), filled("text"), filled("hint")) {
        (Some(d), Some(t), _) if d != t => (Some(d), Some(t)),
        (Some(d), _, _) => (Some(d), None),
        (None, Some(t), Some(h)) if t != h => (Some(h), Some(t)),
        (None, Some(t), _) => (Some(t), None),
        (None, None, h) => (h, None),
    };
    let package = filled("package");
    let resource_id = filled("resource-id");
    let class = take("class").unwrap_or_else(|| el.name().as_ref().to_string());
    let role = normalize_android_role(&class);
    let bounds = take("bounds").and_then(|b| parse_android_bounds(&b));
    let enabled = take("enabled").is_none_or(|v| v != "false");
    let mut flag = |name| take(name).is_some_and(|v| v == "true");
    Ok(PhoneNode {
        number: None,
        package,
        editable: role == "text_field" || class.contains("EditText"),
        class,
        role,
        label,
        value,
        resource_id,
        bounds: bounds.unwrap_or_default(),
        clickable: flag("clickable"),
        scrollable: flag("scrollable"),
        password: flag("password"),
        checked: flag("checkable").then(|| flag("checked")),
        focused: flag("focused"),
        enabled,
        children: Vec::new(),
    })
}

fn normalize_android_role(class: &str) -> String {
    let short = class.rsplit('.').next().unwrap_or(class);
    match short {
        "Button" | "ImageButton" | "AppCompatButton" | "MaterialButton" => "button".into(),
        "EditText" | "AppCompatEditText" | "AutoCompleteTextView" => "text_field".into(),
        "TextView" | "AppCompatTextView" => "text".into(),
        "ImageView" | "AppCompatImageView" => "image".into(),
        "CheckBox" | "AppCompatCheckBox" => "checkbox".into(),
        "Switch" | "SwitchCompat" | "ToggleButton" => "switch".into(),
        "RadioButton" => "radio".into(),
        "SeekBar" => "slider".into(),
        "ScrollView"
        | "HorizontalScrollView"
        | "NestedScrollView"
        | "RecyclerView"
        | "ListView" => "scroll".into(),
        "WebView" => "web".into(),
        "View" | "ViewGroup" | "FrameLayout" | "LinearLayout" | "RelativeLayout"
        | "ConstraintLayout" => "group".into(),
        other => other.to_ascii_lowercase(),
    }
}

/// Parse Android's `[x1,y1][x2,y2]` bounds format.
fn parse_android_bounds(raw: &str) -> Option<[i32; 4]> {
    let inner = raw.trim().strip_prefix('[')?.strip_suffix(']')?;
    let (a, b) = inner.split_once("][")?;
    let (x1, y1) = a.split_once(',')?;
    let (x2, y2) = b.split_once(',')?;
    Some([
        x1.trim().parse().ok()?,
        y1.trim().parse().ok()?,
        x2.trim().parse().ok()?,
        y2.trim().parse().ok()?,
    ])
}

fn escape_inline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => {}
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    if out.chars().count() > 120 {
        let mut clipped: String = out.chars().take(119).collect();
        clipped.push('…');
        clipped
    } else {
        out
    }
}

#[cfg(test)]
mod tests;
