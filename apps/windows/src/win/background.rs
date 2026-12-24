//! Background input: messages posted to the window a user would hit, never `SendInput`.
//!
//! Nothing here moves the cursor. An app may still bring itself to the front when it gets
//! input; then the window the user works in goes back in front, unless the user switched or
//! Windows refuses. Title bars and scroll bars run modal loops that follow the real cursor,
//! so their presses become the window command or move they stand for.

pub use crate::win::delivery::Began;
use crate::win::windows::{KeyChord, MouseButton, WindowError};
use std::sync::atomic::{AtomicU64, Ordering};

/// What an element action asks permission for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// To go on, before anything changes.
    Check,
    /// To make its next change, right away.
    Act,
    /// To write what fits the text that was read since the last question. Asking the app anything
    /// here would let it change that text.
    Write,
    /// To press a button, which the action holds until it lets go.
    Press(Press),
    /// The button of the last `Press` is up. The answer does not matter.
    LetGo,
}

/// Asked before each step of an element action. Nothing more happens once it says no.
pub type Start<'a> = &'a dyn Fn(Step) -> bool;

/// Asked with the process of the window that takes the input, right before each step that
/// app can notice. An error stops the input there.
pub type Gate<'a> = &'a dyn Fn(u32) -> Result<(), WindowError>;

/// One press of a button. Several displays may press on one window in turn, when its app
/// moves it, so a move or a release names the press it belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Press(u64);

impl Press {
    pub fn next() -> Self {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        Self(COUNT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Input for a window, with points in screen pixels.
#[derive(Clone, Copy, Debug)]
pub enum PostedInput<'a> {
    Click {
        at: (i32, i32),
        button: MouseButton,
        count: u8,
    },
    Button {
        at: (i32, i32),
        button: MouseButton,
        down: bool,
        press: Press,
    },
    Move {
        at: (i32, i32),
        /// The press that holds the button on this window.
        held: Option<Press>,
    },
    /// Wheel steps, right and up positive.
    Scroll {
        at: (i32, i32),
        delta: (f64, f64),
        /// What holds a button on the same display, which may be another window.
        held: Option<(u64, Press)>,
    },
    Drag {
        from: (i32, i32),
        to: (i32, i32),
    },
    Text(&'a str),
    Keys(&'a KeyChord),
}

#[cfg(windows)]
mod attach;
#[cfg(windows)]
mod frame;
#[cfg(windows)]
mod front;
#[cfg(windows)]
mod held_button;
#[cfg(windows)]
mod held_in;
#[cfg(windows)]
mod hold;
#[cfg(windows)]
#[cfg(test)]
mod key_state_tests;
#[cfg(windows)]
mod keys;
#[cfg(windows)]
mod modifiers;
#[cfg(windows)]
mod owner;
#[cfg(windows)]
mod pace;
#[cfg(any(windows, test))]
mod parts;
#[cfg(windows)]
mod reach;
#[cfg(windows)]
mod scroll_bar;
#[cfg(windows)]
mod shared_input;
#[cfg(windows)]
mod text_box;
#[cfg(windows)]
pub(super) use frame::{bounds_of, display_of};
#[cfg(windows)]
pub(super) use front::{FrontLoan, HeldInFront, UserFront};
#[cfg(windows)]
mod win_impl;
#[cfg(windows)]
pub(crate) use super::windows::stop_moves;
#[cfg(all(windows, test))]
pub(super) use attach::tests::front_window;
#[cfg(windows)]
pub use held_in::held_in;
#[cfg(windows)]
pub use hold::cancel_press;
#[cfg(all(windows, test))]
pub(super) use hold::tests::own_window;
#[cfg(windows)]
pub(super) use keys::focus_control;
#[cfg(windows)]
pub(super) use reach::process_of;
#[cfg(windows)]
pub(super) use text_box::{TextBox, text_box_in, write_text};
#[cfg(windows)]
pub(super) use win_impl::click_control;
#[cfg(windows)]
pub use win_impl::post_input;

#[cfg(not(windows))]
mod unsupported;
#[cfg(not(windows))]
pub use unsupported::{cancel_press, held_in, post_input, stop_moves};
