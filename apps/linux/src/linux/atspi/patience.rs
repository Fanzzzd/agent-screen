//! How long an app has to answer over AT-SPI2. It answers from its main
//! thread, so one that hangs, or runs a dialog inside a call, stays silent.

use anyhow::Result;
use std::io::ErrorKind;
use std::time::Duration;
use tokio::time::Instant;
use zbus::DBusError as _;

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
pub(super) fn within<T>(
    limit: Duration,
    asks: impl Future<Output = Result<T>>,
) -> impl Future<Output = Result<T>> {
    until(Instant::now() + limit, asks)
}

/// What `asks` finds, unless that is not before `deadline`.
pub(super) fn until<T>(
    deadline: Instant,
    asks: impl Future<Output = Result<T>>,
) -> impl Future<Output = Result<T>> {
    // Boxed, or each caller's own future grows by all that it asks.
    let asks = tokio::time::timeout_at(deadline, Box::pin(asks));
    async { asks.await.unwrap_or_else(|_| Err(NoAnswer.into())) }
}

pub(super) fn call_timed_out(why: &zbus::Error) -> bool {
    matches!(why, zbus::Error::InputOutput(io) if io.kind() == ErrorKind::TimedOut)
}

/// Whether `why` is the app's silence, not something it said.
pub(super) fn timed_out(why: &anyhow::Error) -> bool {
    why.is::<NoAnswer>() || why.downcast_ref().is_some_and(call_timed_out)
}

/// `why`, with the app's silence named as such.
pub(super) fn heard(why: anyhow::Error) -> anyhow::Error {
    if timed_out(&why) {
        NoAnswer.into()
    } else {
        why
    }
}

/// Whether `why` came as an answer and is the D-Bus error `name`. zbus gives
/// that of a property another shape than that of a call.
pub(super) fn is_error(why: &zbus::Error, name: &str) -> bool {
    let answer = match why {
        zbus::Error::MethodError(answer, ..) => zbus::names::ErrorName::from(answer),
        zbus::Error::FDO(why) => why.name(),
        _ => return false,
    };
    answer.strip_prefix("org.freedesktop.DBus.Error.") == Some(name)
}

/// Whether the app has no such interface, method or property.
pub(super) fn unsupported(why: &zbus::Error) -> bool {
    [
        "UnknownInterface",
        "UnknownMethod",
        "UnknownProperty",
        "NotSupported",
    ]
    .iter()
    .any(|name| is_error(why, name))
}

/// What the app said, or None where it has no such thing to say.
pub(super) fn said<T>(answer: zbus::Result<T>) -> Result<Option<T>> {
    match answer {
        Ok(said) => Ok(Some(said)),
        Err(why) if unsupported(&why) => Ok(None),
        Err(why) => Err(heard(why.into())),
    }
}
