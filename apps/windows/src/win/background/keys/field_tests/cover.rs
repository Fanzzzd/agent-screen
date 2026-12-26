//! Another window that comes over the first field.
use super::super::super::reach::tests::{show_over, show_real};
use super::*;
use std::cell::RefCell;

/// A window over the field, until this drops.
struct Cover(HWND);

impl Drop for Cover {
    fn drop(&mut self) {
        show_real();
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(self.0) };
    }
}

thread_local! {
    static COVER: RefCell<Option<Cover>> = const { RefCell::new(None) };
}

/// Another window comes over the field.
pub(super) fn is_covered(field: HWND) {
    let cover = window_there();
    COVER.set(Some(Cover(cover)));
    over_all(cover);
    if window_over(IN_FIRST) != cover {
        // Windows keeps something above every window here, so the app has to be told.
        show_over(IN_FIRST, cover);
    }
    let windows = [("cover", cover), ("field", field)];
    assert_eq!(window_over(IN_FIRST), cover, "{}", scene(&windows));
}

/// Take away what came over the field.
pub(super) fn uncover() {
    COVER.take();
}
