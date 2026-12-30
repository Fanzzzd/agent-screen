//! The pictures of each display a session has. Every call names them to the
//! app, which checks a click against what those pictures show: only the
//! client's connection knows which it has, and other calls run meanwhile.
//!
//! One rule says which: a picture counts until something asked for after it
//! was sent takes its place, a picture of the whole display that was sent or
//! an input that went through. A zoom only adds to what was seen. It is worked
//! out from the log each time, so a cancel only takes its picture out, in
//! whatever order cancels come.

use super::{Control, Object};
use crate::protocol::ControlMethod;
use rmcp::model::RequestId;
use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::Arc;

/// A session's display.
type Place = (String, i64);

/// When the host read a request, in the order of `Pictures::clock`.
#[derive(Clone, Copy, Default)]
pub(crate) struct Asked(u64);

/// A picture whose answer was sent, or an input that went through.
pub(crate) struct Entry {
    call: RequestId,
    asked: Asked,
    done: u64,
    /// The app's `shotId`. None for an input.
    shot: Option<u64>,
    /// Whether it is a zoom, which says nothing of the rest of the display.
    zoom: bool,
}

/// As many as the app keeps of a display's screenshots.
const LOG_MAX: usize = 16;

/// Names a picture that is no longer known. The app has none by it, so it
/// refuses a click and asks for a new screenshot.
const UNKNOWN: u64 = 0;

/// What happened to a display, oldest first.
#[derive(Default)]
struct Log {
    entries: VecDeque<Entry>,
    /// When the newest picture was sent that `LOG_MAX` pushed out.
    lost: u64,
}

impl Log {
    /// A call's later inputs outdate what its first did, so only that is kept.
    fn push(&mut self, entry: Entry) {
        let same = |old: &Entry| old.shot.is_none() && old.call == entry.call;
        if entry.shot.is_none() && self.entries.iter().any(same) {
            return;
        }
        self.entries.push_back(entry);
        if self.entries.len() > LOG_MAX
            && let Some(oldest) = self.entries.pop_front()
            && oldest.shot.is_some()
        {
            self.lost = oldest.done;
        }
    }

    /// The pictures `call` was made with. Its own inputs count too.
    fn seen(&self, call: &RequestId, asked: Asked) -> Vec<u64> {
        let before = || {
            let entries = self.entries.iter();
            entries.filter(|entry| entry.done < asked.0 || entry.call == *call)
        };
        let replacing = before().filter(|entry| !entry.zoom);
        let since = replacing.map(|entry| entry.asked.0).max().unwrap_or(0);
        let kept = before().filter(|entry| entry.done > since);
        let lost = (self.lost > since).then_some(UNKNOWN);
        lost.into_iter()
            .chain(kept.filter_map(|entry| entry.shot))
            .collect()
    }
}

/// The pictures in the answers over one client's connection.
#[derive(Default)]
pub(crate) struct Pictures {
    clock: u64,
    /// Those in answers that are not sent yet.
    answered: Vec<(Place, Entry)>,
    logs: FxHashMap<Place, Log>,
}

impl Pictures {
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    pub(crate) fn asked(&mut self) -> Asked {
        Asked(self.tick())
    }

    /// The answer to a call, about to go out, shows `picture`.
    pub(crate) fn answered(&mut self, picture: (Place, Entry)) {
        self.answered.push(picture);
    }

    pub(crate) fn sent(&mut self, call: &RequestId) {
        let answered = self.answered.iter().position(|(_, p)| p.call == *call);
        if let Some(index) = answered {
            let (place, picture) = self.answered.swap_remove(index);
            self.log(place, picture);
        }
    }

    /// The client cancelled `call`, so it drops the answer, sent or not. An
    /// input that went through stays.
    pub(crate) fn cancelled(&mut self, call: &RequestId) {
        self.answered.retain(|(_, picture)| picture.call != *call);
        for log in self.logs.values_mut() {
            log.entries
                .retain(|entry| entry.call != *call || entry.shot.is_none());
        }
    }

    fn log(&mut self, place: Place, entry: Entry) {
        let done = self.tick();
        self.logs
            .entry(place)
            .or_default()
            .push(Entry { done, ..entry });
    }
}

struct Call {
    id: RequestId,
    session: String,
    asked: Asked,
    /// The display it took a picture of last, the picture, and whether that
    /// is a zoom.
    got: Cell<Option<(i64, u64, bool)>>,
}

impl Call {
    fn entry(&self, display: i64, shot: Option<u64>, zoom: bool) -> (Place, Entry) {
        let entry = Entry {
            call: self.id.clone(),
            asked: self.asked,
            done: 0,
            shot,
            zoom,
        };
        ((self.session.clone(), display), entry)
    }
}

tokio::task_local! {
    static CALL: Call;
}

impl Control {
    pub(crate) fn pictures(&self) -> Arc<parking_lot::Mutex<Pictures>> {
        self.pictures.clone()
    }

    /// `params` with `sawShots`, the pictures of its display the tool call was
    /// made with. An app call without it is from a client that names none.
    pub(super) fn with_pictures(&self, mut params: Value) -> Value {
        if let Some(display) = params.get("displayId").and_then(Value::as_i64) {
            CALL.try_with(|call| {
                let pictures = self.pictures.lock();
                let log = pictures.logs.get(&(call.session.clone(), display));
                let seen = log.map(|log| log.seen(&call.id, call.asked));
                params["sawShots"] = json!(seen.unwrap_or_default());
            })
            .ok();
        }
        params
    }

    /// Note what the reply to `method` does to the pictures of `display`: a
    /// screenshot adds one, `zoom` or whole, and the app says of an input that
    /// it outdates those its call was made with.
    pub(super) fn note_reply(
        &self,
        method: ControlMethod,
        (display, zoom): (Option<i64>, bool),
        reply: &mut Object,
    ) {
        let outdated = reply.remove("outdatesShots").is_some();
        let Some(display) = display else { return };
        CALL.try_with(|call| {
            if method == ControlMethod::Screenshot {
                let shot = reply.get("shotId").and_then(Value::as_u64);
                call.got.set(shot.map(|shot| (display, shot, zoom)));
            } else if outdated {
                let (place, input) = call.entry(display, None, false);
                self.pictures.lock().log(place, input);
            }
        })
        .ok();
    }

    /// Run tool call `id` of `session`, read at `asked`, and say which picture
    /// it took last.
    pub(crate) async fn noting_pictures<T>(
        &self,
        id: RequestId,
        session: &str,
        asked: Asked,
        run: impl Future<Output = T>,
    ) -> (T, Option<(Place, Entry)>) {
        let call = Call {
            id,
            session: session.to_owned(),
            asked,
            got: Cell::new(None),
        };
        CALL.scope(call, async {
            let answer = run.await;
            let picture = CALL.with(|call| {
                let (display, shot, zoom) = call.got.get()?;
                Some(call.entry(display, Some(shot), zoom))
            });
            (answer, picture)
        })
        .await
    }
}

#[cfg(test)]
#[path = "pictures_tests.rs"]
mod tests;
