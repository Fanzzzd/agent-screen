//! HID input for `CoreDevice` phones: screenshot points to touchscreen HID
//! space, USB attachment changes, and ASCII to HID keyboard usages.

/// Display orientation for mapping screenshot pixel coordinates into touchscreen HID space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScreenOrientation {
    #[default]
    Portrait,
    LandscapeLeft,
    LandscapeRight,
    PortraitUpsideDown,
}

/// Map a screen coordinate `pt = (x, y)` in screenshot pixels of a `size = (w, h)` frame
/// into `CoreDevice` `mainTouchscreen` normalized `0..=65535` unsigned 16-bit space.
///
/// Out-of-bounds, negative, and non-finite inputs clamp cleanly to `0..=65535`.
pub fn hid_point(pt: (f64, f64), size: (u32, u32), orientation: ScreenOrientation) -> (u16, u16) {
    let w = f64::from(size.0.max(1));
    let h = f64::from(size.1.max(1));
    let u = if pt.0.is_finite() {
        (pt.0 / w).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let v = if pt.1.is_finite() {
        (pt.1 / h).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (hx, hy) = match orientation {
        ScreenOrientation::Portrait => (u, v),
        ScreenOrientation::LandscapeLeft => (1.0 - v, u),
        ScreenOrientation::LandscapeRight => (v, 1.0 - u),
        ScreenOrientation::PortraitUpsideDown => (1.0 - u, 1.0 - v),
    };
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the value is clamped to 0..=u16::MAX before the cast"
    )]
    let to_u16 = |val: f64| -> u16 { (val.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16 };
    (to_u16(hx), to_u16(hy))
}

/// What one discovery pass means for a `CoreDevice` session, from the usbmuxd
/// `DeviceID` its open tunnel runs on (`open`) and the one discovery saw for
/// the phone now (`seen`, `None` when not attached). usbmuxd gives every new
/// attachment a new id, so a replug between two passes shows as a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbChange {
    /// The tunnel's attachment is gone: the session is no longer ready.
    Unplugged,
    /// The phone is attached on a new attachment, or again after the session
    /// lost USB: the session reconnects by itself.
    Replugged,
}

/// Decide [`UsbChange`]. `lost`: the session failed with a lost USB
/// connection and holds no tunnel. `reconnect_due`: enough time passed since
/// the last reconnect discovery started, so a phone that keeps failing is
/// not hammered on every pass.
pub fn usb_change(
    open: Option<u32>,
    seen: Option<u32>,
    lost: bool,
    reconnect_due: bool,
) -> Option<UsbChange> {
    match (open, seen) {
        (Some(_), None) => Some(UsbChange::Unplugged),
        (Some(open), Some(now)) if open != now => Some(UsbChange::Replugged),
        (None, Some(_)) if lost && reconnect_due => Some(UsbChange::Replugged),
        _ => None,
    }
}

/// Map a printable US-ANSI ASCII character (or newline/tab) to `(needs_shift, hid_usage)`
/// on USB HID Keyboard/Keypad Page `0x07`.
///
/// Returns `None` for non-ASCII / control characters so the caller routes them through the
/// `CoreDevice` pasteboard + Cmd+V path instead of HID keystrokes.
pub fn ascii_hid_usage(ch: char) -> Option<(bool, u8)> {
    match ch {
        'a'..='z' => Some((false, 0x04 + (ch as u8 - b'a'))),
        'A'..='Z' => Some((true, 0x04 + (ch as u8 - b'A'))),
        '1'..='9' => Some((false, 0x1E + (ch as u8 - b'1'))),
        '0' => Some((false, 0x27)),
        '\n' | '\r' => Some((false, 0x28)),
        '\t' => Some((false, 0x2B)),
        ' ' => Some((false, 0x2C)),
        '-' => Some((false, 0x2D)),
        '_' => Some((true, 0x2D)),
        '=' => Some((false, 0x2E)),
        '+' => Some((true, 0x2E)),
        '[' => Some((false, 0x2F)),
        '{' => Some((true, 0x2F)),
        ']' => Some((false, 0x30)),
        '}' => Some((true, 0x30)),
        '\\' => Some((false, 0x31)),
        '|' => Some((true, 0x31)),
        ';' => Some((false, 0x33)),
        ':' => Some((true, 0x33)),
        '\'' => Some((false, 0x34)),
        '"' => Some((true, 0x34)),
        '`' => Some((false, 0x35)),
        '~' => Some((true, 0x35)),
        ',' => Some((false, 0x36)),
        '<' => Some((true, 0x36)),
        '.' => Some((false, 0x37)),
        '>' => Some((true, 0x37)),
        '/' => Some((false, 0x38)),
        '?' => Some((true, 0x38)),
        '!' => Some((true, 0x1E)),
        '@' => Some((true, 0x1F)),
        '#' => Some((true, 0x20)),
        '$' => Some((true, 0x21)),
        '%' => Some((true, 0x22)),
        '^' => Some((true, 0x23)),
        '&' => Some((true, 0x24)),
        '*' => Some((true, 0x25)),
        '(' => Some((true, 0x26)),
        ')' => Some((true, 0x27)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hid_point_clamps_and_rotates() {
        let size = (1000, 2000);
        assert_eq!(
            hid_point((0.0, 0.0), size, ScreenOrientation::Portrait),
            (0, 0)
        );
        assert_eq!(
            hid_point((1000.0, 2000.0), size, ScreenOrientation::Portrait),
            (65535, 65535)
        );
        assert_eq!(
            hid_point((500.0, 1000.0), size, ScreenOrientation::Portrait),
            (32768, 32768)
        );
        // Out-of-bounds and NaN/Inf clamp safely.
        assert_eq!(
            hid_point((-50.0, 9999.0), size, ScreenOrientation::Portrait),
            (0, 65535)
        );
        assert_eq!(
            hid_point((f64::NAN, f64::INFINITY), size, ScreenOrientation::Portrait),
            (0, 0)
        );
        assert_eq!(
            hid_point((100.0, 200.0), (0, 0), ScreenOrientation::Portrait),
            (65535, 65535)
        );

        // Rotations map corners orthogonally.
        assert_eq!(
            hid_point((0.0, 0.0), (2000, 1000), ScreenOrientation::LandscapeLeft),
            (65535, 0)
        );
        assert_eq!(
            hid_point(
                (2000.0, 0.0),
                (2000, 1000),
                ScreenOrientation::LandscapeLeft
            ),
            (65535, 65535)
        );
        assert_eq!(
            hid_point((0.0, 0.0), (2000, 1000), ScreenOrientation::LandscapeRight),
            (0, 65535)
        );
        assert_eq!(
            hid_point(
                (0.0, 0.0),
                (1000, 2000),
                ScreenOrientation::PortraitUpsideDown
            ),
            (65535, 65535)
        );
    }

    #[test]
    fn usb_change_follows_the_tunnels_attachment() {
        // Same attachment: nothing to do.
        assert_eq!(usb_change(Some(7), Some(7), false, true), None);
        // Unplugged under an open tunnel.
        assert_eq!(
            usb_change(Some(7), None, false, true),
            Some(UsbChange::Unplugged)
        );
        // Replugged between two passes: new id under the old tunnel.
        assert_eq!(
            usb_change(Some(7), Some(9), false, false),
            Some(UsbChange::Replugged)
        );
        // Back after a lost connection, once per reconnect gap.
        assert_eq!(
            usb_change(None, Some(9), true, true),
            Some(UsbChange::Replugged)
        );
        assert_eq!(usb_change(None, Some(9), true, false), None);
        // Never prepared, or unplugged with no tunnel: discovery's grace
        // and the Viewer decide, not this rule.
        assert_eq!(usb_change(None, Some(9), false, true), None);
        assert_eq!(usb_change(None, None, true, true), None);
    }

    #[test]
    fn ascii_hid_usage_maps_letters_digits_and_rejects_non_ascii() {
        assert_eq!(ascii_hid_usage('a'), Some((false, 0x04)));
        assert_eq!(ascii_hid_usage('Z'), Some((true, 0x1D)));
        assert_eq!(ascii_hid_usage('1'), Some((false, 0x1E)));
        assert_eq!(ascii_hid_usage('0'), Some((false, 0x27)));
        assert_eq!(ascii_hid_usage('@'), Some((true, 0x1F)));
        assert_eq!(ascii_hid_usage('-'), Some((false, 0x2D)));
        assert_eq!(ascii_hid_usage('\n'), Some((false, 0x28)));
        assert_eq!(ascii_hid_usage('深'), None);
        assert_eq!(ascii_hid_usage('\0'), None);
    }
}
