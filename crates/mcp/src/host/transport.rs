//! The client's connection, which notes the answers that went out on it. rmcp
//! drops the answer to a cancelled call without a word to its handler, so only
//! the connection knows which were written.

use crate::control::pictures::Pictures;
use parking_lot::Mutex;
use rmcp::RoleServer;
use rmcp::model::{ClientNotification, JsonRpcMessage};
use rmcp::service::{RxJsonRpcMessage, TxJsonRpcMessage};
use rmcp::transport::Transport;
use std::future::{Future, poll_fn};
use std::sync::Arc;
use std::task::{Poll, ready};

pub(super) struct NotingPictures<T> {
    pub(super) inner: T,
    pub(super) pictures: Arc<Mutex<Pictures>>,
}

impl<T: Transport<RoleServer>> Transport<RoleServer> for NotingPictures<T> {
    type Error = T::Error;

    fn send(
        &mut self,
        message: TxJsonRpcMessage<RoleServer>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let call = match &message {
            JsonRpcMessage::Response(response) => Some(response.id.clone()),
            _ => None,
        };
        let pictures = self.pictures.clone();
        let mut send = Box::pin(self.inner.send(message));
        // The lock spans the last write and the note of it, so a call the
        // client makes with the picture in hand finds the note.
        poll_fn(move |cx| {
            let mut pictures = pictures.lock();
            let sent = ready!(send.as_mut().poll(cx));
            if let Some(call) = call.as_ref().filter(|_| sent.is_ok()) {
                pictures.sent(call);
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
            self.pictures.lock().cancelled(call);
        }
        Some(message)
    }

    fn close(&mut self) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.inner.close()
    }
}
