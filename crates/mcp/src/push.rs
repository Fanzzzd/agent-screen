//! Formatting straight into a `String`.

use std::fmt::{Arguments, Write};

/// `push_str(&format!(..))` without the temporary `String`.
pub(crate) trait PushFmt {
    fn push_fmt(&mut self, args: Arguments<'_>);
}

impl PushFmt for String {
    fn push_fmt(&mut self, args: Arguments<'_>) {
        self.write_fmt(args)
            .expect("writing to a String fails only when a Display impl errors, which format! also treats as a bug");
    }
}
