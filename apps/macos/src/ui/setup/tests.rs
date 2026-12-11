//! Unit tests for the Settings window's state helpers.

use super::*;
use agent_screen_mcp::install::State;
use agent_screen_model::arrangement::ParkMode;

#[test]
fn an_unreadable_config_says_why_unless_a_connect_failed() {
    let bad = State::InvalidConfig("expected a value at line 4".into());
    assert_eq!(
        row_error(&bad, None).as_deref(),
        Some("expected a value at line 4")
    );
    assert_eq!(
        row_error(&bad, Some("denied".into())).as_deref(),
        Some("denied")
    );
    assert_eq!(row_error(&State::NotConnected, None), None);
}

#[test]
fn stock_aerospace_counts_as_not_set_up() {
    assert!(aerospace_unset(Some(Ignoring::Available)));
    assert!(aerospace_unset(Some(Ignoring::Unsupported)));
    assert!(!aerospace_unset(Some(Ignoring::Yes)));
    assert!(!aerospace_unset(None));
}

#[test]
fn the_side_line_names_the_side_and_warns_only_for_a_manual_conflict() {
    crate::i18n::set_for_test(crate::i18n::Lang::En);
    let auto_left = ParkSetting {
        mode: ParkMode::Auto,
        side: Side::Left,
    };
    assert_eq!(
        park_detail(auto_left, Some(Side::Left)),
        (
            "Auto: left, away from the Mac linked on the right".to_string(),
            false
        )
    );
    assert!(!park_detail(ParkSetting::default(), None).1);
    let manual_right = ParkSetting {
        mode: ParkMode::Manual,
        side: Side::Right,
    };
    let (text, warn) = park_detail(manual_right, Some(Side::Left));
    assert!(warn && text.contains("linked on the right"), "{text}");
    assert!(!park_detail(manual_right, Some(Side::Right)).1);
    assert!(!park_detail(manual_right, None).1);
}

#[test]
fn each_state_has_its_pill() {
    assert_eq!(pill_of(&State::Connected, true), Pill::Live);
    assert_eq!(pill_of(&State::Connected, false), Pill::Configured);
    // A session counts only while the config runs this copy.
    let stale = State::StalePath("/Volumes/x".into());
    assert_eq!(pill_of(&stale, true), Pill::Stale);
    assert_eq!(pill_of(&State::NotConnected, true), Pill::NotConnected);
    assert_eq!(
        pill_of(&State::InvalidConfig("x".into()), false),
        Pill::Invalid
    );
}

#[test]
fn the_mixed_preview_shows_every_state() {
    let rows = preview_rows("setup-agents-mixed");
    for pill in [
        Pill::Live,
        Pill::Configured,
        Pill::Stale,
        Pill::NotConnected,
        Pill::Invalid,
    ] {
        assert!(rows.iter().any(|r| r.pill == pill), "{pill:?}");
    }
    assert!(rows.len() > 5);
    assert!(
        rows.iter()
            .all(|r| agent_screen_mcp::install::client(r.id).is_some())
    );
}
