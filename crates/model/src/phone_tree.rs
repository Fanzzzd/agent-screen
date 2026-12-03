//! Normalized mobile UI hierarchy parser for Android (`uiautomator` XML) and
//! iOS (WebDriverAgent `XCUIElementType*` XML). Pure Rust, zero OS calls.

use std::collections::HashMap;

/// One node in a phone's UI accessibility tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneNode {
    /// Assigned 1-based handle for interactive/labeled elements, matching
    /// `act_on_element(element: N)` on a phone display.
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
    pub children: Vec<PhoneNode>,
}

impl PhoneNode {
    pub fn center(&self) -> (f64, f64) {
        let [x1, y1, x2, y2] = self.bounds;
        ((x1 + x2) as f64 / 2.0, (y1 + y2) as f64 / 2.0)
    }

    pub fn has_area(&self) -> bool {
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

/// Parsed mobile UI tree with fast element lookup by number.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhoneTree {
    pub roots: Vec<PhoneNode>,
    pub total_numbered: usize,
}

impl PhoneTree {
    pub fn find(&self, number: usize) -> Option<&PhoneNode> {
        fn walk(nodes: &[PhoneNode], target: usize) -> Option<&PhoneNode> {
            for node in nodes {
                if node.number == Some(target) {
                    return Some(node);
                }
                if let Some(found) = walk(&node.children, target) {
                    return Some(found);
                }
            }
            None
        }
        walk(&self.roots, number)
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

        let mut lines = Vec::new();
        let mut truncated = false;
        let limit = max_lines.max(1);

        #[allow(clippy::too_many_arguments)]
        fn emit(
            node: &PhoneNode,
            depth: usize,
            max_depth: Option<usize>,
            limit: usize,
            lines: &mut Vec<String>,
            truncated: &mut bool,
        ) {
            if lines.len() >= limit {
                *truncated = true;
                return;
            }
            let collapse_wrapper = node.number.is_none() && !node.is_meaningful();
            let next_depth = if collapse_wrapper {
                depth
            } else {
                let indent = "  ".repeat(depth);
                let mut line = String::new();
                line.push_str(&indent);
                if let Some(n) = node.number {
                    line.push_str(&format!("[{n}] "));
                }
                line.push_str(&node.role);
                if let Some(label) = &node.label
                    && !label.is_empty()
                {
                    line.push_str(&format!(" \"{}\"", escape_inline(label)));
                }
                if let Some(value) = &node.value
                    && !value.is_empty()
                    && node.label.as_deref() != Some(value.as_str())
                {
                    line.push_str(&format!(" value=\"{}\"", escape_inline(value)));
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
                    line.push_str(&format!(" ({})", flags.join(", ")));
                }
                if let Some(rid) = &node.resource_id
                    && !rid.is_empty()
                {
                    line.push_str(&format!(" #{rid}"));
                }
                if node.has_area() {
                    let [x1, y1, x2, y2] = node.bounds;
                    line.push_str(&format!(" [{x1},{y1},{x2},{y2}]"));
                }
                if let Some(max) = max_depth
                    && depth >= max
                    && !node.children.is_empty()
                {
                    line.push_str(" (more inside)");
                    lines.push(line);
                    return;
                }
                lines.push(line);
                depth + 1
            };
            for child in &node.children {
                emit(child, next_depth, max_depth, limit, lines, truncated);
                if *truncated {
                    return;
                }
            }
        }

        for node in start_nodes {
            emit(node, 0, max_depth, limit, &mut lines, &mut truncated);
        }
        if truncated {
            lines.push(format!(
                "... truncated at {limit} lines (use root or max_depth to inspect a subtree)"
            ));
        }
        if lines.is_empty() {
            Ok("(no accessible elements found)".into())
        } else {
            Ok(lines.join("\n"))
        }
    }
}

/// Parse Android `uiautomator dump` XML into a numbered `PhoneTree`.
pub fn parse_android_xml(xml: &str) -> Result<PhoneTree, String> {
    let raw = parse_xml_elements(xml)?;
    let mut counter = 0usize;
    let mut roots = Vec::new();
    for el in raw {
        if el.tag == "hierarchy" {
            for child in el.children {
                if let Some(node) = convert_android(&child, &mut counter) {
                    roots.push(node);
                }
            }
        } else if let Some(node) = convert_android(&el, &mut counter) {
            roots.push(node);
        }
    }
    Ok(PhoneTree {
        roots,
        total_numbered: counter,
    })
}

/// Parse iOS WebDriverAgent `/source` XML into a numbered `PhoneTree`.
/// `scale` converts WDA logical points into screenshot pixels (e.g. `3.0` on Pro iPhones).
pub fn parse_ios_xml(xml: &str, scale: f64) -> Result<PhoneTree, String> {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let raw = parse_xml_elements(xml)?;
    let mut counter = 0usize;
    let mut roots = Vec::new();
    for el in raw {
        if el.tag == "AppiumAUT" {
            for child in el.children {
                if let Some(node) = convert_ios(&child, scale, &mut counter) {
                    roots.push(node);
                }
            }
        } else if let Some(node) = convert_ios(&el, scale, &mut counter) {
            roots.push(node);
        }
    }
    Ok(PhoneTree {
        roots,
        total_numbered: counter,
    })
}

fn convert_android(el: &XmlElement, counter: &mut usize) -> Option<PhoneNode> {
    let class = el
        .attrs
        .get("class")
        .map(String::as_str)
        .unwrap_or(el.tag.as_str());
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
    let enabled = el
        .attrs
        .get("enabled")
        .map(|s| s != "false")
        .unwrap_or(true);
    let editable = role == "text_field" || class.contains("EditText");

    let mut children = Vec::new();
    for child in &el.children {
        if let Some(c) = convert_android(child, counter) {
            children.push(c);
        }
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
        focused,
        enabled,
        children,
    };
    if node.has_area() && node.is_meaningful() {
        *counter += 1;
        node.number = Some(*counter);
    }
    Some(node)
}

fn convert_ios(el: &XmlElement, scale: f64, counter: &mut usize) -> Option<PhoneNode> {
    // Skip explicitly invisible nodes when they have no visible children.
    let visible = el
        .attrs
        .get("visible")
        .map(|s| s != "false")
        .unwrap_or(true);
    let role = normalize_ios_role(&el.tag);
    let label = non_empty(el.attrs.get("label")).or_else(|| non_empty(el.attrs.get("name")));
    let value = non_empty(el.attrs.get("value"));
    let resource_id = non_empty(el.attrs.get("name"));
    let x: f64 = el
        .attrs
        .get("x")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    let y: f64 = el
        .attrs
        .get("y")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    let w: f64 = el
        .attrs
        .get("width")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    let h: f64 = el
        .attrs
        .get("height")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    let bounds = [
        (x * scale).round() as i32,
        (y * scale).round() as i32,
        ((x + w) * scale).round() as i32,
        ((y + h) * scale).round() as i32,
    ];
    let enabled = el
        .attrs
        .get("enabled")
        .map(|s| s != "false")
        .unwrap_or(true);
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

    let mut children = Vec::new();
    for child in &el.children {
        if let Some(c) = convert_ios(child, scale, counter) {
            children.push(c);
        }
    }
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
pub fn parse_android_bounds(raw: &str) -> Option<[i32; 4]> {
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
    children: Vec<XmlElement>,
}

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
        // Advance to next `<`.
        while pos < bytes.len() && bytes[pos] != b'<' {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        pos += 1; // skip '<'
        if pos >= bytes.len() {
            break;
        }
        // Skip processing instructions `<?...?>` and declarations/comments `<!...>`.
        if bytes[pos] == b'?' {
            if let Some(end) = find_bytes(&bytes[pos..], b"?>") {
                pos += end + 2;
            } else {
                break;
            }
            continue;
        }
        if bytes[pos] == b'!' {
            if bytes[pos..].starts_with(b"!--") {
                if let Some(end) = find_bytes(&bytes[pos..], b"-->") {
                    pos += end + 3;
                } else {
                    break;
                }
            } else if let Some(end) = bytes[pos..].iter().position(|&b| b == b'>') {
                pos += end + 1;
            } else {
                break;
            }
            continue;
        }
        // Closing tag `</tag>`
        if bytes[pos] == b'/' {
            if let Some(end) = bytes[pos..].iter().position(|&b| b == b'>') {
                let tag = std::str::from_utf8(&bytes[pos + 1..pos + end])
                    .unwrap_or("")
                    .trim();
                pos += end + 1;
                if let Some(idx) = stack.iter().rposition(|e| e.tag == tag) {
                    while stack.len() > idx {
                        let finished = stack.pop().unwrap();
                        if let Some(parent) = stack.last_mut() {
                            parent.children.push(finished);
                        } else {
                            roots.push(finished);
                        }
                    }
                }
            } else {
                break;
            }
            continue;
        }
        // Opening or self-closing tag.
        let tag_start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && bytes[pos] != b'>'
            && bytes[pos] != b'/'
        {
            pos += 1;
        }
        let tag = std::str::from_utf8(&bytes[tag_start..pos])
            .unwrap_or("")
            .to_string();
        if tag.is_empty() {
            continue;
        }
        let mut attrs = HashMap::new();
        let mut self_closing = false;
        loop {
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= bytes.len() {
                break;
            }
            if bytes[pos] == b'>' {
                pos += 1;
                break;
            }
            if bytes[pos] == b'/' {
                self_closing = true;
                pos += 1;
                if pos < bytes.len() && bytes[pos] == b'>' {
                    pos += 1;
                }
                break;
            }
            let name_start = pos;
            while pos < bytes.len()
                && bytes[pos] != b'='
                && !bytes[pos].is_ascii_whitespace()
                && bytes[pos] != b'>'
                && bytes[pos] != b'/'
            {
                pos += 1;
            }
            let name = std::str::from_utf8(&bytes[name_start..pos])
                .unwrap_or("")
                .to_string();
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos < bytes.len() && bytes[pos] == b'=' {
                pos += 1;
                while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                if pos < bytes.len() && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
                    let quote = bytes[pos];
                    pos += 1;
                    let val_start = pos;
                    while pos < bytes.len() && bytes[pos] != quote {
                        pos += 1;
                    }
                    let raw_val = std::str::from_utf8(&bytes[val_start..pos]).unwrap_or("");
                    if pos < bytes.len() {
                        pos += 1;
                    }
                    if !name.is_empty() {
                        attrs.insert(name, unescape_xml(raw_val));
                    }
                }
            }
        }
        let elem = XmlElement {
            tag,
            attrs,
            children: Vec::new(),
        };
        if self_closing {
            if let Some(parent) = stack.last_mut() {
                parent.children.push(elem);
            } else {
                roots.push(elem);
            }
        } else {
            stack.push(elem);
        }
    }
    while let Some(finished) = stack.pop() {
        if let Some(parent) = stack.last_mut() {
            parent.children.push(finished);
        } else {
            roots.push(finished);
        }
    }
    Ok(roots)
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
mod tests {
    use super::*;

    #[test]
    fn parses_android_uiautomator_xml_and_formats_numbered_tree() {
        let xml = r#"UI hierchary dumped to: /dev/tty
<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>
<hierarchy rotation="0">
  <node index="0" text="" resource-id="" class="android.widget.FrameLayout" bounds="[0,0][1080,2400]" clickable="false" enabled="true">
    <node index="0" text="Search &amp; browse" resource-id="com.app:id/search_box" class="android.widget.EditText" bounds="[40,120][860,220]" clickable="true" focused="true" enabled="true" />
    <node index="1" text="" content-desc="Send message" resource-id="com.app:id/btn_send" class="android.widget.ImageButton" bounds="[880,120][1040,220]" clickable="true" enabled="true" />
  </node>
</hierarchy>"#;
        let tree = parse_android_xml(xml).unwrap();
        assert_eq!(tree.total_numbered, 2);
        let first = tree.find(1).unwrap();
        assert_eq!(first.role, "text_field");
        assert_eq!(first.label.as_deref(), Some("Search & browse"));
        assert_eq!(first.center(), (450.0, 170.0));
        let second = tree.find(2).unwrap();
        assert_eq!(second.role, "button");
        assert_eq!(second.label.as_deref(), Some("Send message"));

        let text = tree.format(None, None, 100).unwrap();
        assert!(text.contains("[1] text_field \"Search & browse\" (clickable, editable, focused) #search_box [40,120,860,220]"));
        assert!(
            text.contains("[2] button \"Send message\" (clickable) #btn_send [880,120,1040,220]")
        );
    }

    #[test]
    fn parses_ios_wda_xml_with_retina_scale() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<AppiumAUT>
  <XCUIElementTypeApplication name="Settings" label="Settings" x="0" y="0" width="390" height="844" visible="true" enabled="true">
    <XCUIElementTypeSwitch name="Wi-Fi" label="Wi-Fi" value="1" x="300" y="100" width="51" height="31" visible="true" enabled="true"/>
    <XCUIElementTypeButton name="Hidden" label="Hidden" x="0" y="0" width="50" height="50" visible="false" enabled="true"/>
  </XCUIElementTypeApplication>
</AppiumAUT>"#;
        let tree = parse_ios_xml(xml, 3.0).unwrap();
        // Switch is numbered (1), Application is numbered (2) in post-order.
        let sw = (1..=tree.total_numbered)
            .filter_map(|n| tree.find(n))
            .find(|n| n.role == "switch")
            .unwrap();
        assert_eq!(sw.bounds, [900, 300, 1053, 393]);
        assert_eq!(sw.checked, Some(true));
        let formatted = tree.format(None, None, 100).unwrap();
        assert!(formatted.contains("Wi-Fi"));
        assert!(!formatted.contains("Hidden"));
    }

    #[test]
    fn android_empty_flutter_edittext_uses_hint_and_tags_password_fields() {
        // Regression (mobile-mcp #353): empty Flutter/Material EditText carries
        // its placeholder only in `hint`, with empty `text` and `content-desc`.
        let xml = r#"<?xml version='1.0' encoding='UTF-8'?>
<hierarchy rotation="0">
  <node index="0" text="" content-desc="" hint="Email address" class="android.widget.EditText" bounds="[48,300][1032,420]" clickable="true" enabled="true" password="false" />
  <node index="1" text="" content-desc="" hint="Password" class="android.widget.EditText" bounds="[48,460][1032,580]" clickable="true" enabled="true" password="true" />
  <node index="2" text="Pay $12" content-desc="Submit order" class="android.widget.Button" bounds="[48,640][1032,760]" clickable="true" enabled="true" />
</hierarchy>"#;
        let tree = parse_android_xml(xml).unwrap();
        assert_eq!(tree.total_numbered, 3);
        let email = tree.find(1).unwrap();
        assert_eq!(email.label.as_deref(), Some("Email address"));
        assert!(email.editable);
        assert!(!email.password);

        let pwd = tree.find(2).unwrap();
        assert_eq!(pwd.label.as_deref(), Some("Password"));
        assert!(pwd.password);

        let pay = tree.find(3).unwrap();
        assert_eq!(pay.label.as_deref(), Some("Submit order"));
        assert_eq!(pay.value.as_deref(), Some("Pay $12"));

        let formatted = tree.format(None, None, 100).unwrap();
        assert!(formatted.contains("[1] text_field \"Email address\" (clickable, editable)"));
        assert!(formatted.contains("[2] text_field \"Password\" (clickable, editable, password)"));
        assert!(formatted.contains("[3] button \"Submit order\" value=\"Pay $12\" (clickable)"));
    }

    #[test]
    fn android_fullscreen_contentless_overlay_preserves_siblings_and_children() {
        // Regression (callstack/agent-device #1806): full-screen contentless
        // overlay/wrapper nodes must never hide or drop sibling/child controls.
        let xml = r#"<?xml version='1.0' encoding='UTF-8'?>
<hierarchy rotation="0">
  <node index="0" text="" content-desc="" class="android.widget.FrameLayout" bounds="[0,0][1080,2400]" clickable="false" enabled="true">
    <node index="0" text="Sign in" class="android.widget.Button" bounds="[100,1200][980,1320]" clickable="true" enabled="true" />
    <node index="1" text="" content-desc="" class="android.view.View" bounds="[0,0][1080,2400]" clickable="false" enabled="true">
      <node index="0" text="Create account" class="android.widget.Button" bounds="[100,1380][980,1500]" clickable="true" enabled="true" />
    </node>
  </node>
</hierarchy>"#;
        let tree = parse_android_xml(xml).unwrap();
        assert_eq!(tree.total_numbered, 2);
        assert_eq!(tree.find(1).unwrap().label.as_deref(), Some("Sign in"));
        assert_eq!(
            tree.find(2).unwrap().label.as_deref(),
            Some("Create account")
        );
        let formatted = tree.format(None, None, 100).unwrap();
        assert!(formatted.contains("[1] button \"Sign in\""));
        assert!(formatted.contains("[2] button \"Create account\""));
    }

    #[test]
    fn ios_landscape_wda_xml_scales_correctly_and_tags_secure_fields() {
        // Regression (mobile-mcp #554): landscape screenshot (2556x1179) paired
        // with portrait /window/size (393x852) still yields 3.0x pixel scale.
        let scale = crate::phone::wda_point_scale((2556, 1179), Some((393.0, 852.0)), None);
        assert_eq!(scale, 3.0);
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<AppiumAUT>
  <XCUIElementTypeApplication name="Bank" label="Bank" x="0" y="0" width="852" height="393" visible="true" enabled="true">
    <XCUIElementTypeSecureTextField name="passcode" label="Passcode" x="200" y="150" width="400" height="44" visible="true" enabled="true"/>
  </XCUIElementTypeApplication>
</AppiumAUT>"#;
        let tree = parse_ios_xml(xml, scale).unwrap();
        let field = (1..=tree.total_numbered)
            .filter_map(|n| tree.find(n))
            .find(|n| n.role == "secure_field")
            .unwrap();
        assert_eq!(field.bounds, [600, 450, 1800, 582]);
        assert!(field.password);
        let formatted = tree.format(None, None, 100).unwrap();
        assert!(formatted.contains("secure_field \"Passcode\" (clickable, editable, password)"));
    }
}
