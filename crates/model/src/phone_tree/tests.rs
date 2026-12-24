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
    assert!(text.contains(
        "[1] text_field \"Search & browse\" (clickable, editable, focused) #search_box [40,120,860,220]"
    ));
    assert!(text.contains("[2] button \"Send message\" (clickable) #btn_send [880,120,1040,220]"));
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
fn only_the_top_hierarchy_tag_is_a_wrapper() {
    let empty = parse_android_xml("<hierarchy rotation=\"0\"/>").unwrap();
    assert!(empty.roots.is_empty() && empty.total_numbered == 0);

    let xml =
        "<hierarchy><node class=\"hierarchy\" text=\"Tree\" bounds=\"[0,0][9,9]\"/></hierarchy>";
    let tree = parse_android_xml(xml).unwrap();
    assert_eq!(tree.total_numbered, 1);
    assert_eq!(tree.roots[0].number, Some(1));
    assert_eq!(tree.roots[0].label.as_deref(), Some("Tree"));
}

#[test]
fn rejects_truncated_xml() {
    for bad in [
        "no tags at all",
        "<?xml version=\"1.0\"",
        "<!-- unterminated comment",
        "<hierarchy><node text=\"OK\"",
        "<hierarchy><node text=\"OK\" /></hierarchy",
        "<hierarchy><node text=\"OK\" />",
        "<hierarchy><node></hierarchy>",
        "<hierarchy><node /></hierarchy></extra>",
        "</bogus>",
    ] {
        assert!(parse_android_xml(bad).is_err(), "accepted bad XML: {bad}");
    }

    let deep = format!("{}{}", "<node>".repeat(300), "</node>".repeat(300));
    assert!(
        parse_android_xml(&deep).is_err(),
        "accepted unbounded XML nesting"
    );
}

#[test]
fn format_snapshot_reports_completeness_across_line_limits_and_max_depth() {
    let xml = r#"<?xml version='1.0' encoding='UTF-8'?>
<hierarchy rotation="0">
  <node index="0" text="Toolbar" class="android.widget.LinearLayout" bounds="[0,0][1080,200]" clickable="false" enabled="true">
    <node index="0" text="Back" class="android.widget.Button" bounds="[20,20][180,120]" clickable="true" enabled="true" />
    <node index="1" text="Save" class="android.widget.Button" bounds="[880,20][1060,120]" clickable="true" enabled="true" />
    <node index="2" text="" class="android.view.View" bounds="[0,0][1080,200]" clickable="false" enabled="true" />
  </node>
</hierarchy>"#;
    let tree = parse_android_xml(xml).unwrap();
    // 3 meaningful lines: Toolbar, Back, Save (trailing empty wrapper collapses).
    let below = tree.format_snapshot(None, None, 10).unwrap();
    assert_eq!(below.completeness, Completeness::Complete);
    assert!(!below.tree.contains("... truncated"));

    let exact = tree.format_snapshot(None, None, 3).unwrap();
    assert_eq!(exact.completeness, Completeness::Complete);
    assert!(!exact.tree.contains("... truncated"));

    let above = tree.format_snapshot(None, None, 2).unwrap();
    assert_eq!(
        above.completeness,
        Completeness::Truncated(TruncationReasons::NODE_CAP)
    );
    assert!(above.tree.contains("... truncated at 2 lines"));

    // Explicit max_depth stays Complete within its requested scope.
    let shallow = tree.format_snapshot(None, Some(0), 10).unwrap();
    assert_eq!(shallow.completeness, Completeness::Complete);
    assert!(shallow.tree.contains("(more inside)"));
}
