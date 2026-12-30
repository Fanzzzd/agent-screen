//! The pictures of each display a session has. Every call names them to the
//! app, which checks a click against what those pictures show: only the
//! client's connection knows which it has, and other calls run meanwhile.

use super::{Control, Object, SESSION_KEY};
use crate::protocol::ControlMethod;
use rmcp::model::RequestId;
use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::sync::Arc;

/// The picture a tool call took.
pub(crate) struct Picture {
    call: RequestId,
    session: String,
    display: i64,
    /// The app's `shotId`, which it gives to one picture only, or those of
    /// the pictures the client is back to.
    shots: Vec<u64>,
    /// The pictures of the display the call was made with. One taken beside
    /// this one stays: the next click can be aimed at either.
    replaces: Vec<u64>,
    /// Whether the whole answer went out. Until then the session has none.
    sent: bool,
}

/// The pictures in the answers over one client's connection.
#[derive(Default)]
pub(crate) struct Pictures(Vec<Picture>);

/// The sent pictures as the host read a request: what its caller can have
/// seen. By session and display.
#[derive(Clone, Default)]
pub(crate) struct Seen(Vec<(String, i64, u64)>);

impl Pictures {
    pub(crate) fn seen(&self) -> Seen {
        let sent = self.0.iter().filter(|picture| picture.sent);
        let each = sent.flat_map(|p| {
            let named = p.shots.iter();
            named.map(|shot| (p.session.clone(), p.display, *shot))
        });
        Seen(each.collect())
    }

    /// The answer to a call, about to go out, shows `picture`.
    pub(crate) fn answered(&mut self, picture: Picture) {
        self.0.push(picture);
    }

    pub(crate) fn sent(&mut self, call: &RequestId) {
        if let Some(picture) = self.0.iter_mut().find(|picture| picture.call == *call) {
            picture.sent = true;
            let replaced = picture.replaces.clone();
            self.forget(&replaced);
        }
    }

    /// The client cancelled `call`, so it drops an answer already on its way
    /// and is back to the pictures it had.
    pub(crate) fn cancelled(&mut self, call: &RequestId) {
        for picture in self.0.iter_mut().filter(|picture| picture.call == *call) {
            picture.shots = std::mem::take(&mut picture.replaces);
        }
        self.0
            .retain(|p| p.call != *call || (p.sent && !p.shots.is_empty()));
    }

    fn forget(&mut self, shots: &[u64]) {
        for picture in &mut self.0 {
            picture.shots.retain(|shot| !shots.contains(shot));
        }
        self.0.retain(|picture| !picture.shots.is_empty());
    }
}

struct CallPictures {
    /// The pictures the call was made with, by display.
    had: RefCell<FxHashMap<i64, Vec<u64>>>,
    got: Cell<Option<(i64, u64)>>,
}

tokio::task_local! {
    static CALL: CallPictures;
}

/// `params` with `sawShots`, the pictures of its display the call was made
/// with. An app call without it is from a client that names none.
pub(super) fn with_pictures(mut params: Value) -> Value {
    if SESSION_KEY.try_with(|_| ()).is_ok()
        && let Some(display) = params.get("displayId").and_then(Value::as_i64)
        && let Ok(had) = CALL.try_with(|call| call.had.borrow().get(&display).cloned())
    {
        params["sawShots"] = json!(had.unwrap_or_default());
    }
    params
}

impl Control {
    pub(crate) fn pictures(&self) -> Arc<parking_lot::Mutex<Pictures>> {
        self.pictures.clone()
    }

    /// Note what the reply to `method` does to the pictures of `display`: a
    /// screenshot adds one, and those a call was made with are out of date
    /// once the app says so of its input. Another call in flight keeps its
    /// own.
    pub(super) fn note_reply(
        &self,
        method: ControlMethod,
        display: Option<i64>,
        reply: &mut Object,
    ) {
        let outdated = reply.remove("outdatesShots").is_some();
        let Some(display) = display else { return };
        CALL.try_with(|call| {
            if method == ControlMethod::Screenshot {
                let shot = reply.get("shotId").and_then(Value::as_u64);
                call.got.set(shot.map(|shot| (display, shot)));
            } else if outdated && let Some(had) = call.had.borrow_mut().remove(&display) {
                self.pictures.lock().forget(&had);
            }
        })
        .ok();
    }

    /// Run tool call `call` of `session`, made with the pictures `seen`, and
    /// say which picture it took last.
    pub(crate) async fn with_seen<T>(
        &self,
        call: RequestId,
        session: &str,
        seen: Seen,
        run: impl Future<Output = T>,
    ) -> (T, Option<Picture>) {
        let mut had = FxHashMap::<i64, Vec<u64>>::default();
        for (_, display, shot) in seen.0.into_iter().filter(|(of, ..)| of == session) {
            had.entry(display).or_default().push(shot);
        }
        let call_pictures = CallPictures {
            had: RefCell::new(had),
            got: Cell::new(None),
        };
        CALL.scope(call_pictures, async {
            let answer = run.await;
            let picture = CALL.with(|noted| {
                noted.got.get().map(|(display, shot)| Picture {
                    call,
                    session: session.to_owned(),
                    display,
                    shots: vec![shot],
                    replaces: noted.had.borrow_mut().remove(&display).unwrap_or_default(),
                    sent: false,
                })
            });
            (answer, picture)
        })
        .await
    }
}
