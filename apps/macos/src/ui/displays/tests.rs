//! Unit tests for the Displays Window's previews, lines and map fit.

use super::live_tiles;
use super::map::{CANVAS, FIT_MARGIN, Fit};
use super::previews::{PREVIEWS, made_up};
use super::text::hidden_line;
use agent_screen_model::arrangement::Side;
use agent_screen_model::display_drag::Draft;
use agent_screen_model::inventory::Class;
use agent_screen_model::model::Rect;
use agent_screen_model::uc::{self, Diagnosis};

#[test]
fn every_preview_has_made_up_data_and_the_intended_diagnosis() {
    crate::i18n::set_for_test(crate::i18n::Lang::En);
    let first = |s: &str| made_up(s).unwrap().diagnoses[0].clone();
    assert!(matches!(first("displays-ok"), Diagnosis::OnUser { .. }));
    assert!(matches!(
        first("displays-multi"),
        Diagnosis::OnUser {
            display: 3,
            side: Some(Side::Right),
            ..
        }
    ));
    assert_eq!(
        uc::recommended_side(&made_up("displays-multi").unwrap().diagnoses),
        Some(Side::Left)
    );
    assert!(matches!(
        first("displays-closet-link"),
        Diagnosis::OnHidden {
            class: Class::Closet,
            ..
        }
    ));
    assert!(matches!(
        first("displays-agent-link"),
        Diagnosis::OnHidden {
            class: Class::Ours,
            ..
        }
    ));
    assert!(matches!(
        first("displays-offline-link"),
        Diagnosis::EndpointOffline { .. }
    ));
    assert_eq!(first("displays-edge-held").park_instead(), Some(Side::Left));
    assert_eq!(first("displays-mirror"), Diagnosis::NoLink);
    assert_eq!(
        made_up("displays-mirror")
            .unwrap()
            .inventory
            .ui_tiles()
            .len(),
        2
    );
    for surface in PREVIEWS {
        assert!(made_up(surface).is_some(), "{surface}");
    }
    assert!(made_up("displays").is_none());
}

#[test]
fn the_multi_preview_is_a_valid_arrangement_of_three() {
    let s = made_up("displays-multi").unwrap();
    let (tiles, main) = live_tiles(&s.inventory);
    assert_eq!(tiles.len(), 3);
    assert_eq!(main, Some(1));
    assert!(agent_screen_model::display_drag::valid(&tiles));
    let draft = Draft::new(tiles, main);
    assert!(draft.arrangeable());
    assert!(!draft.changed());
}

#[test]
fn the_hidden_line_names_what_it_leaves_out() {
    crate::i18n::set_for_test(crate::i18n::Lang::En);
    let s = made_up("displays-closet-link").unwrap();
    assert_eq!(
        hidden_line(&s.inventory).as_deref(),
        Some("4 Agent Displays and AeroSpace's hidden display are not shown")
    );
    let mirror = made_up("displays-mirror").unwrap();
    assert_eq!(hidden_line(&mirror.inventory), None);
}

#[test]
fn fit_maps_a_canvas_point_back_to_the_global_point() {
    let fit = Fit::new(&[Rect::new(-2560., -323., 6208., 1440.)], CANVAS);
    let (x, y, _, _) = fit.place(&Rect::new(0., 0., 100., 100.));
    let back = fit.unplace((x - 1.5, y - 1.5));
    assert!((back.0).abs() < 0.01 && (back.1).abs() < 0.01, "{back:?}");
}

#[test]
fn a_dragged_tiles_shadow_fits_in_the_maps_margin() {
    // The map's well clips its tiles; a tile at its resting place keeps
    // its whole shadow inside.
    let extent = agent_screen_model::elevation::CARD.extent();
    assert!(extent.iter().all(|&side| side <= FIT_MARGIN), "{extent:?}");
}
