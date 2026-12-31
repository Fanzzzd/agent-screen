use super::*;

#[test]
fn elements_keep_their_numbers_and_new_ones_never_reuse_old_numbers() {
    let mut numbers = Numbers::default();
    assert_eq!(numbers.renumber(vec!["ok", "cancel"]), [0, 1]);
    // A field appears before the buttons; "cancel" goes away.
    assert_eq!(numbers.renumber(vec!["field", "ok"]), [2, 0]);
    assert_eq!(numbers.get(0), Some(&"ok"));
    assert_eq!(numbers.get(1), None);
    assert!(numbers.issued(1));
    assert!(!numbers.issued(3));
    // It comes back as a new element with a new number.
    assert_eq!(numbers.renumber(vec!["ok", "cancel"]), [0, 3]);
}

#[test]
fn partial_reads_preserve_numbers_outside_the_subtree() {
    let mut numbers = Numbers::default();
    assert_eq!(
        numbers.refresh(vec!["window", "sidebar", "messages"], true),
        [0, 1, 2]
    );
    assert_eq!(numbers.refresh(vec!["messages", "card"], false), [2, 3]);
    assert_eq!(numbers.get(1), Some(&"sidebar"));
    // A later shallow read must not discard the card it didn't visit.
    assert_eq!(
        numbers.refresh(vec!["window", "sidebar", "messages"], false),
        [0, 1, 2]
    );
    assert_eq!(numbers.get(3), Some(&"card"));
    // Only a complete window read can establish that an element is gone.
    numbers.refresh(vec!["window", "sidebar", "messages"], true);
    assert_eq!(numbers.get(3), None);
    assert!(numbers.issued(3));
    assert_eq!(numbers.refresh(vec!["messages", "new card"], false), [2, 4]);
}

#[test]
fn menu_items_add_to_the_window() {
    let mut numbers = Numbers::default();
    numbers.renumber(vec!["file"]);
    assert_eq!(numbers.extend(vec!["new", "open"]), [1, 2]);
    assert_eq!(numbers.extend(vec!["new"]), [1]);
    assert_eq!(numbers.get(0), Some(&"file"));
    assert_eq!(numbers.get(2), Some(&"open"));
    assert_eq!(numbers.get(3), None);
}

#[test]
fn relabel_replaces_only_leading_numbers() {
    let tree =
        "[0] window \"Doc\"\n  [1] button \"[2] items\"\nMenu bar:\n[2] menubaritem \"File\"";
    assert_eq!(
        relabel(tree, &[7, 3, 9]),
        "[7] window \"Doc\"\n  [3] button \"[2] items\"\nMenu bar:\n[9] menubaritem \"File\""
    );
}

fn face(role: &str, label: &str) -> Face {
    Face::new(role, None, Some(label), None)
}

const FIELD: Rect = Rect::new(100.0, 700.0, 400.0, 60.0);

/// A chat window: number, role and label of each element.
const CHAT: [(&str, &str); 8] = [
    ("AXWindow", "Chat"),
    ("AXTextArea", "Message"),
    ("AXStaticText", "hi"),
    ("AXRow", "Bob"),
    ("AXButton", "Send"),
    ("AXButton", ""),
    ("AXLink", "Help"),
    ("AXMenuBarItem", "File"),
];
const INPUT: usize = 1;
const TEXT: usize = 2;
const ROW: usize = 3;
const SEND: usize = 4;
const UNNAMED: usize = 5;
const LINK: usize = 6;
const MENU: usize = 7;

fn shown() -> Vec<(usize, Face, Option<Rect>)> {
    CHAT.iter()
        .enumerate()
        .map(|(n, (role, label))| (n, face(role, label), (n == INPUT).then_some(FIELD)))
        .collect()
}

fn read(numbers: &mut Numbers<usize>, title: &str) {
    let at = numbers.epoch();
    numbers.refresh((0..CHAT.len()).collect(), true);
    numbers.saw(&shown(), Some(title), at);
}

fn chat() -> Numbers<usize> {
    let mut numbers = Numbers::default();
    read(&mut numbers, "Alice");
    numbers
}

/// What `check` says of every number while the elements look the same.
fn stale(numbers: &mut Numbers<usize>, title: &str) -> Vec<(usize, Stale)> {
    shown()
        .iter()
        .filter_map(|(n, face, _)| Some((*n, numbers.check(*n, face, Some(title)).err()?)))
        .collect()
}

fn all(but: &[usize], why: Stale) -> Vec<(usize, Stale)> {
    (0..CHAT.len())
        .filter(|n| !but.contains(n))
        .map(|n| (n, why))
        .collect()
}

#[test]
fn an_unchanged_view_keeps_every_number() {
    let mut numbers = chat();
    assert_eq!(stale(&mut numbers, "Alice"), []);
    assert_eq!(stale(&mut numbers, "(2) ● Alice"), []);
}

#[test]
fn another_role_subrole_or_label_is_stale() {
    let mut numbers = chat();
    let mut check = |n, live: Face| numbers.check(n, &live, Some("Alice"));
    assert_eq!(check(SEND, face("AXButton", "Delete")), Err(Stale::Face));
    assert_eq!(check(SEND, face("AXCheckBox", "Send")), Err(Stale::Face));
    assert_eq!(
        check(
            SEND,
            Face::new("AXButton", Some("AXToggle".into()), Some("Send"), None)
        ),
        Err(Stale::Face)
    );
    assert_eq!(
        check(INPUT, face("AXTextArea", "Message Bob")),
        Err(Stale::Face)
    );
    assert_eq!(check(TEXT, face("AXStaticText", "bye")), Ok(()));
    assert_eq!(check(0, face("AXWindow", "Alice")), Ok(()));
}

#[test]
fn a_face_takes_the_title_or_else_the_description() {
    let label = |title, description| Face::new("AXButton", None, title, description).label;
    assert_eq!(label(Some("Send"), Some("Sends")), Some("Send".into()));
    assert_eq!(label(Some(" "), Some("Sends")), Some("Sends".into()));
    assert_eq!(label(Some("\u{200E}Bob\u{200E}"), None), Some("Bob".into()));
    assert_eq!(label(None, None), None);
}

#[test]
fn another_title_makes_all_but_menu_items_stale_for_good() {
    let mut numbers = chat();
    assert_eq!(stale(&mut numbers, "Bob"), all(&[MENU], Stale::View));
    assert_eq!(stale(&mut numbers, "Alice"), all(&[MENU], Stale::View));
    read(&mut numbers, "Alice");
    assert_eq!(stale(&mut numbers, "Alice"), []);
}

#[test]
fn a_partial_read_under_another_title_leaves_the_rest_stale() {
    let mut numbers = chat();
    let at = numbers.epoch();
    numbers.refresh(vec![INPUT], false);
    numbers.saw(&shown()[INPUT..=INPUT], Some("Bob"), at);
    assert_eq!(stale(&mut numbers, "Bob"), all(&[INPUT, MENU], Stale::View));
}

#[test]
fn an_unreadable_title_says_nothing() {
    let mut numbers = chat();
    let live = face("AXTextArea", "Message");
    assert_eq!(numbers.check(INPUT, &live, None), Ok(()));
    // A read without it keeps the last one.
    let at = numbers.epoch();
    numbers.saw(&shown(), None, at);
    assert_eq!(numbers.check(INPUT, &live, Some("Bob")), Err(Stale::View));
}

#[test]
fn navigation_keeps_only_named_controls() {
    let mut numbers = chat();
    numbers.sent(Sent::Navigate);
    assert_eq!(
        stale(&mut numbers, "Alice"),
        all(&[SEND, LINK, MENU], Stale::Input)
    );
    assert_eq!(
        numbers.check(UNNAMED, &face("AXButton", ""), None),
        Err(Stale::Input)
    );
    read(&mut numbers, "Alice");
    assert_eq!(stale(&mut numbers, "Alice"), []);
}

#[test]
fn a_click_in_a_text_field_keeps_that_field() {
    let mut numbers = chat();
    numbers.sent(Sent::Click(FIELD.mid()));
    numbers.sent(Sent::Click(FIELD.mid()));
    assert_eq!(
        stale(&mut numbers, "Alice"),
        all(&[INPUT, SEND, LINK, MENU], Stale::Input)
    );
    numbers.sent(Sent::Click((10.0, 10.0)));
    numbers.sent(Sent::Click(FIELD.mid()));
    assert_eq!(
        stale(&mut numbers, "Alice"),
        all(&[SEND, LINK, MENU], Stale::Input),
        "a field already stale stays so"
    );
}

#[test]
fn scrolling_makes_only_recycled_elements_stale() {
    let mut numbers = chat();
    numbers.sent(Sent::Scroll);
    assert_eq!(
        stale(&mut numbers, "Alice"),
        [(TEXT, Stale::Input), (ROW, Stale::Input)]
    );
}

#[test]
fn input_during_a_walk_counts_as_after_it() {
    let mut numbers = chat();
    let at = numbers.epoch();
    numbers.sent(Sent::Navigate);
    numbers.saw(&shown(), Some("Alice"), at);
    assert_eq!(
        stale(&mut numbers, "Alice"),
        all(&[SEND, LINK, MENU], Stale::Input)
    );
}

#[test]
fn a_click_that_kept_a_field_during_a_walk_still_does() {
    let mut numbers = chat();
    let at = numbers.epoch();
    numbers.sent(Sent::Click(FIELD.mid()));
    numbers.saw(&shown(), Some("Alice"), at);
    assert_eq!(
        stale(&mut numbers, "Alice"),
        all(&[INPUT, SEND, LINK, MENU], Stale::Input)
    );
}

#[test]
fn a_walk_from_before_a_return_borrows_nothing_from_a_newer_one() {
    let mut numbers = chat();
    let older = numbers.epoch();
    numbers.sent(Sent::Navigate);
    let newer = numbers.epoch();
    numbers.saw(&shown(), Some("Alice"), newer);
    assert_eq!(stale(&mut numbers, "Alice"), []);
    // A click between the two ends keeps the field for the newer walk only.
    for click in [false, true] {
        if click {
            numbers.saw(&shown(), Some("Alice"), newer);
            numbers.sent(Sent::Click(FIELD.mid()));
        }
        numbers.saw(&shown(), Some("Alice"), older);
        assert_eq!(
            stale(&mut numbers, "Alice"),
            all(&[SEND, LINK, MENU], Stale::Input),
            "{click}"
        );
    }
}

#[test]
fn two_clicks_that_kept_a_field_during_a_walk_still_do() {
    let mut numbers = chat();
    let at = numbers.epoch();
    numbers.sent(Sent::Click(FIELD.mid()));
    numbers.sent(Sent::Click(FIELD.mid()));
    numbers.saw(&shown(), Some("Alice"), at);
    assert_eq!(
        stale(&mut numbers, "Alice"),
        all(&[INPUT, SEND, LINK, MENU], Stale::Input)
    );
}

#[test]
fn nothing_vouches_for_a_view_while_navigating_input_goes_out() {
    let traffic = Traffic::default();
    let mut numbers = Numbers::on(&traffic);
    read(&mut numbers, "Alice");
    let asked = stamp(&numbers, INPUT);
    let during = all(&[SEND, LINK, MENU], Stale::Input);
    let (first, second) = (traffic.begin(), traffic.begin());
    drop(second);
    assert_eq!(stale(&mut numbers, "Alice"), during);
    assert_eq!(asked.still(), Err(Stale::Input));
    read(&mut numbers, "Alice");
    assert_eq!(stale(&mut numbers, "Alice"), during);
    // The action whose own delivery it is hears of any other one.
    assert_eq!(asked.clone().delivering().still(), Ok(()));
    let other = traffic.begin();
    assert_eq!(asked.clone().delivering().still(), Err(Stale::Input));
    drop(other);
    // Refused before any of it went out, it changed nothing.
    drop(first);
    assert_eq!(stale(&mut numbers, "Alice"), []);
    assert_eq!(asked.still(), Ok(()));
}

#[test]
fn an_epoch_of_forgotten_numbers_is_not_the_future() {
    let mut old = chat();
    for _ in 0..5 {
        old.sent(Sent::Scroll);
    }
    let at = old.epoch();
    let mut numbers = Numbers::default();
    numbers.refresh((0..CHAT.len()).collect(), true);
    numbers.saw(&shown(), Some("Alice"), at);
    numbers.sent(Sent::Navigate);
    assert_eq!(
        stale(&mut numbers, "Alice"),
        all(&[SEND, LINK, MENU], Stale::Input)
    );
}

#[test]
fn a_window_that_left_comes_back_with_no_valid_number() {
    let mut numbers = chat();
    let at = numbers.epoch();
    numbers.left();
    assert_eq!(stale(&mut numbers, "Alice"), all(&[], Stale::View));
    numbers.sent(Sent::Click(FIELD.mid()));
    numbers.saw(&shown(), Some("Alice"), at);
    assert_eq!(stale(&mut numbers, "Alice"), all(&[], Stale::View));
    read(&mut numbers, "Alice");
    assert_eq!(stale(&mut numbers, "Alice"), []);
    assert_eq!(numbers.extend(vec![99]), [CHAT.len()]);
}

#[test]
fn a_number_no_tree_showed_is_unseen() {
    let mut numbers = chat();
    numbers.extend(vec![99]);
    let live = face("AXButton", "New");
    assert_eq!(
        numbers.check(CHAT.len(), &live, Some("Alice")),
        Err(Stale::Unseen)
    );
    // Nor does showing a number no element has.
    let at = numbers.epoch();
    numbers.saw(&[(50, live.clone(), None)], Some("Alice"), at);
    assert_eq!(numbers.check(50, &live, Some("Alice")), Err(Stale::Unseen));
}

#[test]
fn an_edit_adopts_the_title_it_caused() {
    let mut numbers = chat();
    edit(&mut numbers, "Alice (draft)");
    assert_eq!(stale(&mut numbers, "Alice (draft)"), []);
    assert_eq!(stale(&mut numbers, "Alice"), all(&[MENU], Stale::View));
}

/// The app takes an edit of the text area, which leaves its window `title`.
fn edit(numbers: &mut Numbers<usize>, title: &str) {
    let after = stamp(numbers, INPUT).edited(&live(INPUT, title));
    numbers.edited(&after);
}

#[test]
fn an_edit_names_no_view_that_came_after_it() {
    // The app shows another chat while the edit settles, unread or read.
    for read_since in [false, true] {
        let mut numbers = chat();
        let after = stamp(&numbers, INPUT).edited(&live(INPUT, "Alice (draft)"));
        if read_since {
            read(&mut numbers, "Bob");
        }
        numbers.edited(&after);
        let bob = stale(&mut numbers, "Bob");
        let expected = if read_since {
            vec![]
        } else {
            all(&[MENU], Stale::View)
        };
        assert_eq!(bob, expected);
        let draft = stale(&mut numbers, "Alice (draft)");
        assert_eq!(draft, all(&[MENU], Stale::View));
    }
    // Nor one of a display's numbers that were given out anew.
    let after = stamp(&chat(), INPUT).edited(&live(INPUT, "Alice (draft)"));
    let mut numbers = chat();
    numbers.edited(&after);
    assert_eq!(stale(&mut numbers, "Alice"), []);
}

#[test]
fn an_edit_revives_no_stale_number() {
    let mut numbers = chat();
    assert_eq!(stale(&mut numbers, "Bob"), all(&[MENU], Stale::View));
    edit(&mut numbers, "Bob (draft)");
    assert_eq!(
        stale(&mut numbers, "Bob (draft)"),
        all(&[MENU], Stale::View)
    );
    numbers.sent(Sent::Navigate);
    read(&mut numbers, "Bob");
    numbers.sent(Sent::Navigate);
    edit(&mut numbers, "Bob 2");
    assert_eq!(
        stale(&mut numbers, "Bob 2"),
        all(&[SEND, LINK, MENU], Stale::Input)
    );
}

#[test]
fn a_press_navigates_unless_its_control_stays_in_the_view() {
    for role in ["AXButton", "AXCheckBox", "AXRadioButton", "AXPopUpButton"] {
        assert_eq!(face(role, "x").press(), None, "{role}");
    }
    for role in ["AXRow", "AXCell", "AXLink", "AXMenuItem", "AXGroup"] {
        assert_eq!(face(role, "x").press(), Some(Sent::Navigate), "{role}");
    }
    let tab = Face::new("AXRadioButton", Some("AXTabButton".into()), Some("x"), None);
    assert_eq!(tab.press(), Some(Sent::Navigate));
    let maybe_tab = Face::new("AXRadioButton", Some(Face::UNKNOWN.into()), Some("x"), None);
    assert_eq!(maybe_tab.press(), Some(Sent::Navigate));
}

#[test]
fn scrolling_makes_an_element_without_a_role_stale() {
    let mut numbers = Numbers::default();
    numbers.refresh(vec!["row"], true);
    let shown = [(0, face(Face::UNKNOWN, "x"), None)];
    numbers.saw(&shown, None, numbers.epoch());
    let seen = numbers.stamp(0).expect("seen").clone();
    assert_eq!(seen.still(), Ok(()));
    numbers.sent(Sent::Scroll);
    assert_eq!(seen.still(), Err(Stale::Input));
}

fn stamp(numbers: &Numbers<usize>, n: usize) -> Stamp {
    numbers.stamp(n).expect("seen").clone()
}

fn live(n: usize, title: &str) -> Live {
    Live {
        face: shown()[n].1.clone(),
        title: Some(title.into()),
    }
}

#[test]
fn a_waiting_action_compares_its_element_and_title() {
    let numbers = chat();
    let asked = stamp(&numbers, INPUT);
    assert_eq!(asked.check(&live(INPUT, "(1) Alice")), Ok(()));
    assert_eq!(asked.check(&live(INPUT, "Bob")), Err(Stale::View));
    let other = Live {
        face: face("AXTextArea", "Search"),
        title: Some("Alice".into()),
    };
    assert_eq!(asked.check(&other), Err(Stale::Face));
    assert_eq!(stamp(&numbers, MENU).check(&live(MENU, "Bob")), Ok(()));
}

#[test]
fn a_later_read_does_not_vouch_for_an_action_that_waits() {
    let mut numbers = chat();
    let asked = stamp(&numbers, INPUT);
    let button = stamp(&numbers, SEND);
    numbers.sent(Sent::Navigate);
    read(&mut numbers, "Alice");
    // The same text area with the same title and label, in another chat.
    assert_eq!(numbers.check(INPUT, &live(INPUT, "").face, None), Ok(()));
    assert_eq!(asked.check(&live(INPUT, "Alice")), Err(Stale::Input));
    assert_eq!(asked.still(), Err(Stale::Input));
    assert_eq!(button.check(&live(SEND, "Alice")), Ok(()));
    assert_eq!(stamp(&numbers, INPUT).check(&live(INPUT, "Alice")), Ok(()));
}

#[test]
fn a_waiting_action_hears_of_a_title_that_changed_back() {
    let mut numbers = chat();
    let asked = stamp(&numbers, INPUT);
    read(&mut numbers, "Bob");
    read(&mut numbers, "Alice");
    assert_eq!(asked.check(&live(INPUT, "Alice")), Err(Stale::View));
}

#[test]
fn a_waiting_action_is_stale_once_its_window_or_display_is_gone() {
    let mut numbers = chat();
    let asked = stamp(&numbers, SEND);
    numbers.left();
    read(&mut numbers, "Alice");
    assert_eq!(asked.still(), Err(Stale::View));
    let asked = stamp(&numbers, SEND);
    assert_eq!(asked.still(), Ok(()));
    drop(numbers);
    assert_eq!(asked.still(), Err(Stale::View));
}

#[test]
fn a_title_first_read_after_the_element_names_its_view() {
    let mut numbers = Numbers::default();
    let at = numbers.epoch();
    numbers.refresh((0..CHAT.len()).collect(), true);
    numbers.saw(&shown(), None, at);
    assert_eq!(stale(&mut numbers, "Alice"), []);
    assert_eq!(stale(&mut numbers, "Bob"), all(&[MENU], Stale::View));
}

/// A chat read while its window's title couldn't be.
fn untitled() -> Numbers<usize> {
    let mut numbers = Numbers::default();
    numbers.refresh((0..CHAT.len()).collect(), true);
    numbers.saw(&shown(), None, numbers.epoch());
    numbers
}

#[test]
fn the_first_title_read_holds_for_an_action_that_waits() {
    // Read by the call's own check, by the action's own look, or by a
    // later read whose stamps replace the action's.
    let learn: [fn(&mut Numbers<usize>, &Stamp); 3] = [
        |numbers, _| assert_eq!(stale(numbers, "Alice"), []),
        |_, asked| assert_eq!(asked.check(&live(INPUT, "Alice")), Ok(())),
        |numbers, _| read(numbers, "Alice"),
    ];
    for learn in learn {
        let mut numbers = untitled();
        let asked = stamp(&numbers, INPUT);
        learn(&mut numbers, &asked);
        assert_eq!(asked.check(&live(INPUT, "Bob")), Err(Stale::View));
        assert_eq!(asked.check(&live(INPUT, "(1) Alice")), Ok(()));
        assert_eq!(stale(&mut numbers, "Bob"), all(&[MENU], Stale::View));
    }
}

#[test]
fn an_action_goes_on_only_under_the_title_its_own_edit_left() {
    let mut numbers = chat();
    let asked = stamp(&numbers, INPUT);
    let after = asked.clone().edited(&live(INPUT, "Alice (draft)"));
    assert_eq!(after.check(&live(INPUT, "Alice (draft)")), Ok(()));
    assert_eq!(after.check(&live(INPUT, "Bob")), Err(Stale::View));
    // Another action that waits hears of the edit's title as of any other.
    let retitled = asked.check(&live(INPUT, "Alice (draft)"));
    assert_eq!(retitled, Err(Stale::View));
    // No title after the edit, or another element's, leaves the one before.
    let untitled = Live {
        title: None,
        ..live(INPUT, "")
    };
    for other in [untitled, live(SEND, "Bob")] {
        let unread = asked.clone().edited(&other);
        assert_eq!(unread.check(&live(INPUT, "Alice")), Ok(()));
        assert_eq!(unread.check(&live(INPUT, "Bob")), Err(Stale::View));
    }
    numbers.sent(Sent::Navigate);
    let navigated = after.check(&live(INPUT, "Alice (draft)"));
    assert_eq!(navigated, Err(Stale::Input));
}

#[test]
fn an_action_sends_what_its_input_can_do() {
    let button = face("AXButton", "Send");
    let row = face("AXRow", "");
    let sent = |action, face| Sent::of_action(action, face, Some(FIELD));
    assert_eq!(sent("press", &button), None);
    assert_eq!(sent("press", &row), Some(Sent::Navigate));
    for click in ["click", "double_click", "right_click"] {
        assert_eq!(sent(click, &button), Some(Sent::Click(FIELD.mid())));
        assert_eq!(Sent::of_action(click, &button, None), Some(Sent::Navigate));
    }
    assert_eq!(sent("scroll_into_view", &button), Some(Sent::Scroll));
    for edit in ["set_value", "insert_text", "increment", "decrement"] {
        assert_eq!(sent(edit, &button), None);
        assert!(edits(edit));
    }
    for quiet in ["focus", "read_text", "show_menu"] {
        assert_eq!(sent(quiet, &button), None);
        assert!(!edits(quiet));
    }
}

#[test]
fn a_tree_role_maps_to_the_role_its_rules_know() {
    for (ax, roles) in [
        ("AXTextField", &["textfield", "spinner"][..]),
        ("AXTextArea", &["document", "textarea"]),
        ("AXComboBox", &["combobox"]),
        ("AXButton", &["button", "splitbutton"]),
        ("AXCheckBox", &["checkbox"]),
        ("AXRadioButton", &["radiobutton"]),
        ("AXLink", &["link"]),
        ("AXMenuItem", &["menuitem"]),
        ("AXStaticText", &["statictext"]),
        ("AXWindow", &["window"]),
        ("AXRow", &["row", "listitem", "treeitem", "dataitem"]),
        ("AXCell", &["cell"]),
    ] {
        for role in roles {
            let face = Face::from_tree_role(role, Some("Name"));
            assert_eq!(face.role, ax, "{role}");
            assert_eq!(face.subrole.as_deref(), Some(*role));
            assert_eq!(face.label.as_deref(), Some("Name"));
        }
    }
}

#[test]
fn a_tree_role_without_rules_keeps_its_name() {
    for role in ["tab", "slider", "hyperlink", "Button", "AXButton", ""] {
        let face = Face::from_tree_role(role, None);
        assert_eq!(face.role, role);
        assert_eq!(face.subrole.as_deref(), Some(role));
        assert_eq!(face.label, None);
    }
}

#[test]
fn tree_roles_that_share_a_role_still_tell_elements_apart() {
    let face = |role| Face::from_tree_role(role, Some("Total"));
    assert!(face("textfield").matches(&face("textfield")));
    assert!(!face("textfield").matches(&face("spinner")));
    assert!(!face("listitem").matches(&face("treeitem")));
}

#[test]
fn a_tree_label_is_trimmed_and_an_empty_one_is_none() {
    let label = |text| Face::from_tree_role("button", text).label;
    assert_eq!(label(Some("  Send \n")).as_deref(), Some("Send"));
    assert_eq!(label(Some("\u{200e}Send\u{200b}")).as_deref(), Some("Send"));
    assert_eq!(label(Some("Send now")).as_deref(), Some("Send now"));
    for empty in [Some(""), Some("  \t"), Some("\u{200b}"), None] {
        assert_eq!(label(empty), None, "{empty:?}");
    }
}

#[test]
fn finding_one_element_by_name_vouches_for_no_other() {
    let button = |label| face("AXButton", label);
    let mut numbers = Numbers::default();
    numbers.renumber(vec!["row", "send"]);
    let at = numbers.epoch();
    let shown = [(0, button("Bob"), None), (1, button("Send"), None)];
    numbers.saw(&shown, Some("Chat"), at);

    // The app shows Ann in Bob's element by now, and a new button.
    let at = numbers.epoch();
    let new = numbers.found("undo", (button("Undo"), None), None, Some("Chat"), at);
    assert_eq!(new, 2);
    assert_eq!(numbers.check(2, &button("Undo"), Some("Chat")), Ok(()));
    let ann = button("Ann");
    assert_eq!(numbers.check(0, &ann, Some("Chat")), Err(Stale::Face));

    // Ann by name is Ann, while the number the agent has for Bob isn't.
    let named = numbers.found("row", (ann.clone(), None), None, Some("Chat"), at);
    assert_eq!(named, 3);
    assert_eq!(numbers.get(named), Some(&"row"));
    assert_eq!(numbers.check(named, &ann, Some("Chat")), Ok(()));
    assert_eq!(numbers.check(0, &ann, Some("Chat")), Err(Stale::Face));

    // What still is as the agent saw it keeps its number.
    let send = numbers.found("send", (button("Send"), None), None, Some("Chat"), at);
    assert_eq!(send, 1);
    // The next whole read goes back to one number each.
    assert_eq!(numbers.renumber(vec!["row", "send", "undo"]), [0, 1, 2]);
    assert_eq!(numbers.get(named), None);
}

#[test]
fn a_name_the_face_leaves_out_goes_with_a_number_of_its_own() {
    let row = face("AXRow", "");
    let mut numbers = Numbers::default();
    numbers.renumber(vec!["row"]);
    let at = numbers.epoch();
    numbers.saw(&[(0, row.clone(), None)], Some("Tasks"), at);
    let lunch = Some("Lunch".to_string());
    let named = numbers.found("row", (row.clone(), None), lunch, Some("Tasks"), at);
    assert_eq!(named, 1);
    let stamp = numbers.stamp(named).expect("just found").clone();
    assert_eq!(stamp.said(), Some("Lunch"));
    assert_eq!(numbers.stamp(0).and_then(Stamp::said), None);
    let live = Live {
        face: row,
        title: Some("Tasks".into()),
    };
    assert_eq!(stamp.edited(&live).said(), None);
}

#[test]
fn a_title_read_for_a_name_nothing_has_still_ends_the_view() {
    let send = face("AXButton", "Send");
    let mut numbers = Numbers::default();
    numbers.renumber(vec!["send"]);
    let at = numbers.epoch();
    numbers.saw(&[(0, send.clone(), None)], Some("Alice"), at);
    numbers.retitle(Some("Alice"));
    assert_eq!(numbers.check(0, &send, Some("Alice")), Ok(()));
    numbers.retitle(Some("Bob"));
    assert_eq!(numbers.check(0, &send, Some("Alice")), Err(Stale::View));
}
