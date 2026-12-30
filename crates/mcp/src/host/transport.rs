//! The client's connection, which notes the pictures that went out on it.
//! rmcp drops the answer to a cancelled call without a word to its handler,
//! so only the connection knows which answers were written.

use crate::control::pictures::{Picture, Pictures};
use parking_lot::Mutex;
use rmcp::RoleServer;
use rmcp::model::{
    CallToolResult, ClientNotification, ContentBlock, JsonRpcMessage, RequestId, ServerResult,
};
use rmcp::service::{RxJsonRpcMessage, TxJsonRpcMessage};
use rmcp::transport::Transport;
use std::future::{Future, poll_fn};
use std::sync::Arc;
use std::task::{Poll, ready};

/// Where a result carries its picture's note to the connection, which takes
/// it out: the client never gets it.
const NOTE: &str = "agent-screen/picture";

/// Note on `result` which picture it shows. A result without an image shows
/// none, though its call may have taken one.
pub(super) fn attach(result: &mut CallToolResult, picture: Option<Picture>) {
    if let Some(picture) = picture
        && result
            .content
            .iter()
            .any(|part| matches!(part, ContentBlock::Image(_)))
        && let Ok(note) = serde_json::to_value(picture)
    {
        result
            .meta
            .get_or_insert_default()
            .insert(NOTE.into(), note);
    }
}

fn detach(message: &mut TxJsonRpcMessage<RoleServer>) -> Option<(RequestId, Picture)> {
    let JsonRpcMessage::Response(response) = message else {
        return None;
    };
    let ServerResult::CallToolResult(result) = &mut response.result else {
        return None;
    };
    let note = result.meta.as_mut()?.remove(NOTE)?;
    result.meta.take_if(|meta| meta.is_empty());
    let picture = serde_json::from_value(note).ok()?;
    Some((response.id.clone(), picture))
}

pub(super) struct NotingPictures<T> {
    pub(super) inner: T,
    pub(super) pictures: Arc<Mutex<Pictures>>,
}

impl<T: Transport<RoleServer>> Transport<RoleServer> for NotingPictures<T> {
    type Error = T::Error;

    fn send(
        &mut self,
        mut message: TxJsonRpcMessage<RoleServer>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let mut noted = detach(&mut message);
        if let Some((call, _)) = &noted {
            self.pictures.lock().sending(call.clone());
        }
        let pictures = self.pictures.clone();
        let mut send = Box::pin(self.inner.send(message));
        // The lock spans the last write and the note of it, so a call the
        // client makes with the picture in hand finds the note.
        poll_fn(move |cx| {
            let mut pictures = pictures.lock();
            let sent = ready!(send.as_mut().poll(cx));
            if let Some((call, picture)) = noted.take() {
                pictures.finish(&call, sent.is_ok().then_some(picture));
            }
            Poll::Ready(sent)
        })
    }

    async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleServer>> {
        let message = self.inner.receive().await?;
        if let JsonRpcMessage::Notification(notification) = &message
            && let ClientNotification::CancelledNotification(cancelled) = &notification.notification
            && let Some(call) = &cancelled.params.request_id
        {
            self.pictures.lock().cancel(call);
        }
        Some(message)
    }

    fn close(&mut self) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.inner.close()
    }
}
