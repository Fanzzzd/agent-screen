//! The pictures of each display a session has. The app takes a picture as
//! what the next click is aimed at only once a call names it: a cancelled
//! call ends without its answer, but the app still takes the picture.

use super::{Control, Object, SESSION_KEY};
use crate::protocol::ControlMethod;
use rmcp::model::RequestId;
use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use std::cell::Cell;
use std::sync::Arc;

/// The picture a tool call took.
pub(crate) struct Picture {
    call: RequestId,
    session: String,
    display: i64,
    shot: u64,
    /// The pictures of the display the session had as the call came in. One
    /// taken beside this one stays: the next click can be aimed at either.
    replaces: Vec<u64>,
    /// Whether the whole answer went out. Until then the session has none.
    sent: bool,
}

/// The pictures in the answers over one client's connection.
#[derive(Default)]
pub(crate) struct Pictures(Vec<Picture>);

impl Pictures {
    /// The answer to a call, about to go out, shows `picture`.
    pub(crate) fn answered(&mut self, picture: Picture) {
        self.0.push(picture);
    }

    pub(crate) fn sent(&mut self, call: &RequestId) {
        if let Some(at) = self.0.iter().position(|picture| picture.call == *call) {
            let picture = self.0.swap_remove(at);
            self.0.retain(|old| {
                old.session != picture.session
                    || old.display != picture.display
                    || !picture.replaces.contains(&old.shot)
            });
            self.0.push(Picture {
                sent: true,
                ..picture
            });
        }
    }

    /// The client cancelled `call`, so it drops an answer already on its way.
    pub(crate) fn cancelled(&mut self, call: &RequestId) {
        self.0.retain(|picture| picture.call != *call);
    }

    /// `shotId`s by display.
    fn of(&self, session: &str) -> FxHashMap<i64, Vec<u64>> {
        let mut had = FxHashMap::<i64, Vec<u64>>::default();
        for picture in self.0.iter().filter(|p| p.sent && p.session == session) {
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

    /// Run tool call `call` of `session`, and say which picture it took last.
    pub(crate) async fn noting_picture<T>(
        &self,
        call: RequestId,
        session: &str,
        run: impl Future<Output = T>,
    ) -> (T, Option<Picture>) {
        let call_pictures = CallPictures {
            had: self.pictures.lock().of(session),
            got: Cell::new(None),
        };
        CALL.scope(call_pictures, async {
            let answer = run.await;
            let picture = CALL.with(|noted| {
                noted.got.get().map(|(display, shot)| Picture {
                    call,
                    session: session.to_owned(),
                    display,
                    shot,
                    replaces: noted.had.get(&display).cloned().unwrap_or_default(),
                    sent: false,
                })
            });
            (answer, picture)
        })
        .await
    }
}
