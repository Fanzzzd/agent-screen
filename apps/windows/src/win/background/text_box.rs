//! Classic text boxes, which take whole texts by message.
use super::parts::while_ready;
use super::reach::{contains, own_control, still_ready};
use super::win_impl::{FRESH, FRESH_TRIES, ask, ask_with, live};
use super::{Start, Step};
use crate::win::windows::{WindowError, read_class_name};
use std::time::Instant;
use windows_sys::Win32::Foundation::{HWND, LPARAM, TRUE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GWL_STYLE, GetWindowLongW, IsWindowVisible, WM_GETTEXTLENGTH, WM_NULL,
};
use windows_sys::core::BOOL;

pub(super) const EM_SETSEL: u32 = 0x00B1;
pub(super) const EM_REPLACESEL: u32 = 0x00C2;
pub(super) const EM_GETSEL: u32 = 0x00B0;
pub(super) const EM_GETLIMITTEXT: u32 = 0x00D5;
pub(super) const EM_GETLINECOUNT: u32 = 0x00BA;
pub(super) const EM_LINEINDEX: u32 = 0x00BB;
pub(super) const EM_LINELENGTH: u32 = 0x00C1;
const EM_GETPASSWORDCHAR: u32 = 0x00D2;
pub(super) const ES_PASSWORD: i32 = 0x0020;

/// A text box, and the control that an agent named, which is or contains it.
#[derive(Clone, Copy)]
pub(in crate::win) struct TextBox {
    pub(super) named: u64,
    pub(super) field: u64,
    /// It may hold a password.
    pub(super) unrestricted: bool,
}

impl TextBox {
    /// Whether the named control still has this box, which must not have turned into a
    /// password field.
    fn still_named(self, raw: u64) -> Result<(), WindowError> {
        let (named, field) = (own_control(raw, self.named)?, own_control(raw, self.field)?);
        if !contains(named, field) {
            return Err(WindowError::MovedAway(raw));
        }
        // SAFETY: reads the style of a window handle.
        let style = unsafe { GetWindowLongW(field, GWL_STYLE) };
        if !self.unrestricted && style & ES_PASSWORD != 0 {
            return Err(self.holds_a_password());
        }
        Ok(())
    }

    fn holds_a_password(self) -> WindowError {
        if self.named == self.field {
            WindowError::Refused(
                "cannot modify a password field while restrictions are active".into(),
            )
        } else {
            contains_a_password()
        }
    }
}

fn contains_a_password() -> WindowError {
    WindowError::Refused("this control contains a password field; act on that field itself".into())
}

/// Whether the text box `field` hides what it holds.
fn hides_text(field: HWND) -> Option<bool> {
    let hides = ask(field, EM_GETPASSWORDCHAR, 0)?;
    // SAFETY: reads the style of a window handle.
    Some(hides != 0 || unsafe { GetWindowLongW(field, GWL_STYLE) } & ES_PASSWORD != 0)
}

/// The text box that `control` is, or the only one inside it. Refused when one inside may
/// hold a password. The control itself may when `unrestricted`.
pub(in crate::win) fn text_box_in(
    control: u64,
    unrestricted: bool,
) -> Result<Option<TextBox>, WindowError> {
    let hwnd = live(control)?;
    let is_box = |at: &HWND| {
        let class = read_class_name(*at).to_ascii_lowercase();
        // SAFETY: reads the state of a window handle.
        class.contains("edit") && unsafe { IsWindowVisible(*at) } != 0
    };
    if is_box(&hwnd) {
        return Ok(Some(TextBox {
            named: control,
            field: control,
            unrestricted,
        }));
    }
    let mut inside: Vec<HWND> = Vec::new();
    // SAFETY: `add` gets the vector that outlives the call.
    unsafe {
        EnumChildWindows(hwnd, Some(add), (&raw mut inside) as LPARAM);
    }
    inside.retain(is_box);
    for at in &inside {
        if hides_text(*at).ok_or(WindowError::Unresponsive(control))? {
            return Err(contains_a_password());
        }
    }
    Ok(match inside[..] {
        [only] => Some(TextBox {
            named: control,
            field: only as usize as u64,
            unrestricted: false,
        }),
        _ => None,
    })
}

unsafe extern "system" fn add(hwnd: HWND, list: LPARAM) -> BOOL {
    // SAFETY: `text_box_in` passes its vector.
    unsafe { (*(list as *mut Vec<HWND>)).push(hwnd) };
    TRUE
}

/// Replace or extend what a classic text box holds.
pub(in crate::win) fn write_text(
    raw: u64,
    text_box: TextBox,
    text: &str,
    replace: bool,
    start: Start<'_>,
) -> Result<(), WindowError> {
    let control = text_box.field;
    let hwnd = own_control(raw, control)?;
    let tell = |msg, wparam, lparam| {
        ask_with(hwnd, msg, wparam, lparam).ok_or(WindowError::Unresponsive(control))
    };
    tell(WM_NULL, 0, 0)?;
    let ready = || {
        still_ready(raw, live(raw)?, hwnd)?;
        text_box.still_named(raw)
    };
    let goes_on = |step| {
        let starts = || start(step).then_some(());
        while_ready(ready, || starts().ok_or(WindowError::Unresponsive(control)))
    };
    let allowed = |step| {
        if !text_box.unrestricted && hides_text(hwnd).ok_or(WindowError::Unresponsive(control))? {
            return Err(text_box.holds_a_password());
        }
        goes_on(step)
    };
    let lines = text.replace("\r\n", "\n").replace('\n', "\r\n");
    let wide: Vec<u16> = lines.encode_utf16().chain([0]).collect();
    // The box cuts off what is past its limit, as it does for what a user types. A window that
    // does not know the message answers 0.
    let fits = || {
        let held = if replace {
            0
        } else {
            tell(WM_GETTEXTLENGTH, 0, 0)?.cast_unsigned()
        };
        let limit = tell(EM_GETLIMITTEXT, 0, 0)?.cast_unsigned();
        if limit != 0 && held + wide.len() - 1 > limit {
            return Err(WindowError::Refused(format!(
                "this control takes at most {limit} characters, so nothing was written"
            )));
        }
        Ok(())
    };
    let selection = || {
        // A place past 16 bits does not fit the answer. Windows fills the numbers with whatever
        // is there for a window that does not know the message, so they come second.
        let both = tell(EM_GETSEL, 0, 0)?.to_le_bytes();
        let mut from = u32::from(u16::from_le_bytes([both[0], both[1]]));
        let mut to = u32::from(u16::from_le_bytes([both[2], both[3]]));
        if (from, to) == (0xFFFF, 0xFFFF) {
            let into = (&raw mut from as usize, &raw mut to as LPARAM);
            tell(EM_GETSEL, into.0, into.1)?;
        }
        Ok::<_, WindowError>((from as usize, to as usize))
    };
    // The place after the last character. Rich text boxes count a line end as one place there,
    // and as two characters in the length of the text.
    let end = || {
        let line = tell(EM_GETLINECOUNT, 0, 0)?
            .cast_unsigned()
            .saturating_sub(1);
        let begins = tell(EM_LINEINDEX, line, 0)?.cast_unsigned();
        let length = tell(EM_LINELENGTH, begins, 0)?.cast_unsigned();
        Ok::<_, WindowError>(begins.saturating_add(length))
    };
    // Whether the text still goes where it belongs, and fits there.
    let lands = || {
        let (end, selected) = (end()?, selection()?);
        // All of a rich text box includes the end of its last line.
        let whole = |(from, to)| from == 0 && (to == end || to == end + 1);
        if !if replace {
            whole(selected)
        } else {
            selected == (end, end)
        } {
            return Err(WindowError::Refused(
                "the text or its selection changed meanwhile, so nothing was written; read it, then try again"
                    .into(),
            ));
        }
        fits()
    };
    allowed(Step::Check)?;
    fits()?;
    let (from, to) = if replace {
        (0, -1)
    } else {
        let end = end()?;
        (end, end.cast_signed())
    };
    allowed(Step::Act)?;
    tell(EM_SETSEL, from, to)?;
    let still_lands = || {
        for _ in 0..FRESH_TRIES {
            // The app may change the text during this.
            allowed(Step::Act)?;
            let asked = Instant::now();
            lands()?;
            // The user may have taken over during each answer.
            goes_on(Step::Write)?;
            if asked.elapsed() < FRESH {
                return Ok(());
            }
        }
        Err(WindowError::Unresponsive(control))
    };
    still_lands()?;
    // Windows copies the text into the other process.
    tell(EM_REPLACESEL, 1, wide.as_ptr() as LPARAM)?;
    Ok(())
}
