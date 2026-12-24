//! Read-only HTTP handler for Web Preview (`GET /d/<token>`, `/frame.jpg`, `/stream`).

use super::{FrameSource, ServerState};
use agent_screen_mcp::preview_http::{self, STREAM_HEAD, WRITE_TIMEOUT, mjpeg_part};
use agent_screen_model::model::DisplayId;
use agent_screen_model::web_preview::{PreviewToken, Route, render_not_found, render_page};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const STREAM_INTERVAL: Duration = Duration::from_millis(125);

async fn not_found(stream: &mut TcpStream) -> std::io::Result<()> {
    let body = render_not_found(
        "en",
        "This preview isn't available",
        "The display may have ended, or Agent Screen restarted. Ask the agent for a new link.",
    );
    preview_http::not_found(stream, &body).await
}

enum Target {
    Page {
        token: PreviewToken,
        label: String,
    },
    Frame(FrameSource),
    Stream {
        display: DisplayId,
        source: FrameSource,
    },
}

fn resolve_target(state: &ServerState, target: &str) -> Option<Target> {
    let reg = state.registry.lock();
    let (entry, token, route) = reg.tokens.resolve(target)?;
    let display = entry.display;
    let label = entry.label.clone();
    let source = reg.sources.get(&display)?.clone();
    Some(match route {
        Route::Page => Target::Page { token, label },
        Route::Frame => Target::Frame(source),
        Route::Stream => Target::Stream { display, source },
    })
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
        Target::Page { token, label } => {
            let body = render_page(token, &label, "en", "Read-only preview");
            preview_http::page(&mut stream, &body).await
        }
        Target::Frame(source) => {
            let jpeg = tokio::task::spawn_blocking(move || source()).await;
            let Ok(Ok(bytes)) = jpeg else {
                return not_found(&mut stream).await;
            };
            preview_http::jpeg(&mut stream, &bytes).await
        }
        Target::Stream { display, source } => {
            serve_mjpeg_stream(state, stream, display, source).await
        }
    }
}

async fn serve_mjpeg_stream(
    state: Arc<ServerState>,
    stream: TcpStream,
    display: DisplayId,
    source: FrameSource,
) -> std::io::Result<()> {
    let (mut reader, mut writer) = stream.into_split();
    if writer.write_all(STREAM_HEAD).await.is_err() {
        return Ok(());
    }

    let mut tick = tokio::time::interval(STREAM_INTERVAL);
    let mut disconnect_buf = [0u8; 32];
    loop {
        tokio::select! {
            eof = reader.read(&mut disconnect_buf) => {
                match eof {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            _ = tick.tick() => {
                if state.registry.lock().tokens.token_of(display).is_none() {
                    break;
                }
                let src = source.clone();
                let Ok(Ok(jpeg)) = tokio::task::spawn_blocking(move || src()).await else {
                    break;
                };
                let part = mjpeg_part(&jpeg);
                let write_ok = tokio::time::timeout(WRITE_TIMEOUT, async {
                    writer.write_all(&part).await?;
                    writer.flush().await
                })
                .await;
                if !matches!(write_ok, Ok(Ok(()))) {
                    break;
                }
            }
        }
    }
    Ok(())
}
