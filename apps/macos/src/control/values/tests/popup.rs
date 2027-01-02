use super::{Duration, Engine, Fake, PopupFacts, SelectChoice, Typed, VecDeque, run};

/// A native pop-up that shows Apple, then `after`.
fn popup(after: &'static str) -> Fake {
    let mut fake = Fake::new("AXPopUpButton");
    fake.reads = VecDeque::from([Some("Apple"), Some(after)]);
    fake
}

/// A Chromium page's select that shows Apple, then `after`.
fn select(after: &'static str) -> Fake {
    let mut fake = popup(after);
    fake.facts = PopupFacts {
        in_web_page: Some(true),
        engine: Some(Engine::Chromium),
        cocoa: Some(false),
        posts: true,
        shared: false,
        holds_menu: true,
    };
    fake
}

#[test]
fn a_popup_is_chosen_by_typing_and_read_back() {
    let mut fake = popup("Cherry");
    run(&mut fake, "Cherry").unwrap();
    assert_eq!(fake.trace, ["role", "read", "facts", "type", "read"]);
}

#[test]
fn a_native_choice_says_the_app_may_have_acted_on_items_on_the_way() {
    let mut fake = popup("Cherry");
    let note = run(&mut fake, "Cherry").unwrap().unwrap_or_default();
    assert!(note.contains("pop-up's action"), "{note}");
    let mut fake = popup("Banana");
    let error = run(&mut fake, "Cherry").unwrap_err();
    assert!(
        error.message.contains("pop-up's action"),
        "{}",
        error.message
    );
}

#[test]
fn a_pop_up_of_another_toolkit_gets_no_key() {
    for cocoa in [Some(false), None] {
        let mut fake = popup("Cherry");
        fake.facts.cocoa = cocoa;
        assert!(
            run(&mut fake, "Cherry")
                .unwrap_err()
                .message
                .contains("another toolkit")
        );
        assert!(!fake.trace.contains(&"type"));
    }
}

#[test]
fn a_popup_that_shows_the_title_gets_no_key() {
    let mut fake = Fake::new("AXPopUpButton");
    fake.reads = VecDeque::from([Some("1")]);
    run(&mut fake, "1").unwrap();
    assert_eq!(fake.trace, ["role", "read"]);
}

#[test]
fn a_popup_never_gets_an_axvalue_write() {
    let mut fake = popup("Banana");
    let error = run(&mut fake, "Cherry").unwrap_err();
    assert!(
        error.message.contains("shows \"Banana\""),
        "{}",
        error.message
    );
    assert!(!fake.trace.contains(&"set"));
}

#[test]
fn a_popup_title_must_match_exactly() {
    let mut fake = popup("Banana");
    let error = run(&mut fake, "banana").unwrap_err();
    assert!(error.message.contains("case included"), "{}", error.message);
}

#[test]
fn a_native_title_with_a_space_is_typed_up_to_it() {
    let mut fake = popup("Dragon fruit");
    run(&mut fake, "Dragon fruit").unwrap();
    assert_eq!(fake.keys.as_deref(), Some("Dragon"));
    let mut fake = popup("Dragon roll");
    let error = run(&mut fake, "Dragon fruit").unwrap_err();
    assert!(
        error.message.contains("shows \"Dragon roll\""),
        "{}",
        error.message
    );
}

#[test]
fn an_unknown_page_or_shown_value_gets_no_key() {
    let mut fake = popup("Cherry");
    fake.facts.in_web_page = None;
    assert!(
        run(&mut fake, "Cherry")
            .unwrap_err()
            .message
            .contains("another toolkit")
    );
    assert!(!fake.trace.contains(&"type"));
    let mut fake = popup("Cherry");
    fake.reads = VecDeque::from([None, Some("Cherry")]);
    let error = run(&mut fake, "Cherry").unwrap_err();
    assert!(
        error.message.contains("didn't say what"),
        "{}",
        error.message
    );
    assert!(!fake.trace.contains(&"type"));
}

#[test]
fn an_unpiped_chromium_select_is_chosen_by_typing_and_read_back() {
    let mut fake = select("Preview");
    let note = run(&mut fake, "Preview").unwrap().unwrap_or_default();
    assert_eq!(fake.keys.as_deref(), Some("Preview"));
    assert_eq!(
        fake.trace,
        ["role", "read", "facts", "pipe", "type", "read"]
    );
    // Each option shown on the way fires the page's change event.
    assert!(note.contains("change event"), "{note}");
}

#[test]
fn an_unpiped_chromium_select_beside_the_users_window_gets_no_key() {
    let mut fake = select("Preview");
    fake.facts.posts = false;
    fake.facts.shared = true;
    let error = run(&mut fake, "Preview").unwrap_err();
    assert!(
        error.message.contains("set_value again"),
        "{}",
        error.message
    );
    // No focus-then-type advice: type goes to the last field a click
    // picked, not to the select.
    assert!(
        !error.message.contains("computer type"),
        "{}",
        error.message
    );
    assert!(!fake.trace.contains(&"type"));
    // Focus unknown and no window of the user's: refused too.
    let mut fake = select("Preview");
    fake.facts.posts = false;
    let error = run(&mut fake, "Preview").unwrap_err();
    assert!(
        error.message.contains("could not verify"),
        "{}",
        error.message
    );
    assert!(!fake.trace.contains(&"type"));
}

#[test]
fn an_unpiped_chromium_pop_up_button_without_options_gets_no_key() {
    let mut fake = select("Preview");
    fake.facts.holds_menu = false;
    let error = run(&mut fake, "Preview").unwrap_err();
    assert!(error.message.contains("not a select"), "{}", error.message);
    assert!(!fake.trace.contains(&"type"));
}

#[test]
fn an_unpiped_chromium_select_never_gets_a_space() {
    let mut fake = select("Dragon fruit");
    let error = run(&mut fake, "Dragon fruit").unwrap_err();
    assert!(
        error.message.contains("never types one"),
        "{}",
        error.message
    );
    assert!(!fake.trace.contains(&"type"));
}

#[test]
fn a_select_of_another_engine_gets_no_key() {
    let mut fake = select("Cherry");
    fake.facts.engine = Some(Engine::WebKit);
    let error = run(&mut fake, "Cherry").unwrap_err();
    assert!(error.message.contains("in neither"), "{}", error.message);
    assert!(!fake.trace.contains(&"pipe"));
    assert!(!fake.trace.contains(&"type"));
}

#[test]
fn a_reachable_page_without_a_select_there_gets_no_key() {
    let mut fake = select("Cherry");
    fake.page = SelectChoice::NotSelect;
    let error = run(&mut fake, "Cherry").unwrap_err();
    assert!(error.message.contains("no select"), "{}", error.message);
    assert!(!fake.trace.contains(&"type"));
}

#[test]
fn a_web_select_with_a_pipe_is_chosen_without_typing() {
    let mut fake = select("Cherry");
    fake.page = SelectChoice::Chosen;
    run(&mut fake, "Cherry").unwrap();
    assert_eq!(fake.trace, ["role", "read", "facts", "pipe", "read"]);
}

#[test]
fn a_pipe_that_finds_another_select_chooses_nothing() {
    let mut fake = select("Cherry");
    fake.page = SelectChoice::Elsewhere;
    assert!(run(&mut fake, "Cherry").is_err());
    assert!(!fake.trace.contains(&"type"));
}

#[test]
fn a_web_select_without_the_option_says_so() {
    let mut fake = select("Apple");
    fake.page = SelectChoice::Missing {
        shown: "Apple".into(),
        near: Some("Cherry".into()),
    };
    let error = run(&mut fake, "cherry").unwrap_err();
    assert!(
        error.message.contains("differs in case only"),
        "{}",
        error.message
    );
}

#[test]
fn an_unanswered_pipe_is_not_retried_by_typing() {
    let mut fake = select("Apple");
    fake.page = SelectChoice::Unknown("no answer".into());
    let error = run(&mut fake, "Cherry").unwrap_err();
    assert!(error.message.contains("may or may not have run"));
    assert!(!fake.trace.contains(&"type"));
}

#[test]
fn a_repeated_key_may_be_typed_into_a_native_popup() {
    let mut fake = popup("11");
    run(&mut fake, "11").unwrap();
}

#[test]
fn a_takeover_during_the_role_lookup_sends_nothing() {
    for role in ["AXPopUpButton", "AXComboBox", "AXTextField"] {
        let mut fake = Fake::new(role);
        fake.stop_at = Some("role");
        assert_eq!(run(&mut fake, "Cherry").unwrap_err().code, "takeover");
        assert_eq!(fake.trace, ["role"]);
    }
}

#[test]
fn a_takeover_before_the_pipe_sends_nothing() {
    let mut fake = select("Cherry");
    fake.page = SelectChoice::Chosen;
    fake.stop_at = Some("facts");
    assert_eq!(run(&mut fake, "Cherry").unwrap_err().code, "takeover");
    assert!(!fake.trace.contains(&"pipe"));
}

#[test]
fn a_takeover_mid_title_says_what_the_popup_shows() {
    let mut fake = popup("Banana");
    fake.typed = Some(Typed::Stopped(2));
    let error = run(&mut fake, "Cherry").unwrap_err();
    assert_eq!(error.code, "takeover");
    assert!(error.message.contains("after 2 of 6"), "{}", error.message);
    assert!(
        error.message.contains("now shows \"Banana\""),
        "{}",
        error.message
    );
}

#[test]
fn a_front_app_or_an_unmade_key_event_says_how_many_keys_went_in() {
    for (typed, done, why) in [
        (Typed::Fronted(0), 0, "came to the front"),
        (Typed::Fronted(2), 2, "came to the front"),
        (Typed::Unbuilt(1), 1, "couldn't make the next key event"),
    ] {
        let mut fake = popup("Banana");
        fake.typed = Some(typed);
        let message = run(&mut fake, "Blueberry").unwrap_err().message;
        assert!(message.contains(why), "{message}");
        assert!(
            message.contains(&format!("typed {done} of 9 keys")),
            "{message}"
        );
    }
}

#[test]
fn a_focus_move_mid_title_fails_and_says_what_it_shows() {
    let mut fake = popup("Banana");
    fake.typed = Some(Typed::Interrupted(1));
    let error = run(&mut fake, "Blueberry").unwrap_err();
    assert!(
        error.message.contains("took key focus"),
        "{}",
        error.message
    );
    assert!(
        error.message.contains("now shows \"Banana\""),
        "{}",
        error.message
    );
}

#[test]
fn a_late_key_stops_the_title_and_says_what_it_shows() {
    let mut fake = popup("Dra");
    fake.typed = Some(Typed::Slow(3));
    let error = run(&mut fake, "Dragon").unwrap_err();
    assert!(error.message.contains("too late"), "{}", error.message);
    assert!(
        error.message.contains("now shows \"Dra\""),
        "{}",
        error.message
    );
}

#[test]
fn a_takeover_while_the_popup_settles_stops_the_wait() {
    let mut fake = popup("Banana");
    fake.stop_at = Some("pause");
    assert_eq!(run(&mut fake, "Cherry").unwrap_err().code, "takeover");
    assert_eq!(
        fake.trace,
        ["role", "read", "facts", "type", "read", "pause"]
    );
}

#[test]
fn a_hung_popup_gets_a_bounded_wait() {
    let mut fake = popup("Apple");
    run(&mut fake, "Kiwi").unwrap_err();
    assert!(fake.trace.iter().filter(|s| **s == "read").count() <= 101);
}

#[test]
fn an_unsafe_popup_title_sends_nothing() {
    for title in ["", " Cherry", "Cherry\n", "\u{f701}"] {
        let mut fake = Fake::new("AXPopUpButton");
        assert_eq!(run(&mut fake, title).unwrap_err().code, "invalid");
        assert_eq!(fake.trace, ["role"]);
    }
}

#[test]
fn an_unreadable_popup_after_typing_reports_no_readable_value() {
    let mut fake = Fake::new("AXPopUpButton");
    fake.reads = VecDeque::from([Some("Apple"), None]);
    let error = run(&mut fake, "Cherry").unwrap_err();
    assert!(
        error.message.contains("no readable value"),
        "{}",
        error.message
    );
    assert!(!error.message.contains("shows \"\""), "{}", error.message);
    assert!(fake.clock >= Duration::from_millis(600));
}
