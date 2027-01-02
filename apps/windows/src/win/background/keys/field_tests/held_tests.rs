//! A press goes with the control that it holds.
use super::super::super::owner::tests::owners;
use super::*;

#[test]
fn a_held_control_that_moves_to_another_window_is_held_there() {
    let [first, second] = [front_window(), front_window()];
    let (button, press) = (MouseButton::Left, Press::next());
    let field = own_window_in(first);
    let gesture = Gesture::of(first as u64, press);
    gesture.begin().unwrap();
    let window = field as usize;
    let hold = (Hold::Client { window, button }, owners(first, field));
    gesture.hold(&Began::default(), hold, None).unwrap();
    for top in [first, second] {
        // SAFETY: the windows belong to this thread.
        unsafe {
            SetWindowLongW(field, GWL_STYLE, WS_CHILD.cast_signed());
            SetParent(field, top);
        }
        assert_eq!(held_in(first as u64, press), Some(top as u64));
    }
    assert_eq!(held_in(first as u64, Press::next()), None);
    // Its release is still on the way.
    gesture
        .end(&Began::default(), |_| {
            assert_eq!(held_in(first as u64, press), Some(second as u64));
            Ok(())
        })
        .unwrap();
    assert_eq!(held_in(first as u64, press), None);
    for hwnd in [first, second] {
        // SAFETY: as above.
        unsafe { DestroyWindow(hwnd) };
    }
}
