//! Serving one Web Preview connection from its display's feed.

use super::feed::{EncodedFrame, FeedHandle, Resolved, resolve_target};
use super::{FIRST_SEND_TIMEOUT, ServerState};
use agent_screen_mcp::preview_http::{self, STREAM_HEAD, WRITE_TIMEOUT, mjpeg_part};
use agent_screen_model::web_preview::{render_not_found, render_page};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::OwnedWriteHalf;
use tokio::sync::watch;

/// Says why a link may have stopped, without telling which token or path was
/// wrong (ADR 0019).
async fn not_found(stream: &mut TcpStream) -> std::io::Result<()> {
    let body = render_not_found(
        crate::i18n::t("en", "zh-Hans"),
        crate::i18n::t("This preview isn't available", "此预览不可用"),
        crate::i18n::t(
            "The display may have ended, or Agent Screen restarted. Ask the agent for a new link.",
            "显示器可能已结束，或 Agent Screen 已重启。请向 agent 索取新链接。",
        ),
    );
    preview_http::not_found(stream, &body).await
}

/// Send the ended picture as the stream's last part, giving up after a
/// second for a reader that stopped reading.
async fn send_ended(writer: &mut OwnedWriteHalf) {
    let part = mjpeg_part(ended_frame());
    tokio::time::timeout(Duration::from_secs(1), async {
        writer.write_all(&part).await?;
        writer.flush().await
    })
    .await
    .ok();
}

/// The last picture a live preview's stream sends when its display's token
/// expires, so the page doesn't stay on a frame that looks live.
fn ended_frame() -> &'static [u8] {
    match crate::i18n::lang() {
        crate::i18n::Lang::En => include_bytes!("../../assets/web/web-ended-en.jpg"),
        crate::i18n::Lang::ZhHans => include_bytes!("../../assets/web/web-ended-zh.jpg"),
    }
}

async fn write_stream_chunk(writer: &mut OwnedWriteHalf, feed: &FeedHandle, bytes: &[u8]) -> bool {
    write_stream_chunk_timeout(writer, feed, bytes, WRITE_TIMEOUT).await
}

pub(super) async fn write_stream_chunk_timeout(
    writer: &mut OwnedWriteHalf,
    feed: &FeedHandle,
    bytes: &[u8],
    timeout: Duration,
) -> bool {
    let write_fut = tokio::time::timeout(timeout, async {
        writer.write_all(bytes).await?;
        writer.flush().await
    });
    tokio::pin!(write_fut);
    loop {
        let stop = feed.stop.notified();
        tokio::pin!(stop);
        stop.as_mut().enable();
        if feed.expired.load(Ordering::Acquire) {
            return false;
        }
        tokio::select! {
            () = &mut stop => {
                if feed.expired.load(Ordering::Acquire) {
                    return false;
                }
            }
            res = &mut write_fut => {
                return matches!(res, Ok(Ok(())));
            }
        }
    }
}

async fn wait_first_frame(
    feed: &FeedHandle,
    rx: &mut watch::Receiver<Option<EncodedFrame>>,
) -> Option<EncodedFrame> {
    let deadline = tokio::time::Instant::now() + FIRST_SEND_TIMEOUT;
    loop {
        let stop = feed.stop.notified();
        tokio::pin!(stop);
        stop.as_mut().enable();
        if feed.expired.load(Ordering::Acquire) {
            return None;
        }
        if let Some(frame) = rx.borrow_and_update().clone() {
            return Some(frame);
        }
        tokio::select! {
            () = &mut stop => {
                if feed.expired.load(Ordering::Acquire) {
                    return None;
                }
            }
            res = rx.changed() => {
                res.ok()?;
            }
            () = tokio::time::sleep_until(deadline) => return None,
        }
    }
}

pub(super) async fn serve_connection(
    state: Arc<ServerState>,
    mut stream: TcpStream,
) -> std::io::Result<()> {
    stream.set_nodelay(true).ok();
    let Some(target) = preview_http::read_target(&mut stream).await? else {
        return Ok(());
    };
    let Some(resolved) = resolve_target(&state, &target) else {
        return not_found(&mut stream).await;
    };

    match resolved {
        Resolved::Page { token, label } => {
            let body = render_page(
                token,
                &label,
                crate::i18n::t("en", "zh-Hans"),
                crate::i18n::t("Read-only preview", "只读预览"),
            );
            preview_http::page(&mut stream, &body).await?;
        }
        Resolved::FrameInstant(data) => {
            preview_http::jpeg(&mut stream, &data).await?;
        }
        Resolved::FrameWait(lease) => {
            let mut rx = lease.feed.frames_rx.clone();
            let Some(first) = wait_first_frame(&lease.feed, &mut rx).await else {
                return not_found(&mut stream).await;
            };
            lease.finish_with_grace();
            preview_http::jpeg(&mut stream, &first.data).await?;
        }
        Resolved::Stream(lease) => {
            let mut rx = lease.feed.frames_rx.clone();
            let Some(first) = wait_first_frame(&lease.feed, &mut rx).await else {
                return not_found(&mut stream).await;
            };
            let mut last_seq = first.seq;
            let (mut reader, mut writer) = stream.into_split();
            let initial = [STREAM_HEAD, &mjpeg_part(&first.data)].concat();
            if !write_stream_chunk(&mut writer, &lease.feed, &initial).await {
                return Ok(());
            }

            let mut disconnect_buf = [0u8; 64];
            loop {
                let stop = lease.feed.stop.notified();
                tokio::pin!(stop);
                stop.as_mut().enable();
                if lease.feed.expired.load(Ordering::Acquire) {
                    send_ended(&mut writer).await;
                    break;
                }
                tokio::select! {
                    () = &mut stop => {
                        if lease.feed.expired.load(Ordering::Acquire) {
                            send_ended(&mut writer).await;
                            break;
                        }
                    }
                    eof = reader.read(&mut disconnect_buf) => {
                        match eof {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                    changed = rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let maybe_next = rx.borrow_and_update().clone();
                        if let Some(frame) = maybe_next
                            && frame.seq > last_seq
                        {
                            last_seq = frame.seq;
                            let part = mjpeg_part(&frame.data);
                            if !write_stream_chunk(&mut writer, &lease.feed, &part).await {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
