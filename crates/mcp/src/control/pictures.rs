//! The last picture of each display a session received. The app takes a
//! picture as what the next click is aimed at only once a call says that it
//! arrived: a cancelled call drops the reply, not the capture.

use super::{Control, Object, SESSION_KEY};
use crate::protocol::ControlMethod;
use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use std::cell::Cell;

/// `shotId` by display.
type Pictures = FxHashMap<i64, u64>;

pub(super) type SessionPictures = FxHashMap<String, Pictures>;

struct CallPictures {
    /// What the session had as the call came in. A picture that arrives
    /// while the call runs is not what its coordinates were read from.
    had: Pictures,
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

/// `params` with `sawShot`, the last picture of its display the session had.
/// A screenshot says 0 for none yet, so the app waits to hear of that one too.
pub(super) fn with_picture(method: ControlMethod, mut params: Value) -> Value {
    if SESSION_KEY.try_with(|_| ()).is_ok()
        && let Some(display) = params.get("displayId").and_then(Value::as_i64)
        && let Ok(had) = CALL.try_with(|call| call.had.get(&display).copied())
        && let Some(saw) = had.or_else(|| (method == ControlMethod::Screenshot).then_some(0))
    {
        params["sawShot"] = json!(saw);
    }
    params
}

impl Control {
    /// Run a tool call of `session`. Its picture counts as received when
    /// `delivers` says that the answer goes to the client with it.
    pub(crate) async fn with_pictures<T>(
        &self,
        session: &str,
        call: impl Future<Output = T>,
        delivers: impl FnOnce(&T) -> bool,
    ) -> T {
        let call_pictures = CallPictures {
            had: self
                .pictures
                .lock()
                .get(session)
                .cloned()
                .unwrap_or_default(),
            got: Cell::new(None),
        };
        CALL.scope(call_pictures, async {
            let answer = call.await;
            if delivers(&answer)
                && let Some((display, id)) = CALL.with(|call| call.got.get())
            {
                self.pictures
                    .lock()
                    .entry(session.to_owned())
                    .or_default()
                    .insert(display, id);
            }
            answer
        })
        .await
    }
}
