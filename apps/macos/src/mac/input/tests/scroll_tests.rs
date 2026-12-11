use super::super::stamping::scroll_event;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags};

#[test]
fn reported_scroll_amounts_reach_unposted_event_fields_without_clamping() {
    for amount in [3, 60, 200, 400, 800] {
        let event = scroll_event(
            None,
            (100.0, 100.0),
            (0.0, -f64::from(amount)),
            false,
            0,
            0,
            CGEventFlags::empty(),
        )
        .unwrap();
        let read = |field| CGEvent::integer_value_field(Some(&event), field);
        assert_eq!(
            read(CGEventField::ScrollWheelEventDeltaAxis1),
            -i64::from(amount)
        );
        assert_eq!(
            read(CGEventField::ScrollWheelEventPointDeltaAxis1),
            -i64::from(amount) * 10
        );
        assert_eq!(
            read(CGEventField::ScrollWheelEventFixedPtDeltaAxis1),
            -i64::from(amount) * 65536
        );
        assert_eq!(read(CGEventField::ScrollWheelEventDeltaAxis2), 0);
        assert_eq!(read(CGEventField::ScrollWheelEventIsContinuous), 0);
    }
}
