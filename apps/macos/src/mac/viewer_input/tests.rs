use super::{
    Down, State,
    ime_bridge::caret_on_image,
    release::{DroppedKey, apply_layout_plan, apply_show_plan, plan_release_after_takeover},
};
use crate::model::Rect;
type FakeForwarder = u32;
#[test]
#[expect(clippy::float_cmp, reason = "exact float equality in geometry test")]
fn a_caret_on_the_display_lands_on_its_image() {
    // A 1280x900 display shown at half size, 20 pt in and 60 pt down.
    let display = Rect::new(4288.0, -2340.0, 1280.0, 900.0);
    let image = [20.0, 60.0, 640.0, 450.0];
    let caret = Rect::new(4288.0 + 100.0, -2340.0 + 200.0, 2.0, 20.0);
    assert_eq!(
        caret_on_image(caret, display, image),
        [70.0, 160.0, 1.0, 10.0]
    );
}
#[test]
fn switching_displays_preserves_repeat_and_modifier_cleanup() {
    let mut s: State<FakeForwarder> = State::default();
    let _ = apply_show_plan(&mut s, Some((10, 100)), &[]);
    // Key 49 was sent Raw earlier; a queued repeat KeyDown must NOT delete
    // Down::Raw before release_downs runs. Key 50 was also sent Raw and has
    // a queued KeyUp with flags; key 56 has a queued FlagsChanged.
    s.downs.insert(49, Down::Raw);
    s.downs.insert(50, Down::Raw);
    let dropped = [
        DroppedKey::KeyDown(49),
        DroppedKey::KeyDown(51),
        DroppedKey::KeyUp(50, 0x20000),
        DroppedKey::FlagsChanged(56),
    ];

    let plan = apply_show_plan(&mut s, Some((20, 200)), &dropped);

    assert!(plan.key_ups.contains(&(10, 100, 49, 0)));
    assert!(plan.key_ups.contains(&(10, 100, 50, 0x20000)));
    assert!(!plan.key_ups.iter().any(|(_, _, code, _)| *code == 51));
    assert_eq!(plan.flags_changed, Some((100, 56)));
    assert_eq!(s.display, Some((20, 200)));
    assert_eq!(s.downs.get(&49), Some(&Down::UpSent));
    assert_eq!(s.downs.get(&50), None);
    assert_eq!(s.downs.get(&51), Some(&Down::Kept));
}

#[test]
fn closing_viewer_releases_keys() {
    let mut s: State<FakeForwarder> = State {
        display: Some((10, 100)),
        ..Default::default()
    };
    s.downs.insert(12, Down::Raw);

    let plan = apply_show_plan(&mut s, None, &[]);

    assert_eq!(plan.key_ups, vec![(10, 100, 12, 0)]);
    assert!(s.display.is_none());
}
#[test]
fn only_the_shown_display_releases_keys_once() {
    let mut s = State {
        display: Some((10, 100)),
        ..State::default()
    };
    s.downs.insert(12, Down::Raw);
    assert!(plan_release_after_takeover(&mut s, 20).is_none());
    assert_eq!(
        plan_release_after_takeover(&mut s, 10).unwrap().key_ups,
        vec![(10, 100, 12, 0)]
    );
    s.downs.insert(12, Down::Raw);
    for blocked in [true, true, false] {
        let (changed, plan) = apply_layout_plan(&mut s, None, blocked, &[]);
        assert_eq!(plan.key_ups.len(), usize::from(changed));
    }
}
