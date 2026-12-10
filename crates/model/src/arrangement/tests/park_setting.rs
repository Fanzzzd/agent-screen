use crate::arrangement::{ParkChoice, ParkMode, ParkSetting, Side};

#[test]
fn no_file_or_no_mode_reads_as_auto() {
    assert_eq!(ParkSetting::parse(None), ParkSetting::default());
    assert_eq!(ParkSetting::default().mode, ParkMode::Auto);
    assert_eq!(ParkSetting::default().side, Side::Right);
    // As 0.1.49 wrote it: a side, no mode.
    assert_eq!(
        ParkSetting::parse(Some(r#"{"side":"left"}"#)),
        ParkSetting {
            mode: ParkMode::Auto,
            side: Side::Left
        }
    );
    assert_eq!(
        ParkSetting::parse(Some(r#"{"side":"left","mode":"manual"}"#)),
        ParkSetting {
            mode: ParkMode::Manual,
            side: Side::Left
        }
    );
    // Unknown values and broken files fall back.
    assert_eq!(
        ParkSetting::parse(Some(r#"{"side":"up","mode":"later"}"#)),
        ParkSetting::default()
    );
    assert_eq!(ParkSetting::parse(Some("{")), ParkSetting::default());
}

#[test]
fn the_file_always_names_the_side_in_effect() {
    // AeroSpace's ClosetSide.swift reads `side` alone: "left", else right.
    let auto_left = ParkSetting {
        mode: ParkMode::Auto,
        side: Side::Left,
    };
    let text = auto_left.to_json();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["side"], "left");
    assert_eq!(v["mode"], "auto");
    assert_eq!(ParkSetting::parse(Some(&text)), auto_left);
}

#[test]
fn auto_follows_the_peer_and_manual_never_moves() {
    let auto = ParkSetting::default();
    assert_eq!(auto.follow(Some(Side::Left)), Some(Side::Left));
    assert_eq!(auto.follow(Some(Side::Right)), None);
    assert_eq!(auto.follow(None), None);
    let manual = ParkSetting {
        mode: ParkMode::Manual,
        side: Side::Right,
    };
    assert_eq!(manual.follow(Some(Side::Left)), None);
    assert_eq!(manual.conflict(Some(Side::Left)), Some(Side::Left));
    assert_eq!(manual.conflict(Some(Side::Right)), None);
    assert_eq!(manual.conflict(None), None);
    assert_eq!(auto.conflict(Some(Side::Left)), None);
}

#[test]
fn choosing_sets_the_mode_and_the_side() {
    let manual_left = ParkSetting {
        mode: ParkMode::Manual,
        side: Side::Left,
    };
    assert_eq!(manual_left.choice(), ParkChoice::Side(Side::Left));
    let auto = manual_left.chosen(ParkChoice::Auto, None);
    assert_eq!(auto.mode, ParkMode::Auto);
    assert_eq!(auto.side, Side::Left, "no peer: the side stays");
    assert_eq!(
        manual_left.chosen(ParkChoice::Auto, Some(Side::Right)).side,
        Side::Right
    );
    assert_eq!(
        auto.chosen(ParkChoice::Side(Side::Right), Some(Side::Left)),
        ParkSetting {
            mode: ParkMode::Manual,
            side: Side::Right
        }
    );
    for choice in ParkChoice::ALL {
        assert_eq!(ParkChoice::parse(choice.as_str()), Some(choice));
    }
    assert_eq!(ParkChoice::parse("middle"), None);
}
