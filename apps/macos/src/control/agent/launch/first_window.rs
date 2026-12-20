//! Claims and hiding for the first window of a cold launch.

use crate::control::off;
use crate::mac::app;
use crate::mac::claims::WindowOwnerClaims;
use gpui::AsyncApp;
use std::time::Duration;

pub(super) async fn reserve_launch_windows(
    pid: i32,
    windowless: bool,
    cx: &mut AsyncApp,
) -> Option<WindowOwnerClaims> {
    if windowless {
        return None;
    }
    match off(cx, move || crate::mac::claims::reserve_window_owner(pid)).await {
        Ok(claims) if !claims.is_empty() => {
            tracing::debug!("launch: window owner reservation for pid {pid} applied");
            Some(claims)
        }
        Ok(_) => {
            tracing::debug!("launch: window owner reservations unsupported");
            None
        }
        Err(error) => {
            tracing::warn!("launch: window owner reservation for pid {pid} failed: {error}");
            None
        }
    }
}

pub(super) fn hide_while_starting(pid: i32, cx: &AsyncApp) -> gpui::Task<()> {
    app::hide(pid);
    let executor = cx.background_executor().clone();
    cx.background_executor().spawn(async move {
        loop {
            if !app::is_hidden(pid) {
                app::hide(pid);
            }
            executor.timer(Duration::from_millis(5)).await;
        }
    })
}
