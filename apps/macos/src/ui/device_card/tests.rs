use super::*;

#[test]
fn card_height_grows_with_rows_and_caps_at_max() {
    let base = height(0, 0, 0, false, false);
    let one_candidate = height(1, 0, 0, false, false);
    let one_each = height(1, 1, 0, false, false);
    let with_mesh = height(1, 1, 2, true, false);
    let with_error = height(1, 1, 2, true, true);
    let with_network = height(1, 1, 0, true, false);
    assert!(one_candidate > base);
    assert!(one_each > one_candidate);
    assert!(with_mesh > one_each);
    assert!(with_error > with_mesh);
    assert!(with_network > one_each && with_network < with_mesh);
    assert_eq!(
        height(MAX_ROWS, 0, 0, false, false),
        height(MAX_ROWS + 5, 0, 0, false, false)
    );
    assert_eq!(
        height(0, 0, MAX_MESH_SUGGESTIONS, true, false),
        height(0, 0, MAX_MESH_SUGGESTIONS + 5, true, false)
    );
}

#[test]
fn clamped_height_fits_compact_display_and_respects_floor() {
    let tall = height(MAX_ROWS, MAX_ROWS, MAX_MESH_SUGGESTIONS, true, true);
    assert!(tall > 800.0);
    // 800 pt visible height with 16 pt margin -> 784 pt max.
    assert_eq!(clamped_height(tall, 784.0), 784.0);
    // Shorter cards keep their natural height.
    let compact = height(0, 1, 0, false, false);
    assert!(compact < 784.0);
    assert_eq!(clamped_height(compact, 784.0), compact);
    // Very tiny max_height floors the cap at MIN_HEIGHT.
    assert_eq!(clamped_height(tall, 180.0), MIN_HEIGHT);
    assert_eq!(clamped_height(260.0, 180.0), 260.0);
}
