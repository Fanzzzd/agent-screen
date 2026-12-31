//! Buttons that the user holds while an app has to stop seeing one as down. Real input lets
//! this process take the front, which would disturb other tests in it.
use super::super::attach::tests::{front_window, go_to, with_front};
use super::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{KEYEVENTF_KEYUP, keybd_event};
use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;

#[test]
fn a_button_the_user_holds_in_another_app_is_cleared() {
    const F24: u8 = 0x87;
    /// Lets go of the key at the end.
    struct Pressed;
    impl Drop for Pressed {
        fn drop(&mut self) {
            // SAFETY: lets go of a key that no app uses.
            unsafe { keybd_event(F24, 0, KEYEVENTF_KEYUP, 0) };
        }
    }
    with_front(|| {
        let users = front_window();
        go_to(users, || in_front(thread_of(users)));
        // SAFETY: presses a key that no app uses.
        unsafe { keybd_event(F24, 0, 0, 0) };
        let pressed = Pressed;
        while !is_down(F24.into()) {
            std::thread::yield_now();
        }
        let (made, window) = channel();
        let (end, ends) = channel::<()>();
        let app = std::thread::spawn(move || {
            let hwnd = front_window();
            made.send(hwnd as usize).unwrap();
            ends.recv().ok();
        });
        let other = window.recv().unwrap();
        let stays = |window: usize| {
            std::thread::spawn(move || {
                let hwnd = window as HWND;
                let attached = Attached::to(hwnd).unwrap();
                let shown = Shown {
                    window,
                    thread: thread_of(hwnd),
                    display: ScreenRect::new(0, 0, 1, 1),
                    vk: F24.into(),
                };
                let key = usize::from(F24);
                assert!(edit_key_state(&attached, |keys| keys[key] |= 0x80));
                assert!(shown.clear(&attached));
                let mut down = false;
                assert!(edit_key_state(&attached, |keys| {
                    down = keys[key] & 0x80 != 0;
                    keys[key] &= 0x7F;
                }));
                down
            })
            .join()
            .unwrap()
        };
        // Neither window shows, and only one shares its keys with the user.
        assert!(!stays(other));
        assert!(stays(users as usize));
        drop((pressed, end));
        app.join().unwrap();
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(users) };
    });
}
