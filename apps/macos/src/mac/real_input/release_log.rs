//! Bounded, e2e-only timing samples. Join tap and worker by gesture, and
//! the return callback by placement. Only timestamps and refusal reasons leave the process.
use agent_screen_model::{pointer_turn::ReleasePointer, viewer_gesture::Token};
use parking_lot::Mutex;
use std::collections::VecDeque;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Sample {
    #[serde(skip)]
    token: Token,
    #[serde(skip)]
    serial: Option<ReleasePointer>,
    down: u64,
    up: Option<u64>,
    posted_down: Option<u64>,
    posted_up: Option<u64>,
    placed: Option<u64>,
    returned: Option<u64>,
    refusal: Option<&'static str>,
}

static LOG: Mutex<Option<VecDeque<Sample>>> = Mutex::new(None);

pub(super) fn take() -> serde_json::Value {
    let samples = LOG.lock().replace(VecDeque::new());
    serde_json::json!(samples.unwrap_or_default())
}

fn update(token: Token, f: impl FnOnce(&mut Sample)) {
    if let Some(s) = LOG
        .lock()
        .as_mut()
        .and_then(|log| log.iter_mut().rev().find(|s| s.token == token))
    {
        f(s);
    }
}

pub(crate) fn hid(token: Token, down: bool, ns: u64) {
    if !down {
        return update(token, |s| {
            s.up = Some(ns);
            s.refusal = Some("no_viewer_up");
        });
    }
    if let Some(log) = LOG.lock().as_mut() {
        if log.len() == 128 {
            log.pop_front();
        }
        log.push_back(Sample {
            token,
            serial: None,
            down: ns,
            up: None,
            posted_down: None,
            posted_up: None,
            placed: None,
            returned: None,
            refusal: Some("no_hid_up"),
        });
    }
}

pub(crate) fn posted(token: Token, down: bool, ns: u64) {
    update(token, |s| {
        if down {
            s.posted_down = Some(ns);
        } else {
            s.posted_up = Some(ns);
        }
    });
}

pub(super) fn placed(token: Token, serial: ReleasePointer, ns: u64) {
    update(token, |s| {
        s.refusal = None;
        s.serial = Some(serial);
        s.placed = Some(ns);
    });
}

pub(crate) fn refused(token: Token, reason: &'static str) {
    update(token, |s| s.refusal = Some(reason));
}

pub(super) fn returned(serial: ReleasePointer, ns: u64) {
    if let Some(s) = LOG
        .lock()
        .as_mut()
        .and_then(|log| log.iter_mut().rev().find(|s| s.serial == Some(serial)))
    {
        s.returned = Some(ns);
    }
}
