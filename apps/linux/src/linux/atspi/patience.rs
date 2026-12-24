//! How long an app has to answer over AT-SPI2. It answers from its main
//! thread, so one that hangs, or runs a dialog inside a call, stays silent.

use anyhow::Result;
use std::io::ErrorKind;
use std::time::Duration;

/// One D-Bus call.
pub(super) const CALL: Duration = Duration::from_millis(1500);
/// A short run of calls: find a window's root, or an element below it.
pub(super) const LOOK: Duration = Duration::from_secs(3);
/// A whole tree. One that takes longer is cut short and says so.
pub(super) const TREE: Duration = Duration::from_secs(6);

/// Only for what was asked before an action went out.
#[derive(Debug, thiserror::Error)]
#[error("the app did not answer accessibility requests in time; it may be busy or hung")]
pub(crate) struct NoAnswer;

/// What `asks` finds, unless it takes longer than `limit`.
pub(super) async fn within<T>(limit: Duration, asks: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(limit, asks)
        .await
        .unwrap_or_else(|_| Err(NoAnswer.into()))
}

pub(super) fn call_timed_out(why: &zbus::Error) -> bool {
    matches!(why, zbus::Error::InputOutput(io) if io.kind() == ErrorKind::TimedOut)
}

/// Whether `why` is the app's silence, not something it said.
pub(super) fn timed_out(why: &anyhow::Error) -> bool {
    why.is::<NoAnswer>() || why.downcast_ref().is_some_and(call_timed_out)
}

/// What the app said, or `other` where it cannot say. Its silence is an error.
pub(super) fn said_or<T>(answer: zbus::Result<T>, other: T) -> Result<T> {
    match answer {
        Err(why) if call_timed_out(&why) => Err(NoAnswer.into()),
        answer => Ok(answer.unwrap_or(other)),
    }
}
