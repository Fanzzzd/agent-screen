//! Primary monitor work-area query and deterministic placement geometry for
//! the main desktop window (centered, clamped to work area) and the floating
//! non-activating approval popup (bottom-right above the Windows taskbar).
//!
//! Layer rule: `win/` never reaches up into `core/`, `control/`, `ui/`, or `cli`.

/// Primary monitor work area excluding the Windows taskbar, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkArea {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WorkArea {
    /// Work area width in pixels (clamped to zero).
    pub const fn width(self) -> i32 {
        let w = self.right.saturating_sub(self.left);
        if w > 0 { w } else { 0 }
    }

    /// Work area height in pixels (clamped to zero).
    pub const fn height(self) -> i32 {
        let h = self.bottom.saturating_sub(self.top);
        if h > 0 { h } else { 0 }
    }
}

/// Top-left origin and dimensions of a window in desktop pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Compute a centered main window rectangle that fits cleanly inside `work`
/// (even on compact 800×600 displays) with comfortable margin around edges.
pub const fn compute_main_window_rect(work: Option<WorkArea>) -> WindowRect {
    const TARGET_W: i32 = 980;
    const TARGET_H: i32 = 660;
    const MARGIN: i32 = 24;

    let Some(area) = work else {
        return WindowRect {
            x: 120,
            y: 80,
            width: TARGET_W,
            height: TARGET_H,
        };
    };
    let avail_w = area.width().saturating_sub(MARGIN * 2);
    let avail_h = area.height().saturating_sub(MARGIN * 2);
    let width = if avail_w > 0 && avail_w < TARGET_W {
        avail_w
    } else {
        TARGET_W
    };
    let height = if avail_h > 0 && avail_h < TARGET_H {
        avail_h
    } else {
        TARGET_H
    };
    let x = area.left + area.width().saturating_sub(width) / 2;
    let y = area.top + area.height().saturating_sub(height) / 2;
    WindowRect {
        x,
        y,
        width,
        height,
    }
}

/// Anchor a floating non-activating card near the bottom-right corner above the
/// Windows taskbar (matching native notification ergonomics).
pub const fn compute_popup_rect(work: Option<WorkArea>, width: i32, height: i32) -> WindowRect {
    const INSET: i32 = 16;
    let Some(area) = work else {
        return WindowRect {
            x: 40,
            y: 40,
            width,
            height,
        };
    };
    let w = if area.width() > INSET * 2 && width > area.width() - INSET * 2 {
        area.width() - INSET * 2
    } else {
        width
    };
    let h = if area.height() > INSET * 2 && height > area.height() - INSET * 2 {
        area.height() - INSET * 2
    } else {
        height
    };
    let right_x = area.right.saturating_sub(w + INSET);
    let bottom_y = area.bottom.saturating_sub(h + INSET);
    let x = if right_x < area.left + INSET {
        area.left + INSET
    } else {
        right_x
    };
    let y = if bottom_y < area.top + INSET {
        area.top + INSET
    } else {
        bottom_y
    };
    WindowRect {
        x,
        y,
        width: w,
        height: h,
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "value is explicitly clamped to i32::MIN..=i32::MAX before cast"
)]
const fn scale_coord(v: i32, eff_dpi: i64) -> i32 {
    let scaled = (v as i64 * 96) / eff_dpi;
    if scaled > i32::MAX as i64 {
        i32::MAX
    } else if scaled < i32::MIN as i64 {
        i32::MIN
    } else {
        scaled as i32
    }
}

/// Convert a physical-pixel Win32 work-area rectangle into GPUI logical pixels
/// at `dpi` (where 96 DPI = 100% scale, 144 DPI = 150%, 192 DPI = 200%).
pub const fn scale_physical_work_area(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    dpi: u32,
) -> Option<WorkArea> {
    if right <= left || bottom <= top {
        return None;
    }
    let eff_dpi = if dpi == 0 { 96_i64 } else { dpi as i64 };
    let area = WorkArea {
        left: scale_coord(left, eff_dpi),
        top: scale_coord(top, eff_dpi),
        right: scale_coord(right, eff_dpi),
        bottom: scale_coord(bottom, eff_dpi),
    };
    if area.right > area.left && area.bottom > area.top {
        Some(area)
    } else {
        None
    }
}

/// Query the primary monitor work area (excluding the taskbar) on Windows in
/// logical pixels matching GPUI's coordinate space.
#[cfg(windows)]
pub fn primary_work_area() -> Option<WorkArea> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, LOGPIXELSX, ReleaseDC};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETWORKAREA, SystemParametersInfoW};

    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `SystemParametersInfoW(SPI_GETWORKAREA)` writes into a valid `RECT` pointer.
    let ok =
        unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut rect).cast::<c_void>(), 0) };
    if ok == 0 {
        return None;
    }
    // SAFETY: Passing null HWND retrieves the primary display DC; released immediately below.
    let dpi = unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        if hdc.is_null() {
            96
        } else {
            let px = GetDeviceCaps(hdc, i32::try_from(LOGPIXELSX).unwrap_or(88));
            ReleaseDC(std::ptr::null_mut(), hdc);
            u32::try_from(px).unwrap_or(96)
        }
    };
    scale_physical_work_area(rect.left, rect.top, rect.right, rect.bottom, dpi)
}

#[cfg(not(windows))]
pub fn primary_work_area() -> Option<WorkArea> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_window_centers_and_clamps_to_compact_work_area() {
        let large = compute_main_window_rect(Some(WorkArea {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        }));
        assert_eq!(large.width, 980);
        assert_eq!(large.height, 660);
        assert_eq!(large.x, 470);
        assert_eq!(large.y, 186);

        let compact = compute_main_window_rect(Some(WorkArea {
            left: 0,
            top: 0,
            right: 800,
            bottom: 552,
        }));
        assert_eq!(compact.width, 752);
        assert_eq!(compact.height, 504);
        assert_eq!(compact.x, 24);
        assert_eq!(compact.y, 24);
    }

    #[test]
    fn popup_anchors_bottom_right_above_taskbar() {
        let rect = compute_popup_rect(
            Some(WorkArea {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1032,
            }),
            392,
            290,
        );
        assert_eq!(rect.width, 392);
        assert_eq!(rect.height, 290);
        assert_eq!(rect.x, 1920 - 392 - 16);
        assert_eq!(rect.y, 1032 - 290 - 16);

        let compact = compute_popup_rect(
            Some(WorkArea {
                left: 0,
                top: 0,
                right: 800,
                bottom: 552,
            }),
            392,
            290,
        );
        assert_eq!(compact.x, 800 - 392 - 16);
        assert_eq!(compact.y, 552 - 290 - 16);
    }

    #[test]
    fn physical_work_area_scales_to_logical_pixels_for_hidpi() {
        // 1920x1032 physical at 150% (144 DPI) -> 1280x688 logical.
        let hidpi_150 = scale_physical_work_area(0, 0, 1920, 1032, 144).expect("valid 150% rect");
        assert_eq!(
            hidpi_150,
            WorkArea {
                left: 0,
                top: 0,
                right: 1280,
                bottom: 688,
            }
        );
        let popup = compute_popup_rect(Some(hidpi_150), 392, 290);
        assert_eq!(popup.x, 1280 - 392 - 16);
        assert_eq!(popup.y, 688 - 290 - 16);

        // 3840x2064 physical at 200% (192 DPI) -> 1920x1032 logical.
        let hidpi_200 = scale_physical_work_area(0, 0, 3840, 2064, 192).expect("valid 200% rect");
        assert_eq!(hidpi_200.width(), 1920);
        assert_eq!(hidpi_200.height(), 1032);

        // Zero DPI falls back to 96 DPI (100% scale).
        let fallback = scale_physical_work_area(0, 0, 800, 552, 0).expect("fallback dpi");
        assert_eq!(fallback.width(), 800);
        assert_eq!(fallback.height(), 552);
    }
}
