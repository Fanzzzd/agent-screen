use super::*;

#[test]
fn card_height_grows_with_rows_and_caps_at_max() {
    let base = height(0, 0, 0, false, false);
    let one_candidate = height(1, 0, 0, false, false);
    let one_each = height(1, 1, 0, false, false);
    let with_mesh = height(1, 1, 2, true, false);
    let with_error = height(1, 1, 2, true, true);
    // Two lines a row and one line of text, as the card draws them.
    assert!((one_each - one_candidate - (16. + 6. + 54. + 6.)).abs() < 0.01);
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
