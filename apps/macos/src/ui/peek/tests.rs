//! Unit tests for Peek's card sizing.

use super::*;

#[test]
fn empty_peek_gives_room_for_both_add_tiles() {
    let (width, _, tile) = Peek::size(0, &[], 1424.0);
    assert_eq!(tile, TILE_WIDTH);
    assert_eq!(width, f64::from(PADDING * 2. + WIDE_ADD));
}

#[test]
fn a_few_displays_get_full_size_tiles() {
    let (width, _, tile) = Peek::size(3, &[], 1424.0);
    assert_eq!(tile, TILE_WIDTH);
    assert_eq!(width, 20. + 3. * 218. + 44.);
}

#[test]
fn many_displays_shrink_their_tiles_to_fit() {
    // Seven full-size tiles need 1590 pt on a 1424 pt screen.
    let (width, height, tile) = Peek::size(7, &[], 1424.0);
    assert!((MIN_TILE..TILE_WIDTH).contains(&tile));
    assert!(width <= 1424.0 + 0.5);
    assert!(height < f64::from(PADDING * 2. + THUMB_HEIGHT + LABEL_HEIGHT));
}

#[test]
fn tiles_stop_shrinking_at_the_minimum() {
    let (_, _, tile) = Peek::size(30, &[], 1424.0);
    assert_eq!(tile, MIN_TILE);
}

#[test]
fn closing_a_display_leads_to_the_one_beside_it() {
    assert_eq!(beside(&[1, 2, 3], 1), Some(2));
    assert_eq!(beside(&[1, 2, 3], 2), Some(3));
    assert_eq!(beside(&[1, 2, 3], 3), Some(2));
    assert_eq!(beside(&[1], 1), None);
    assert_eq!(beside(&[1], 2), None);
}
