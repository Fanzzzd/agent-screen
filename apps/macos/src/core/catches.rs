//! The catches `Core` keeps on the apps its displays started.

use crate::mac::catch::{Catch, Hold};
use agent_screen_model::kept_catches::KeptCatches;

/// Dropped from here, a catch moves no window any more, whether its app
/// has taken it yet or not (`Hold`).
pub(crate) type Kept = KeptCatches<Hold, Catch>;
