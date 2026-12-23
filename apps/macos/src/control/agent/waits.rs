//! Waits an agent's call holds open, which its client can cancel.

use super::{Args, wire};
use crate::control::server::ControlError;
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::{BoxFuture, Fuse, pending};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

thread_local! {
    /// By connection and the MCP's wait id, which it never gives twice.
    static WAITS: RefCell<HashMap<(u64, u64), Wait>> = RefCell::default();
}

enum Wait {
    Running(oneshot::Sender<()>),
    /// Cancelled before it started.
    Cancelled(Instant),
}

/// Forget early cancels older than this, as for a wait that never came.
const EARLY_CANCEL: Duration = Duration::from_secs(30);

/// The oldest of more goes first, so a client can't pile them up.
const MAX_EARLY_CANCELS: usize = 256;

pub(super) type Cancel = Fuse<BoxFuture<'static, ()>>;

fn with_live<R>(f: impl FnOnce(&mut HashMap<(u64, u64), Wait>) -> R) -> R {
    WAITS.with_borrow_mut(|waits| {
        waits.retain(|_, wait| match wait {
            Wait::Running(stop) => !stop.is_canceled(),
            Wait::Cancelled(at) => at.elapsed() <= EARLY_CANCEL,
        });
        f(waits)
    })
}

/// Register a wait, before it waits for anything, so a cancel can't slip in
/// first: the future its cancel completes. Without a wait id, from an older
/// MCP, nothing cancels it.
pub(super) fn begin(connection: u64, wait_id: Option<u64>) -> Result<Cancel, ControlError> {
    let Some(wait_id) = wait_id else {
        return Ok(pending().boxed().fuse());
    };
    with_live(|waits| {
        if let Some(Wait::Cancelled(_)) = waits.remove(&(connection, wait_id)) {
            return Err(cancelled());
        }
        let (stop, stopped) = oneshot::channel();
        waits.insert((connection, wait_id), Wait::Running(stop));
        Ok(stopped.map(drop).boxed().fuse())
    })
}

/// Stop a running wait, or remember the cancel for one not started yet.
pub(super) fn cancel(connection: u64, p: &Args<'_>) -> Result<Value, ControlError> {
    let key = (connection, wire::cancel_wait_params(p)?);
    with_live(|waits| {
        if !matches!(waits.remove(&key), Some(Wait::Running(_))) {
            let early = waits.iter().filter_map(|(key, wait)| match wait {
                Wait::Cancelled(at) => Some((*at, *key)),
                Wait::Running(_) => None,
            });
            if early.clone().count() >= MAX_EARLY_CANCELS
                && let Some((_, oldest)) = early.min()
            {
                waits.remove(&oldest);
            }
            waits.insert(key, Wait::Cancelled(Instant::now()));
        }
    });
    Ok(json!({ "cancelled": true }))
}

pub(super) fn cancelled() -> ControlError {
    ControlError::failed("the wait was cancelled")
}

#[test]
fn a_cancel_ends_its_own_wait_whether_it_runs_yet_or_not() {
    let stop = |connection, id: u64| {
        let params = json!({ "waitId": id });
        cancel(connection, &Args::new(params.as_object().unwrap())).unwrap();
    };
    let mut running = begin(10, Some(1)).unwrap();
    stop(20, 1);
    assert!((&mut running).now_or_never().is_none());
    stop(10, 1);
    assert!((&mut running).now_or_never().is_some());

    stop(10, 2);
    assert!(begin(10, Some(2)).is_err());
    assert!(begin(10, Some(2)).is_ok());
    assert!(begin(10, None).unwrap().now_or_never().is_none());

    let mut running = begin(30, Some(0)).unwrap();
    for id in 1..=300 {
        stop(30, id);
    }
    with_live(|waits| assert_eq!(waits.len(), 1 + MAX_EARLY_CANCELS));
    assert!((&mut running).now_or_never().is_none());
    assert!(begin(30, Some(1)).is_ok() && begin(30, Some(300)).is_err());

    drop(begin(10, Some(3)).unwrap());
    with_live(|waits| assert!(!waits.contains_key(&(10, 3))));
}
