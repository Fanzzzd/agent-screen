//! Android (`uiautomator`) and iOS (`XCUIElementType*`) UI tree parser. Pure Rust, zero OS calls.

use crate::host::HashMap;
#[cfg(not(test))]
use crate::prelude::*;
use core::fmt::Write as _;

/// One node in a phone's UI accessibility tree.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "PhoneNode mirrors Android/iOS accessibility flags constructed by apps/macos/src/phone"
)]
pub struct PhoneNode {
    /// 1-based handle for interactive/labeled elements (`act_on_element`).
    pub number: Option<usize>,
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
        if writer.truncated {
            writer.lines.push(format!(
                "... truncated at {} lines (use root or max_depth to inspect a subtree)",
                writer.limit
            ));
        }
        if writer.lines.is_empty() {
            Ok("(no accessible elements found)".into())
        } else {
            Ok(writer.lines.join("\n"))
        }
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
        if self.lines.len() >= self.limit {
            self.truncated = true;
            return;
        }
        let collapse_wrapper = node.number.is_none() && !node.is_meaningful();
        let next_depth = if collapse_wrapper {
            depth
        } else {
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
        write!(line, " #{rid}").expect("writing to a String cannot fail");
    }
    if node.has_area() {
        let [x1, y1, x2, y2] = node.bounds;
        write!(line, " [{x1},{y1},{x2},{y2}]").expect("writing to a String cannot fail");
    }
    line
}

/// Parse Android `uiautomator dump` XML into a numbered `PhoneTree`.
pub fn parse_android_xml(xml: &str) -> Result<PhoneTree, String> {
    parse_wrapped_xml(xml, "hierarchy", |el, counter| {
        Some(convert_android(el, counter))
    })
}

/// Parse iOS `WebDriverAgent` `/source` XML into a numbered `PhoneTree`.
/// `scale` converts WDA logical points into screenshot pixels (e.g. `3.0` on Pro iPhones).
pub fn parse_ios_xml(xml: &str, scale: f64) -> Result<PhoneTree, String> {
    if !scale.is_finite() || scale <= 0.0 {
        return Err(format!("invalid iOS display scale: {scale}"));
    }
    parse_wrapped_xml(xml, "AppiumAUT", |el, counter| {
        convert_ios(el, scale, counter)
    })
}

fn parse_wrapped_xml(
    xml: &str,
    wrapper_tag: &str,
    mut convert: impl FnMut(&XmlElement, &mut usize) -> Option<PhoneNode>,
) -> Result<PhoneTree, String> {
    let raw = parse_xml_elements(xml)?;
    let mut counter = 0usize;
    let mut roots = Vec::new();
    for el in &raw {
        if el.tag == wrapper_tag {
            for child in &el.children {
                if let Some(node) = convert(child, &mut counter) {
                    roots.push(node);
                }
            }
        } else if let Some(node) = convert(el, &mut counter) {
            roots.push(node);
        }
    }
    Ok(PhoneTree {
        roots,
        total_numbered: counter,
    })
}

fn convert_android(el: &XmlElement, counter: &mut usize) -> PhoneNode {
    let class = el
        .attrs
        .get("class")
        .map_or(el.tag.as_str(), String::as_str);
    let role = normalize_android_role(class);
    let text = non_empty(el.attrs.get("text"));
    let desc = non_empty(el.attrs.get("content-desc"));
    let hint = non_empty(el.attrs.get("hint"));
    let (label, value) = match (desc, text, hint) {
        (Some(d), Some(t), _) if d != t => (Some(d), Some(t)),
        (Some(d), _, _) => (Some(d), None),
        (None, Some(t), Some(h)) if t != h => (Some(h), Some(t)),
        (None, Some(t), _) => (Some(t), None),
        (None, None, Some(h)) => (Some(h), None),
        (None, None, None) => (None, None),
    };
    let resource_id = el
        .attrs
        .get("resource-id")
        .filter(|s| !s.is_empty())
        .map(|s| s.rsplit('/').next().unwrap_or(s).to_string());
    let bounds = el
        .attrs
        .get("bounds")
        .and_then(|b| parse_android_bounds(b))
        .unwrap_or([0, 0, 0, 0]);
    let clickable = attr_bool(&el.attrs, "clickable");
    let scrollable = attr_bool(&el.attrs, "scrollable");
    let password = attr_bool(&el.attrs, "password");
    let checkable = attr_bool(&el.attrs, "checkable");
    let checked = checkable.then(|| attr_bool(&el.attrs, "checked"));
    let focused = attr_bool(&el.attrs, "focused");
    let enabled = el.attrs.get("enabled").is_none_or(|s| s != "false");
    let editable = role == "text_field" || class.contains("EditText");
    let children = el
        .children
        .iter()
        .map(|c| convert_android(c, counter))
        .collect();

    let mut node = PhoneNode {
        number: None,
        role,
        label,
        value,
        resource_id,
        bounds,
        clickable,
        scrollable,
        editable,
        password,
        checked,
        focused,
        enabled,
        children,
    };
    if node.has_area() && node.is_meaningful() {
        *counter += 1;
        node.number = Some(*counter);
    }
    node
}

fn convert_ios(el: &XmlElement, scale: f64, counter: &mut usize) -> Option<PhoneNode> {
    let visible = el.attrs.get("visible").is_none_or(|s| s != "false");
    let role = normalize_ios_role(&el.tag);
    let label = non_empty(el.attrs.get("label")).or_else(|| non_empty(el.attrs.get("name")));
    let value = non_empty(el.attrs.get("value"));
    let resource_id = non_empty(el.attrs.get("name"));
    let x = attr_f64(&el.attrs, "x");
    let y = attr_f64(&el.attrs, "y");
    let w = attr_f64(&el.attrs, "width");
    let h = attr_f64(&el.attrs, "height");
    let bounds = [
        round_coord(x * scale),
        round_coord(y * scale),
        round_coord((x + w) * scale),
        round_coord((y + h) * scale),
    ];
    let enabled = el.attrs.get("enabled").is_none_or(|s| s != "false");
    let editable = matches!(
        role.as_str(),
        "text_field" | "secure_field" | "search_field"
    );
    let password = role == "secure_field";
    let clickable = matches!(
        role.as_str(),
        "button"
            | "cell"
            | "link"
            | "switch"
            | "tab"
            | "text_field"
            | "secure_field"
            | "search_field"
            | "icon"
    );
    let scrollable = matches!(role.as_str(), "scroll" | "table" | "collection");
    let checked = if role == "switch" {
        Some(value.as_deref() == Some("1") || value.as_deref() == Some("true"))
    } else {
        None
    };

    let children: Vec<PhoneNode> = el
        .children
        .iter()
        .filter_map(|c| convert_ios(c, scale, counter))
        .collect();
    if !visible && children.is_empty() {
        return None;
    }

    let mut node = PhoneNode {
        number: None,
        role,
        label,
        value,
        resource_id,
        bounds,
        clickable,
        scrollable,
        editable,
        password,
        checked,
        focused: false,
        enabled,
        children,
    };
    if visible && node.has_area() && node.is_meaningful() {
        *counter += 1;
        node.number = Some(*counter);
    }
    Some(node)
}

fn attr_f64(attrs: &HashMap<String, String>, key: &str) -> f64 {
    attrs
        .get(key)
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "coordinate is finite and clamped to i32::MIN..=i32::MAX before cast"
)]
fn round_coord(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    value
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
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

fn normalize_ios_role(tag: &str) -> String {
    let short = tag.strip_prefix("XCUIElementType").unwrap_or(tag);
    match short {
        "Button" => "button".into(),
        "StaticText" => "text".into(),
        "TextField" | "TextView" => "text_field".into(),
        "SecureTextField" => "secure_field".into(),
        "SearchField" => "search_field".into(),
        "Image" => "image".into(),
        "Switch" => "switch".into(),
        "Cell" => "cell".into(),
        "Link" => "link".into(),
        "Icon" => "icon".into(),
        "Tab" => "tab".into(),
        "ScrollView" => "scroll".into(),
        "Table" => "table".into(),
        "CollectionView" => "collection".into(),
        "NavigationBar" => "nav_bar".into(),
        "TabBar" => "tab_bar".into(),
        "Application" => "app".into(),
        "Window" => "window".into(),
        "Other" => "group".into(),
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

fn non_empty(value: Option<&String>) -> Option<String> {
    value
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn attr_bool(attrs: &HashMap<String, String>, key: &str) -> bool {
    attrs.get(key).is_some_and(|v| v == "true")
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

// MARK: Minimal, zero-dependency XML tree parser for Android/iOS dumps

#[derive(Debug)]
struct XmlElement {
    tag: String,
    attrs: HashMap<String, String>,
    children: Vec<Self>,
}

const MAX_XML_DEPTH: usize = 256;

fn parse_xml_elements(input: &str) -> Result<Vec<XmlElement>, String> {
    // Some Android devices print a prefix line like `UI hierchary dumped to: /dev/tty`
    // before or after the XML document. Slice from the first `<`.
    let Some(start) = input.find('<') else {
        return Err("no XML content found in UI dump".into());
    };
    let bytes = &input.as_bytes()[start..];
    let mut pos = 0;
    let mut stack: Vec<XmlElement> = Vec::new();
    let mut roots: Vec<XmlElement> = Vec::new();

    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos] != b'<' {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        pos += 1;
        if pos >= bytes.len() {
            return Err("truncated XML tag in UI dump".into());
        }
        match bytes[pos] {
            b'?' | b'!' => pos = skip_xml_meta(bytes, pos)?,
            b'/' => pos = close_xml_tag(bytes, pos, &mut stack, &mut roots)?,
            _ => {
                if stack.len() >= MAX_XML_DEPTH {
                    return Err(format!("XML nesting exceeds {MAX_XML_DEPTH} levels"));
                }
                let (next_pos, elem, self_closing) = read_open_tag(bytes, pos)?;
                pos = next_pos;
                if self_closing {
                    push_completed(&mut stack, &mut roots, elem);
                } else {
                    stack.push(elem);
                }
            }
        }
    }
    if !stack.is_empty() {
        return Err("truncated XML: unclosed element in UI dump".into());
    }
    if roots.is_empty() {
        return Err("no XML elements found in UI dump".into());
    }
    Ok(roots)
}

fn skip_xml_meta(bytes: &[u8], pos: usize) -> Result<usize, String> {
    if bytes[pos] == b'?' {
        let end = find_bytes(&bytes[pos..], b"?>")
            .ok_or_else(|| "unterminated XML processing instruction".to_string())?;
        return Ok(pos + end + 2);
    }
    if bytes[pos..].starts_with(b"!--") {
        let end = find_bytes(&bytes[pos..], b"-->")
            .ok_or_else(|| "unterminated XML comment".to_string())?;
        return Ok(pos + end + 3);
    }
    let end = bytes[pos..]
        .iter()
        .position(|&b| b == b'>')
        .ok_or_else(|| "unterminated XML declaration".to_string())?;
    Ok(pos + end + 1)
}

fn close_xml_tag(
    bytes: &[u8],
    pos: usize,
    stack: &mut Vec<XmlElement>,
    roots: &mut Vec<XmlElement>,
) -> Result<usize, String> {
    let end = bytes[pos..]
        .iter()
        .position(|&b| b == b'>')
        .ok_or_else(|| "unterminated XML closing tag".to_string())?;
    let tag = core::str::from_utf8(&bytes[pos + 1..pos + end])
        .map_err(|_| "invalid UTF-8 in XML closing tag".to_string())?
        .trim();
    let Some(finished) = stack.pop() else {
        return Err(format!("unexpected XML closing tag </{tag}>"));
    };
    if finished.tag != tag {
        return Err(format!(
            "mismatched XML closing tag </{tag}> (expected </{}>)",
            finished.tag
        ));
    }
    push_completed(stack, roots, finished);
    Ok(pos + end + 1)
}

fn read_open_tag(bytes: &[u8], mut pos: usize) -> Result<(usize, XmlElement, bool), String> {
    let tag_start = pos;
    while pos < bytes.len()
        && !bytes[pos].is_ascii_whitespace()
        && bytes[pos] != b'>'
        && bytes[pos] != b'/'
    {
        pos += 1;
    }
    let tag = core::str::from_utf8(&bytes[tag_start..pos])
        .map_err(|_| "invalid UTF-8 in XML tag name".to_string())?
        .to_string();
    if tag.is_empty() {
        return Err("empty XML tag name in UI dump".into());
    }
    let mut attrs = HashMap::new();
    let self_closing = read_xml_attrs(bytes, &mut pos, &mut attrs)?;
    Ok((
        pos,
        XmlElement {
            tag,
            attrs,
            children: Vec::new(),
        },
        self_closing,
    ))
}

fn read_xml_attrs(
    bytes: &[u8],
    pos: &mut usize,
    attrs: &mut HashMap<String, String>,
) -> Result<bool, String> {
    loop {
        while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
        if *pos >= bytes.len() {
            return Err("unterminated XML opening tag".into());
        }
        if bytes[*pos] == b'>' {
            *pos += 1;
            return Ok(false);
        }
        if bytes[*pos] == b'/' {
            *pos += 1;
            if *pos >= bytes.len() || bytes[*pos] != b'>' {
                return Err("unterminated self-closing XML tag".into());
            }
            *pos += 1;
            return Ok(true);
        }
        let name_start = *pos;
        while *pos < bytes.len()
            && bytes[*pos] != b'='
            && !bytes[*pos].is_ascii_whitespace()
            && bytes[*pos] != b'>'
            && bytes[*pos] != b'/'
        {
            *pos += 1;
        }
        let name = core::str::from_utf8(&bytes[name_start..*pos])
            .map_err(|_| "invalid UTF-8 in XML attribute name".to_string())?
            .to_string();
        while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
        if *pos < bytes.len() && bytes[*pos] == b'=' {
            *pos += 1;
            while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
                *pos += 1;
            }
            if *pos >= bytes.len() || (bytes[*pos] != b'"' && bytes[*pos] != b'\'') {
                return Err("unquoted XML attribute value".into());
            }
            let quote = bytes[*pos];
            *pos += 1;
            let val_start = *pos;
            while *pos < bytes.len() && bytes[*pos] != quote {
                *pos += 1;
            }
            if *pos >= bytes.len() {
                return Err("unterminated XML attribute value".into());
            }
            let raw_val = core::str::from_utf8(&bytes[val_start..*pos])
                .map_err(|_| "invalid UTF-8 in XML attribute value".to_string())?;
            *pos += 1;
            if !name.is_empty() {
                attrs.insert(name, unescape_xml(raw_val));
            }
        }
    }
}

fn push_completed(stack: &mut [XmlElement], roots: &mut Vec<XmlElement>, elem: XmlElement) {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(elem);
    } else {
        roots.push(elem);
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn unescape_xml(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                s if s.starts_with("#x") || s.starts_with("#X") => u32::from_str_radix(&s[2..], 16)
                    .ok()
                    .and_then(char::from_u32),
                s if s.starts_with('#') => s[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
            } else {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
            rest = &after[semi + 1..];
        } else {
            out.push_str(&rest[amp..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests;
