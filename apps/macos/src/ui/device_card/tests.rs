use super::*;

#[test]
fn card_height_grows_with_rows_and_caps_at_max() {
    let base = height(0, 0, 0, false, false);
    let one_removed = height(1, 0, 0, false, false);
    let one_each = height(1, 1, 0, false, false);
    let with_mesh = height(1, 1, 2, false, false);
    let with_error = height(1, 1, 2, false, true);
    let with_offline = height(1, 1, 2, true, true);
    assert!(one_removed > base);
    assert!(one_each > one_removed);
    assert!(with_mesh > one_each);
    assert!(with_error > with_mesh);
    assert!(with_offline > with_error);
    assert_eq!(
        height(MAX_ROWS, 0, 0, false, false),
        height(MAX_ROWS + 5, 0, 0, false, false)
    );
    assert_eq!(
        height(0, 0, MAX_MESH_SUGGESTIONS, false, false),
        height(0, 0, MAX_MESH_SUGGESTIONS + 5, false, false)
    );
}
