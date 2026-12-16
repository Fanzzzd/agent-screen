//! Bounded, e2e-only timing samples. Join tap and worker by gesture, and
//! the return callback by placement. Only timestamps and refusal reasons leave the process.
use crate::mac::clock::{Capture, Stamp, ns};
use agent_screen_model::{pointer_turn::ReleasePointer, viewer_gesture::Token};
use parking_lot::Mutex;
use std::collections::VecDeque;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Clock {
    raw: u64,
    tap_now: u64,
    decoded: Option<u64>,
    refusal: Option<&'static str>,
}

impl From<Capture> for Clock {
    fn from(c: Capture) -> Self {
        Self {
            raw: c.raw,
            tap_now: ns(c.tap_now),
            decoded: c.decoded.ok().map(ns),
            refusal: c.decoded.err(),
        }
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Sample {
    #[serde(skip)]
    token: Token,
    #[serde(skip)]
    serial: Option<ReleasePointer>,
    down_clock: Clock,
    up_clock: Option<Clock>,
    down: Option<u64>,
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

pub(crate) fn hid(token: Token, down: bool, capture: Capture) {
    if !down {
        return update(token, |s| {
            let clock = Clock::from(capture);
            s.up = clock.decoded;
            s.refusal = s
                .down_clock
                .refusal
                .or(clock.refusal)
                .or(Some("no_viewer_up"));
            s.up_clock = Some(clock);
        });
    }
    if let Some(log) = LOG.lock().as_mut() {
        if log.len() == 128 {
            log.pop_front();
        }
        let clock = Clock::from(capture);
        log.push_back(Sample {
            token,
            serial: None,
            down: clock.decoded,
            refusal: clock.refusal.or(Some("no_hid_up")),
            down_clock: clock,
            up_clock: None,
            up: None,
            posted_down: None,
            posted_up: None,
            placed: None,
            returned: None,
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

pub(super) fn placed(token: Token, serial: ReleasePointer, stamp: Stamp) {
    update(token, |s| {
        s.refusal = None;
        s.serial = Some(serial);
        s.placed = Some(ns(stamp));
    });
}

pub(crate) fn refused(token: Token, reason: &'static str) {
    update(token, |s| {
        s.refusal = s
            .down_clock
            .refusal
            .or_else(|| s.up_clock.as_ref()?.refusal)
            .or(Some(reason));
    });
}

pub(super) fn returned(serial: ReleasePointer, stamp: Stamp) {
    if let Some(s) = LOG
        .lock()
        .as_mut()
        .and_then(|log| log.iter_mut().rev().find(|s| s.serial == Some(serial)))
    {
        s.returned = Some(ns(stamp));
    }
}
