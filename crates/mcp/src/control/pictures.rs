//! The pictures of each display a session has. The app takes a picture as
//! what the next click is aimed at only once a call names it: a cancelled
//! call ends without its answer, but the app still takes the picture.

use super::{Control, Object, SESSION_KEY};
use crate::protocol::ControlMethod;
use rmcp::model::RequestId;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::Cell;
use std::sync::Arc;

/// The picture in the answer to a tool call.
#[derive(Serialize, Deserialize)]
pub(crate) struct Picture {
    session: String,
    display: i64,
    shot: u64,
    /// The pictures of the display the session had as the call came in. One
    /// taken beside this one stays: the next click can be aimed at either.
    replaces: Vec<u64>,
}

/// The pictures sent over one client's connection.
#[derive(Default)]
pub(crate) struct Pictures {
    /// Calls whose picture is being written.
    sending: Vec<RequestId>,
    sent: Vec<(RequestId, Picture)>,
}

impl Pictures {
    pub(crate) fn sending(&mut self, call: RequestId) {
        self.sending.push(call);
    }

    /// The whole answer to `call` went out with `picture`, or with None, its
    /// write failed.
    pub(crate) fn finish(&mut self, call: &RequestId, picture: Option<Picture>) {
        let Some(at) = self.sending.iter().position(|sending| sending == call) else {
            return;
        };
        let call = self.sending.swap_remove(at);
        if let Some(picture) = picture {
            self.sent.retain(|(_, old)| {
                old.session != picture.session
                    || old.display != picture.display
                    || !picture.replaces.contains(&old.shot)
            });
            self.sent.push((call, picture));
        }
    }

    /// The client cancelled `call`, so it drops an answer already on its way.
    pub(crate) fn cancel(&mut self, call: &RequestId) {
        self.sending.retain(|sending| sending != call);
        self.sent.retain(|(sent, _)| sent != call);
    }

    /// `shotId`s by display.
    fn of(&self, session: &str) -> FxHashMap<i64, Vec<u64>> {
        let mut had = FxHashMap::<i64, Vec<u64>>::default();
        for (_, picture) in self.sent.iter().filter(|(_, p)| p.session == session) {
            had.entry(picture.display).or_default().push(picture.shot);
        }
        had
    }
}

struct CallPictures {
    /// What the session had as the call came in. A picture sent while the
    /// call runs is not what its coordinates were read from.
    had: FxHashMap<i64, Vec<u64>>,
    got: Cell<Option<(i64, u64)>>,
}

tokio::task_local! {
    static CALL: CallPictures;
}

/// Note the picture in the reply to a screenshot of `display`.
pub(super) fn note_picture(display: Option<i64>, reply: &Object) {
    if let Some(display) = display
        && let Some(id) = reply.get("shotId").and_then(Value::as_u64)
    {
        CALL.try_with(|call| call.got.set(Some((display, id)))).ok();
    }
}

/// `params` with `sawShots`, the pictures of its display the session had. A
/// screenshot names none too, so the app waits to hear of that one.
pub(super) fn with_pictures(method: ControlMethod, mut params: Value) -> Value {
    if SESSION_KEY.try_with(|_| ()).is_ok()
        && let Some(display) = params.get("displayId").and_then(Value::as_i64)
        && let Ok(had) = CALL.try_with(|call| call.had.get(&display).cloned())
        && let Some(saw) = had.or_else(|| (method == ControlMethod::Screenshot).then(Vec::new))
    {
        params["sawShots"] = json!(saw);
    }
    params
}

impl Control {
    pub(crate) fn pictures(&self) -> Arc<parking_lot::Mutex<Pictures>> {
        self.pictures.clone()
    }

    /// Run a tool call of `session`, and say which picture it took last.
    pub(crate) async fn noting_picture<T>(
        &self,
        session: &str,
        call: impl Future<Output = T>,
    ) -> (T, Option<Picture>) {
        let call_pictures = CallPictures {
            had: self.pictures.lock().of(session),
            got: Cell::new(None),
        };
        CALL.scope(call_pictures, async {
            let answer = call.await;
            let picture = CALL.with(|call| {
                call.got.get().map(|(display, shot)| Picture {
                    session: session.to_owned(),
                    display,
                    shot,
                    replaces: call.had.get(&display).cloned().unwrap_or_default(),
                })
            });
            (answer, picture)
        })
        .await
    }
}
