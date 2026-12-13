pub(crate) mod agent;
mod app_notes;
mod debug;
#[cfg(debug_assertions)]
mod debug_visual;

/// Test hooks: debug builds, or `AGENTSCREEN_DEBUG=1`.
pub(crate) use debug::enabled as debug_methods;
pub(crate) mod front_hold;
mod front_queue;
pub(crate) mod phone;
pub(crate) mod server;
pub(crate) mod shared_app;
pub(crate) mod turn;
pub(crate) mod ui_bridge;
mod values;

/// Run `f`, which waits on another process, off the UI thread.
pub(super) async fn off<R: Send + 'static>(
    cx: &gpui::AsyncApp,
    f: impl FnOnce() -> R + Send + 'static,
) -> R {
    cx.background_executor().spawn(async move { f() }).await
}
