use super::*;
use crate::keychord::KeyChord;
use crate::numbers::Sent;

fn direct(action: DirectAction) -> Option<Sent> {
    direct_plan(Some(1), action, false).sent()
}

#[test]
fn a_loan_with_the_pointer_says_where_it_clicked_or_that_it_navigated() {
    assert_eq!(
        click_plan(1, None, 1, "left_click", "Notes").sent(),
        Some(Sent::Click((300.0, 250.0)))
    );
    assert_eq!(
        direct_click(1, (4.0, 5.0), false).sent(),
        Some(Sent::Click((4.0, 5.0)))
    );
    assert_eq!(plan(1.0).sent(), Some(Sent::Navigate));
    assert_eq!(menu_item(1, "Notes").sent(), Some(Sent::Navigate));
    let at = (1.0, 1.0);
    assert_eq!(
        direct(DirectAction::Scroll {
            at,
            delta: (0.0, 1.0),
            flags: 0
        }),
        Some(Sent::Scroll)
    );
    assert_eq!(direct(DirectAction::Move { at, flags: 0 }), None);
    assert_eq!(
        direct(DirectAction::Drag {
            from: at,
            to: (9.0, 9.0),
            button: crate::real_click::Button::Left,
            flags: 0,
        }),
        Some(Sent::Navigate)
    );
}

#[test]
fn direct_keys_navigate_as_their_chords_do() {
    let chord = |keys: &str| KeyChord::parse(keys).unwrap();
    let key = |keys: &[&str]| {
        direct(DirectAction::Key {
            chords: keys.iter().map(|k| chord(k)).collect(),
            label: String::new(),
        })
    };
    let hold = |keys: &str| {
        direct(DirectAction::HoldKey {
            chord: chord(keys),
            duration_ms: 100,
            label: String::new(),
        })
    };
    let text = |text: &str| direct(DirectAction::Type { text: text.into() });
    assert_eq!(key(&["a", "Left"]), None);
    assert_eq!(key(&["a", "Return"]), Some(Sent::Navigate));
    assert_eq!(hold("Left"), None);
    assert_eq!(hold("Down"), Some(Sent::Navigate));
    assert_eq!(text("hello"), None);
    assert_eq!(text("hello\n"), Some(Sent::Navigate));
}
