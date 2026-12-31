//! The processes of this run's own copies of the app, told by their whole
//! command line from its start: other copies, other checkouts and a shell
//! or an editor that names the same path stay out of it.

use agent_screen_tests::{sh, sh_lenient};
use anyhow::Result;
use std::path::Path;

/// A `pkill -f` pattern, an extended regular expression, for a command line
/// that starts with `start`. That begins with a path without symlinks, of
/// which Foundation leaves out `/private`.
pub(super) fn starting_with(start: &str) -> String {
    let mut pattern = String::from("^(/private)?");
    for c in start.strip_prefix("/private").unwrap_or(start).chars() {
        if r"\.[]{}()*+?^$|".contains(c) {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern
}

/// As `starting_with`, where `start` ends with a whole argument.
pub(super) fn starting_with_argument(start: &str) -> String {
    starting_with(start) + "( |$)"
}

/// The staged update's installer, stopped so that it answers nothing, and
/// ended when this drops before `resume`.
pub(super) struct Frozen(Option<String>);

impl Frozen {
    /// The one of the copy at `app`.
    pub(super) fn stop(app: &Path, bundle_id: &str) -> Result<Self> {
        let pattern = Self::pattern(app, bundle_id);
        sh("/usr/bin/pkill", &["-STOP", "-f", &pattern])?;
        Ok(Self(Some(pattern)))
    }

    pub(super) fn resume(mut self) {
        if let Some(pattern) = self.0.take() {
            sh_lenient("/usr/bin/pkill", &["-CONT", "-f", &pattern]);
        }
    }

    /// Sparkle 2.11.2 starts it with the app's path, its bundle id and the
    /// kind of update.
    fn pattern(app: &Path, bundle_id: &str) -> String {
        let app = app.display();
        starting_with(&format!(
            "{app}/Contents/Frameworks/Sparkle.framework/Versions/B/Autoupdate \
             {app} {bundle_id} application "
        ))
    }
}

impl Drop for Frozen {
    fn drop(&mut self) {
        if let Some(pattern) = &self.0 {
            sh_lenient("/usr/bin/pkill", &["-KILL", "-f", pattern]);
        }
    }
}
