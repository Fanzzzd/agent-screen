//! Pure AT-SPI2 role mapping and accessibility tree line formatting.
//!
//! Output lines match `agent_screen_model::tree` and `agent_screen_model::watch::Element::parse`:
//! `  [n] role "label" value="val" disabled focused at (cx,cy) W×H`

use agent_screen_model::numbers::{Live, Numbers, Stale, Stamp};
use agent_screen_model::tree::{TruncationReasons, preview};
use std::fmt::Write as _;

/// Maximum number of direct children enumerated per AT-SPI2 node.
pub(crate) const ATSPI_CHILD_CAP: usize = 256;

/// Classify an AT-SPI2 `Name` property read: genuine empty names are complete,
/// while D-Bus read failures record `PARTIAL_READ` so containers never collapse
/// silently.
pub(crate) fn classify_name_read(res: Result<String, ()>) -> (Option<String>, TruncationReasons) {
    match res {
        Ok(name) if !name.is_empty() => (Some(name), TruncationReasons::empty()),
        Ok(_) => (None, TruncationReasons::empty()),
        Err(()) => (None, TruncationReasons::PARTIAL_READ),
    }
}

/// Filter raw `(bus_name, object_path)` child pairs returned by `GetChildren`,
/// recording `NODE_CAP` past [`ATSPI_CHILD_CAP`] and `PARTIAL_READ` if any
/// visited child reference carries an empty bus name.
pub(crate) fn collect_child_refs(
    raw: Vec<(String, String)>,
) -> (Vec<(String, String)>, TruncationReasons) {
    let mut reasons = if raw.len() > ATSPI_CHILD_CAP {
        TruncationReasons::NODE_CAP
    } else {
        TruncationReasons::empty()
    };
    let mut children = Vec::with_capacity(raw.len().min(ATSPI_CHILD_CAP));
    for (bus_name, path) in raw.into_iter().take(ATSPI_CHILD_CAP) {
        if bus_name.is_empty() {
            reasons |= TruncationReasons::PARTIAL_READ;
        } else {
            children.push((bus_name, path));
        }
    }
    (children, reasons)
}

/// Classify a single `GetChildAtIndex` result: empty bus names and D-Bus errors
/// both record `PARTIAL_READ`.
pub(crate) fn classify_indexed_child(
    res: Result<(String, String), ()>,
) -> (Option<(String, String)>, TruncationReasons) {
    match res {
        Ok((bus_name, path)) if !bus_name.is_empty() => {
            (Some((bus_name, path)), TruncationReasons::empty())
        }
        Ok(_) | Err(()) => (None, TruncationReasons::PARTIAL_READ),
    }
}

/// AT-SPI2 numeric role IDs (`AtspiRole` from `at-spi2-core`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RoleKind {
    Named(&'static str),
    /// Layout wrapper whose children are promoted to the same depth unless named.
    Container(&'static str),
}

/// Authoritative AT-SPI2 `AtspiRole` numeric values from `atspi-constants.h`.
pub(crate) const ROLE_PASSWORD_TEXT: u32 = 40;

/// Map an AT-SPI2 `u32` role id to the canonical Agent Screen role name.
pub(crate) const fn map_atspi_role(role_id: u32) -> RoleKind {
    match role_id {
        2 | 16 => RoleKind::Named("dialog"),        // ALERT / DIALOG
        7 | 130 => RoleKind::Named("checkbox"),     // CHECK_BOX / SWITCH
        8 | 35 | 45 => RoleKind::Named("menuitem"), // CHECK_MENU_ITEM / MENU_ITEM / RADIO_MENU_ITEM
        11 => RoleKind::Named("combobox"),          // COMBO_BOX
        23 | 69 => RoleKind::Named("window"),       // FRAME / WINDOW
        29 | 54 | 64 | 116 => RoleKind::Named("statictext"), // LABEL / STATUS_BAR / TOOL_TIP / STATIC
        31 | 98 => RoleKind::Named("list"),                  // LIST / LIST_BOX
        32 | 90 | 91 => RoleKind::Named("row"),              // LIST_ITEM / TABLE_ROW / TREE_ITEM
        33 | 41 => RoleKind::Named("menu"),                  // MENU / POPUP_MENU
        34 => RoleKind::Named("menubar"),                    // MENU_BAR
        37 => RoleKind::Named("tab"),                        // PAGE_TAB
        38 => RoleKind::Named("tabgroup"),                   // PAGE_TAB_LIST
        40 | 52 | 60 | 61 | 79 => RoleKind::Named("textfield"), // PASSWORD_TEXT / SPIN_BUTTON / TERMINAL / TEXT / ENTRY
        42 => RoleKind::Named("progressindicator"),             // PROGRESS_BAR
        43 | 62 | 129 => RoleKind::Named("button"), // PUSH_BUTTON / TOGGLE_BUTTON / PUSH_BUTTON_MENU
        44 => RoleKind::Named("radiobutton"),       // RADIO_BUTTON
        48 => RoleKind::Named("scrollbar"),         // SCROLL_BAR
        49 => RoleKind::Container("scrollarea"),    // SCROLL_PANE
        50 => RoleKind::Named("splitter"),          // SEPARATOR
        51 => RoleKind::Named("slider"),            // SLIDER
        53 => RoleKind::Container("splitgroup"),    // SPLIT_PANE
        55 | 66 => RoleKind::Named("table"),        // TABLE / TREE_TABLE
        56 => RoleKind::Named("cell"),              // TABLE_CELL
        57 => RoleKind::Named("column"),            // TABLE_COLUMN_HEADER
        58 => RoleKind::Named("row"),               // TABLE_ROW_HEADER
        63 => RoleKind::Named("toolbar"),           // TOOL_BAR
        65 => RoleKind::Named("outline"),           // TREE
        73 | 94 => RoleKind::Named("text"),         // PARAGRAPH / DOCUMENT_TEXT
        82 | 95 => RoleKind::Container("group"),    // DOCUMENT_FRAME / DOCUMENT_WEB
        83 => RoleKind::Named("heading"),           // HEADING
        88 => RoleKind::Named("link"),              // LINK
        _ => RoleKind::Container("group"),
    }
}

pub(crate) fn check_target<E: Clone + Eq + std::hash::Hash>(
    nums: &mut Numbers<E>,
    n: usize,
    stamp: &Stamp,
    now: &Live,
) -> Result<(), Stale> {
    nums.check(n, &now.face, now.title.as_deref())?;
    stamp.check(now)
}

impl RoleKind {
    pub(crate) fn face(self, label: Option<&str>) -> agent_screen_model::numbers::Face {
        let (Self::Named(role) | Self::Container(role)) = self;
        agent_screen_model::numbers::Face::from_tree_role(
            if role == "text" { "textarea" } else { role },
            label,
        )
    }
}

pub(crate) fn key_sent(
    chords: &[agent_screen_model::keychord::KeyChord],
) -> Option<agent_screen_model::numbers::Sent> {
    chords
        .iter()
        .copied()
        .any(agent_screen_model::keychord::navigates)
        .then_some(agent_screen_model::numbers::Sent::Navigate)
}

/// True when the AT-SPI2 role is a password field (`ATSPI_ROLE_PASSWORD_TEXT`).
pub(crate) const fn is_password_role(role_id: u32) -> bool {
    role_id == ROLE_PASSWORD_TEXT
}

/// Attributes of one accessible element ready for line formatting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FormattedNode {
    pub depth: usize,
    pub role: &'static str,
    pub label: Option<String>,
    pub value: Option<String>,
    pub disabled: bool,
    pub focused: bool,
    /// Center `(cx, cy)` and `(width, height)` in Agent Display pixels.
    pub bounds: Option<(i32, i32, i32, i32)>,
}

/// Render one node into the walk-ordered tree text line (`[walk_index] ...`).
pub(crate) fn format_node_line(walk_index: usize, node: &FormattedNode) -> String {
    let mut line = String::new();
    for _ in 0..node.depth {
        line.push_str("  ");
    }
    write!(line, "[{walk_index}] {}", node.role).ok();
    if let Some(label) = node.label.as_deref().and_then(preview) {
        let escaped = label.replace('"', "'");
        write!(line, " \"{escaped}\"").ok();
    }
    if let Some(value) = node.value.as_deref().and_then(preview) {
        let escaped = value.replace('"', "'");
        write!(line, " value=\"{escaped}\"").ok();
    }
    if node.disabled {
        line.push_str(" disabled");
    }
    if node.focused {
        line.push_str(" focused");
    }
    if let Some((cx, cy, w, h)) = node.bounds
        && w > 0
        && h > 0
    {
        write!(line, " at ({cx},{cy}) {w}×{h}").ok();
    }
    line
}

/// Convert AT-SPI `WINDOW_COORDS` extents `(x, y, w, h)` + Sway window content
/// origin `(ox, oy)` into screenshot-pixel center & size `(cx, cy, w, h)` using `scale`.
pub(crate) fn window_coords_to_display_center(
    origin: (i32, i32),
    extents: (i32, i32, i32, i32),
    scale: f64,
) -> Option<(i32, i32, i32, i32)> {
    let (x, y, width, height) = extents;
    if width <= 0 || height <= 0 {
        return None;
    }
    let factor = if scale > 0.0 { scale } else { 1.0 };
    let cx = f64::from(origin.0) + f64::from(x) + f64::from(width) / 2.0;
    let cy = f64::from(origin.1) + f64::from(y) + f64::from(height) / 2.0;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "display coordinates fit well within i32"
    )]
    let out = (
        (cx * factor).round() as i32,
        (cy * factor).round() as i32,
        (f64::from(width) * factor).round().max(1.0) as i32,
        (f64::from(height) * factor).round().max(1.0) as i32,
    );
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::watch::{Conditions, check};
    use serde_json::json;

    #[test]
    fn formatted_line_is_parsed_by_model_watch() {
        let node = FormattedNode {
            depth: 1,
            role: "button",
            label: Some("Save".into()),
            value: None,
            disabled: false,
            focused: true,
            bounds: Some((120, 48, 80, 28)),
        };
        let line = format_node_line(3, &node);
        assert_eq!(line, "  [3] button \"Save\" focused at (120,48) 80×28");

        let cond = Conditions::from_json(&json!({
            "appears": { "role": "button", "text": "save" }
        }))
        .expect("conditions");
        let fired = check(&cond, "", &line, false);
        assert_eq!(fired.len(), 1);
    }

    #[test]
    fn converts_window_coords_with_sway_origin() {
        let center = window_coords_to_display_center((100, 50), (20, 10, 80, 30), 1.0);
        assert_eq!(center, Some((160, 75, 80, 30)));
        let scaled = window_coords_to_display_center((100, 50), (20, 10, 80, 30), 0.5);
        assert_eq!(scaled, Some((80, 38, 40, 15)));
        assert_eq!(
            window_coords_to_display_center((0, 0), (0, 0, 0, 10), 1.0),
            None
        );
    }

    #[test]
    fn maps_roles_and_identifies_password_fields() {
        assert_eq!(map_atspi_role(43), RoleKind::Named("button"));
        assert_eq!(map_atspi_role(79), RoleKind::Named("textfield")); // ENTRY
        assert_eq!(map_atspi_role(88), RoleKind::Named("link")); // LINK
        assert_eq!(map_atspi_role(91), RoleKind::Named("row")); // TREE_ITEM
        assert_eq!(map_atspi_role(130), RoleKind::Named("checkbox")); // SWITCH
        assert_eq!(map_atspi_role(39), RoleKind::Container("group")); // PANEL
        assert!(is_password_role(40)); // PASSWORD_TEXT
        assert!(!is_password_role(43));
    }

    #[test]
    fn atspi_read_helpers_record_partial_read_and_node_cap() {
        assert_eq!(
            classify_name_read(Ok("Save".into())),
            (Some("Save".into()), TruncationReasons::empty())
        );
        assert_eq!(
            classify_name_read(Ok(String::new())),
            (None, TruncationReasons::empty())
        );
        assert_eq!(
            classify_name_read(Err(())),
            (None, TruncationReasons::PARTIAL_READ)
        );

        let (refs, reasons) = collect_child_refs(vec![
            (":1.2".into(), "/a".into()),
            (String::new(), "/null".into()),
        ]);
        assert_eq!(refs, vec![(":1.2".into(), "/a".into())]);
        assert_eq!(reasons, TruncationReasons::PARTIAL_READ);

        let oversized: Vec<(String, String)> = (0..=ATSPI_CHILD_CAP)
            .map(|i| (":1.2".into(), format!("/n/{i}")))
            .collect();
        let (capped, cap_reasons) = collect_child_refs(oversized);
        assert_eq!(capped.len(), ATSPI_CHILD_CAP);
        assert_eq!(cap_reasons, TruncationReasons::NODE_CAP);

        assert_eq!(
            classify_indexed_child(Ok((String::new(), "/null".into()))),
            (None, TruncationReasons::PARTIAL_READ)
        );
        assert_eq!(
            classify_indexed_child(Err(())),
            (None, TruncationReasons::PARTIAL_READ)
        );
        assert_eq!(
            classify_indexed_child(Ok((":1.2".into(), "/ok".into()))),
            (
                Some((":1.2".into(), "/ok".into())),
                TruncationReasons::empty()
            )
        );
    }
}

#[cfg(test)]
mod reuse {
    use super::*;
    use agent_screen_model::keychord::KeyChord;

    fn stale_reuse(change_title: bool) {
        let mut nums = Numbers::default();
        let field = ("bus", "/field");
        let role = map_atspi_role(79);
        let title = "First chat";
        let at = nums.epoch();
        let n = nums.refresh(vec![field], true)[0];
        let face = role.face(Some("Message"));
        nums.saw(&[(n, face.clone(), None)], Some(title), at);
        let type_text = |nums: &mut Numbers<(&str, &str)>, title: &str| {
            let stamp = nums.stamp(n).unwrap().clone();
            let live = Live {
                face: face.clone(),
                title: Some(title.into()),
            };
            if nums.get(n) != Some(&field) || check_target(nums, n, &stamp, &live).is_err() {
                return false;
            }
            nums.edited(&stamp.edited(&live));
            true
        };
        assert!(type_text(&mut nums, title));
        assert!(type_text(&mut nums, title));
        let live_title = if change_title {
            "Another chat"
        } else {
            nums.sent(key_sent(&[KeyChord::parse("Return").unwrap()]).unwrap());
            title
        };
        assert!(
            !type_text(&mut nums, live_title),
            "accepted a reused text field"
        );
    }

    #[test]
    fn stale_reuse_after_title_change() {
        stale_reuse(true);
    }
    #[test]
    fn stale_reuse_after_return() {
        stale_reuse(false);
    }
}
