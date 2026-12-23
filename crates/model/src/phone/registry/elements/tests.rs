use super::*;
use crate::phone::test_support::{android_phone, owner};
use crate::phone_tree::parse_android_xml;

const ID: &str = "android:pixel";
const BUTTON: &str =
    r#"<node class="Button" resource-id="app:id/ok" text="OK" bounds="[0,0][100,40]"/>"#;

fn attached() -> Phones {
    let mut phones = Phones::default();
    phones.sync(vec![android_phone("pixel", true)]);
    phones.attach(ID, owner("a", "client", 1), None).unwrap();
    phones
}

fn publish(phones: &mut Phones, xml: &str, scope: Scope) -> TreeSnapshot {
    let read = phones.begin_tree_read(ID).unwrap();
    phones
        .publish_tree(read, parse_android_xml(xml).unwrap(), scope)
        .unwrap()
}

fn assert_stale(phones: &Phones, n: usize) {
    assert_eq!(
        phones.resolve_element(ID, None, n),
        Err(ElementError::Stale(n))
    );
}

#[test]
fn retry_keeps_the_view_but_a_returning_owner_gets_fresh_numbers() {
    let mut phones = attached();
    publish(&mut phones, BUTTON, Scope::default());
    let read = phones.begin_tree_read(ID).unwrap();
    phones.attach(ID, owner("a", "client", 2), None).unwrap();
    assert_eq!(
        phones
            .resolve_element(ID, None, 1)
            .unwrap()
            .label
            .as_deref(),
        Some("OK")
    );
    for (session, previous) in [("b", 1), ("a", 2)] {
        phones
            .attach(ID, owner(session, "client", 2), None)
            .unwrap();
        assert_stale(&phones, previous);
        publish(&mut phones, BUTTON, Scope::default());
        assert_stale(&phones, previous);
        assert!(phones.resolve_element(ID, None, previous + 1).is_ok());
    }
    assert_eq!(
        phones.publish_tree(read, PhoneTree::default(), Scope::default()),
        Err(ElementError::Superseded)
    );
}

#[test]
fn detach_unplug_and_missed_discovery_revoke_pending_and_published_reads() {
    for loss in 0..3 {
        let mut phones = attached();
        publish(&mut phones, BUTTON, Scope::default());
        let read = phones.begin_tree_read(ID).unwrap();
        match loss {
            0 => {
                phones.release_connection(1);
            }
            1 => {
                phones.sync(vec![]);
            }
            _ => {
                phones.sync_with_grace(vec![], 3, 1);
            }
        }
        phones.sync(vec![android_phone("pixel", true)]);
        phones.attach(ID, owner("a", "client", 1), None).unwrap();
        assert_stale(&phones, 1);
        assert_eq!(
            phones.publish_tree(read, PhoneTree::default(), Scope::default()),
            Err(ElementError::Superseded)
        );
        publish(&mut phones, BUTTON, Scope::default());
        assert_stale(&phones, 1);
    }
}

#[test]
fn a_later_dump_retires_earlier_reads_and_numbers_even_without_its_root() {
    let mut phones = attached();
    publish(&mut phones, BUTTON, Scope::default());
    publish(&mut phones, &BUTTON.replace("OK", "Next"), Scope::default());
    let slow = phones.begin_tree_read(ID).unwrap();
    let rooted = phones.begin_tree_read(ID).unwrap();
    let scope = Scope {
        root: Some(1),
        max_depth: None,
    };
    let changed = parse_android_xml(&BUTTON.replace("OK", "Delete")).unwrap();
    assert_eq!(
        phones.publish_tree(rooted, changed, scope),
        Err(ElementError::Stale(1))
    );
    assert_stale(&phones, 2);
    assert_eq!(
        phones.publish_tree(slow, PhoneTree::default(), Scope::default()),
        Err(ElementError::Superseded)
    );
    let button = phones.resolve_element(ID, None, 3).unwrap();
    assert_eq!(button.center(), (50.0, 20.0));
}

#[test]
fn refresh_cannot_redirect_a_number_to_the_same_position_or_short_resource_name() {
    let mut phones = attached();
    let dialog = BUTTON
        .replace("app:id", "android:id")
        .replace("<node ", r#"<node package="app.one" "#);
    let other = dialog.replace("app.one", "app.two");
    for (n, xml) in [
        (1, BUTTON.to_string()),
        (2, BUTTON.replace("app:id", "other:id")),
        (3, BUTTON.replace("100,40", "380,40")),
        (4, BUTTON.replace("OK", "Delete")),
        (5, dialog),
        (6, other.clone()),
        (7, other.replace("Button", "ImageButton")),
    ] {
        let snapshot = publish(&mut phones, &xml, Scope::default());
        assert!(snapshot.tree.starts_with(&format!("[{n}] button")));
        assert!(phones.resolve_element(ID, None, n).is_ok());
        for previous in 1..n {
            assert_stale(&phones, previous);
        }
    }
}

#[test]
fn shallow_and_rooted_replies_keep_full_tree_targets_and_public_numbers() {
    let mut phones = attached();
    publish(
        &mut phones,
        &BUTTON.replace("OK", "Old view"),
        Scope::default(),
    );
    let other = BUTTON.replace("app:id/ok", "app:id/outside");
    let xml = format!(
        r#"<node resource-id="app:id/group" text="Group" bounds="[0,0][200,100]">{BUTTON}</node>{other}"#
    );
    let shallow = publish(
        &mut phones,
        &xml,
        Scope {
            root: None,
            max_depth: Some(0),
        },
    );
    assert!(shallow.tree.contains("[3]") && shallow.tree.contains("more inside"));
    let scoped = publish(
        &mut phones,
        &xml,
        Scope {
            root: Some(3),
            max_depth: None,
        },
    );
    assert!(scoped.tree.contains("[2]") && !scoped.tree.contains("[4]"));
    assert!(phones.resolve_element(ID, Some(3), 4).is_ok());
    assert_eq!(
        phones.resolve_element(ID, Some(999), 4),
        Err(ElementError::InvalidRoot(999))
    );
    assert_eq!(
        phones.resolve_element(ID, None, 999),
        Err(ElementError::Missing(999))
    );
    assert_stale(&phones, 1);
}

#[test]
fn any_change_on_screen_retires_every_number_and_an_identical_dump_none() {
    let row = |name: &str| {
        format!(
            r#"<node resource-id="app:id/row" bounds="[0,0][120,60]"><node class="Text" text="{name}" bounds="[0,40][100,60]"/>{BUTTON}</node>"#
        )
    };
    let mut phones = attached();
    publish(&mut phones, &row("Alice"), Scope::default());
    publish(&mut phones, &row("Alice"), Scope::default());
    let button = phones.resolve_element(ID, None, 2).unwrap();
    assert_eq!(button.label.as_deref(), Some("OK"));
    publish(&mut phones, &row("Bob"), Scope::default());
    assert_stale(&phones, 1);
    assert_stale(&phones, 2);
    let button = phones.resolve_element(ID, None, 4).unwrap();
    assert_eq!(button.label.as_deref(), Some("OK"));
}

#[test]
fn truncated_reply_keeps_the_full_dump_and_does_not_recycle_its_numbers() {
    let mut phones = attached();
    publish(&mut phones, BUTTON, Scope::default());
    let snapshot = publish(
        &mut phones,
        &BUTTON.repeat(MAX_ELEMENTS + 1),
        Scope::default(),
    );
    assert!(snapshot.is_truncated());
    assert!(snapshot.tree.starts_with("[2]"));
    let last = MAX_ELEMENTS + 2;
    assert_eq!(
        phones.resolve_element(ID, None, last).unwrap().number,
        Some(last)
    );
    assert_stale(&phones, 1);
}

#[test]
fn takeover_allows_observation_but_interrupts_typing_even_after_hand_back() {
    let mut phones = attached();
    let mut tap = phones.begin_input(ID).unwrap();
    assert!(phones.can_continue_input(&tap));
    let before = phones.begin_tree_read(ID).unwrap();
    phones.begin_takeover(ID);
    assert!(phones.begin_input(ID).is_none());
    phones.finish_input(&mut tap);
    publish(&mut phones, BUTTON, Scope::default());
    let during = phones.begin_tree_read(ID).unwrap();
    phones.end_takeover(ID);
    assert!(!phones.can_continue_input(&tap));
    assert_stale(&phones, 1);
    for read in [before, during] {
        assert_eq!(
            phones.publish_tree(read, PhoneTree::default(), Scope::default()),
            Err(ElementError::Superseded)
        );
    }
}

#[test]
fn input_revokes_pending_reads_and_actions_but_observing_does_not_interrupt_typing() {
    let mut phones = attached();
    publish(&mut phones, BUTTON, Scope::default());
    let before = phones.begin_tree_read(ID).unwrap();
    let mut tap = phones.begin_input(ID).unwrap();
    let [while_sending, during] = [(); 2].map(|()| phones.begin_tree_read(ID).unwrap());
    let refused = |phones: &mut Phones, read| {
        assert_eq!(
            phones.publish_tree(read, PhoneTree::default(), Scope::default()),
            Err(ElementError::Superseded)
        );
        assert_stale(phones, 1);
    };
    refused(&mut phones, while_sending);
    phones.finish_input(&mut tap);
    refused(&mut phones, during);
    refused(&mut phones, before);
    let after = publish(
        &mut phones,
        BUTTON,
        Scope {
            root: Some(1),
            max_depth: None,
        },
    );
    assert!(after.tree.starts_with("[1]"));
    assert!(phones.resolve_element(ID, None, 1).is_ok());
    assert!(phones.can_continue_input(&tap));
    let _other = phones.begin_input(ID).unwrap();
    assert!(!phones.can_continue_input(&tap));
    assert_stale(&phones, 1);
}
