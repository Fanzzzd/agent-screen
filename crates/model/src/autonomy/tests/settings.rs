use super::super::*;

#[test]
fn an_unsealed_setting_is_ask_with_every_switch_off_and_the_users_apps_kept() {
    let raw = r#"{"mode":"auto","protected":["com.example.bank"," ",7],"yoloEnded":null,"allowUserDisplays":true,"unrestricted":true}"#;
    let setting = Setting::unsealed(Some(raw));
    assert_eq!(setting.mode(), Mode::Ask);
    assert!(!setting.user_displays && !setting.unrestricted);
    assert_eq!(
        setting.protected.iter().collect::<Vec<_>>(),
        ["com.example.bank"]
    );
    for raw in [
        None,
        Some("not json"),
        Some(r#"{"protected":"x"}"#),
        Some("[]"),
    ] {
        assert_eq!(Setting::unsealed(raw), Setting::default(), "{raw:?}");
    }
}

#[test]
fn an_unsealed_yolo_record_never_loads_as_yolo() {
    let raw = r#"{"mode":"yolo","allowUserDisplays":true,"unrestricted":true,"protected":["com.example.bank"]}"#;
    let setting = Setting::unsealed(Some(raw));
    assert_eq!(setting.mode(), Mode::Ask);
    assert!(!setting.user_displays && !setting.unrestricted);
    assert_eq!(
        setting.protected.iter().collect::<Vec<_>>(),
        ["com.example.bank"]
    );
}

#[test]
fn the_client_app_of_any_session_is_protected() {
    let clients: BTreeSet<String> = ["com.mitchellh.ghostty".to_string()].into();
    let none = BTreeSet::new();
    assert!(protected(Some("com.mitchellh.ghostty"), &clients, &none));
    assert!(!protected(Some("com.mitchellh.ghostty"), &none, &none));
    let added: BTreeSet<String> = ["com.example.bank".to_string()].into();
    assert!(protected(Some("com.example.bank"), &none, &added));
    assert!(protected(Some("com.apple.systempreferences"), &none, &none));
    assert!(!protected(None, &clients, &added));
    assert!(!protected(Some("com.apple.Safari"), &clients, &added));
}

#[test]
fn protected_prefixes_cover_1password_builds() {
    let none = BTreeSet::new();
    for id in ["com.1password.1password", "com.agilebits.onepassword7"] {
        assert!(protected(Some(id), &none, &none), "{id}");
    }
    assert!(!protected(Some("com.1passwordx"), &none, &none));
}

#[test]
fn yolo_is_stored_and_survives_a_restart() {
    let mut s = Setting::default();
    s.choose(Mode::Auto);
    s.choose(Mode::Yolo);
    let text = s.to_json().to_string();
    assert_eq!(s.to_json()["mode"], "yolo");
    assert!(s.to_json().get("yoloEnded").is_none(), "{text}");
    assert_eq!(Setting::from_json(&text), s);
    assert_eq!(Setting::from_json(&text).mode(), Mode::Yolo);
}

#[test]
fn a_record_with_the_old_yolo_ended_field_still_loads() {
    for text in [
        r#"{"mode":"auto","protected":["com.example.bank"],"yoloEnded":"restarted"}"#,
        r#"{"mode":"auto","protected":["com.example.bank"],"yoloEnded":null}"#,
        r#"{"mode":"auto","protected":["com.example.bank"],"yoloEnded":"later"}"#,
    ] {
        let s = Setting::from_json(text);
        assert_eq!(s.mode(), Mode::Auto, "{text}");
        assert!(s.protected.contains("com.example.bank"), "{text}");
    }
}

#[test]
fn unknown_modes_load_as_ask() {
    for text in [
        r#"{"mode":"turbo","protected":["com.example.bank"]}"#,
        r#"{"mode":"YOLO","protected":[]}"#,
        r#"{"mode":7,"protected":[]}"#,
        r#"{"protected":[]}"#,
    ] {
        assert_eq!(Setting::from_json(text), Setting::default(), "{text}");
    }
}

#[test]
fn unreadable_json_loads_as_ask() {
    for text in ["", "{", "null", "[1,2]", "\"auto\""] {
        assert_eq!(Setting::from_json(text), Setting::default(), "{text}");
    }
}

#[test]
fn stop_returns_to_ask_from_auto_and_from_yolo() {
    for mode in [Mode::Auto, Mode::Yolo] {
        let mut s = Setting::default();
        s.choose(mode);
        s.stop();
        assert_eq!(s.mode(), Mode::Ask);
        let loaded = Setting::from_json(&s.to_json().to_string());
        assert_eq!(loaded.mode(), Mode::Ask);
    }
}

#[test]
fn a_kept_window_is_released_by_the_users_own_handover_and_by_closing() {
    let mut kept = Kept::default();
    kept.keep(7);
    kept.keep(8);
    kept.keep(9);
    assert!(kept.contains(7));
    assert!(kept.release(7));
    assert!(!kept.contains(7));
    kept.closed(8);
    assert!(!kept.contains(8));
    kept.retain_open(&BTreeSet::new());
    assert!(!kept.contains(9));
    assert_eq!(kept.ids().count(), 0);
}

#[test]
fn the_stop_chord_is_control_option_command_period_only() {
    let chord = FLAG_CONTROL | FLAG_OPTION | FLAG_COMMAND;
    assert!(stop_chord(PERIOD_KEYCODE, chord));
    // Caps Lock and the numeric-pad bit don't count.
    assert!(stop_chord(
        PERIOD_KEYCODE,
        chord | 0x0001_0000 | 0x0020_0000
    ));
    assert!(!stop_chord(PERIOD_KEYCODE, chord | FLAG_SHIFT));
    assert!(!stop_chord(PERIOD_KEYCODE, FLAG_CONTROL | FLAG_COMMAND));
    assert!(!stop_chord(PERIOD_KEYCODE, FLAG_COMMAND));
    assert!(!stop_chord(43, chord));
}

#[test]
fn modes_read_and_write_their_names() {
    for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
        assert_eq!(Mode::parse(mode.as_str()), Some(mode));
    }
}

#[test]
fn a_damaged_protected_list_fails_closed() {
    let ok = Setting::from_json(r#"{"mode":"auto","protected":["com.example.bank"," "]}"#);
    assert_eq!(ok.mode(), Mode::Auto);
    assert_eq!(ok.protected.len(), 1);
    for text in [
        r#"{"mode":"auto","protected":"com.example.bank"}"#,
        r#"{"mode":"auto","protected":["com.example.bank",7]}"#,
        r#"{"mode":"auto","protected":null}"#,
        r#"{"mode":"auto","protected":{"a":1}}"#,
        r#"{"mode":"auto"}"#,
        r#"{"mode":"auto","yoloEnded":null}"#,
        r#"{"mode":"yolo","allowUserDisplays":true}"#,
        r#"["auto"]"#,
        "{\"mode\":\"auto\"",
        r#"{"mode":"yolo"}"#,
        r#"{"mode":"AUTO"}"#,
    ] {
        let s = Setting::from_json(text);
        assert_eq!(s.mode(), Mode::Ask, "{text}");
        assert!(s.protected.is_empty(), "{text}");
    }
}

#[test]
fn a_protected_app_keeps_ask_in_every_mode() {
    for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
        assert_eq!(for_target(mode, true), Mode::Ask);
        assert_eq!(for_target(mode, false), mode);
    }
}

#[test]
fn user_displays_and_unrestricted_persist_and_fail_closed() {
    let mut s = Setting::default();
    s.choose(Mode::Auto);
    s.set_user_displays(true);
    s.set_unrestricted(true);
    let json = s.to_json();
    assert_eq!(json.get("allowUserDisplays"), Some(&json!(true)));
    assert!(json.get("userDisplays").is_none());
    assert_eq!(json.get("unrestricted"), Some(&json!(true)));
    assert!(json.get("unrestrictedEnded").is_none());
    let loaded = Setting::from_json(&json.to_string());
    assert_eq!(loaded.mode(), Mode::Auto);
    assert!(loaded.user_displays);
    // No restrictions survives a restart, in Ask too.
    assert!(loaded.unrestricted);
    let ask =
        Setting::from_json(r#"{"mode":"ask","protected":[],"yoloEnded":null,"unrestricted":true}"#);
    assert!(ask.unrestricted);
    // Legacy settings files may contain `unrestrictedEnded`, which is ignored.
    let ended = Setting::from_json(
        r#"{"mode":"auto","protected":[],"yoloEnded":null,"unrestrictedEnded":"locked"}"#,
    );
    assert_eq!(ended.mode(), Mode::Auto);
    assert!(!ended.unrestricted);
    // Legacy key `userDisplays` is still read.
    let legacy_key = Setting::from_json(
        r#"{"mode":"auto","protected":[],"yoloEnded":null,"userDisplays":true}"#,
    );
    assert!(legacy_key.user_displays);
    // Legacy files without the new fields load with both false.
    let legacy = Setting::from_json(r#"{"mode":"auto","protected":[],"yoloEnded":null}"#);
    assert_eq!(legacy.mode(), Mode::Auto);
    assert!(!legacy.user_displays);
    assert!(!legacy.unrestricted);
    // Malformed boolean or unknown mode fails closed across all fields.
    for bad in [
        r#"{"mode":"auto","protected":[],"yoloEnded":null,"allowUserDisplays":"yes"}"#,
        r#"{"mode":"auto","protected":[],"yoloEnded":null,"userDisplays":"yes"}"#,
        r#"{"mode":"auto","protected":[],"yoloEnded":null,"unrestricted":1}"#,
        r#"{"mode":"turbo","protected":[],"yoloEnded":null,"allowUserDisplays":true,"unrestricted":true}"#,
    ] {
        let loaded = Setting::from_json(bad);
        assert_eq!(loaded, Setting::default(), "{bad}");
    }
    // A whole YOLO record keeps both switches; one without `protected`
    // loads as Ask with both off.
    let yolo_file = Setting::from_json(
        r#"{"mode":"yolo","protected":[],"allowUserDisplays":true,"unrestricted":true}"#,
    );
    assert_eq!(yolo_file.mode(), Mode::Yolo);
    assert!(yolo_file.user_displays && yolo_file.unrestricted);
    let partial =
        Setting::from_json(r#"{"mode":"yolo","allowUserDisplays":true,"unrestricted":true}"#);
    assert_eq!(partial, Setting::default());
}

#[test]
fn unrestricted_stays_on_until_the_user_turns_it_off() {
    let mut s = Setting::default();
    s.choose(Mode::Yolo);
    s.set_unrestricted(true);
    // A restart keeps both.
    let saved = Setting::from_json(&s.to_json().to_string());
    assert_eq!(saved.mode(), Mode::Yolo);
    assert!(saved.unrestricted);
    // Stop leaves it on: Ask still stops input on its own.
    s.stop();
    assert_eq!(s.mode(), Mode::Ask);
    assert!(s.unrestricted);
    // A restart keeps it.
    assert!(Setting::from_json(&s.to_json().to_string()).unrestricted);
    // Only the user turns it off.
    s.set_unrestricted(false);
    assert!(!s.unrestricted);
    assert!(!Setting::from_json(&s.to_json().to_string()).unrestricted);
}
