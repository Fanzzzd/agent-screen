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
    assert!((scale - 3.0).abs() < f64::EPSILON);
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

#[test]
fn rejects_truncated_xml_and_invalid_ios_scale() {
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

    let valid_ios = r#"<AppiumAUT><XCUIElementTypeButton label="OK" x="10" y="20" width="50" height="30" visible="true" enabled="true"/></AppiumAUT>"#;
    for bad_scale in [0.0, -2.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(
            parse_ios_xml(valid_ios, bad_scale).is_err(),
            "accepted bad scale: {bad_scale}"
        );
    }
}
