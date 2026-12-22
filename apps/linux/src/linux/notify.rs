//! Freedesktop desktop notifications on the host session D-Bus.
//!
//! Used for Help Requests and as the non-focus-stealing fallback when the host
//! compositor lacks `zwlr_layer_shell_v1` or `org.kde.StatusNotifierWatcher`
//! (for example vanilla GNOME).

use std::collections::HashMap;
use std::time::Duration;
use zbus::zvariant::Value;

const NOTIFY_TIMEOUT: Duration = Duration::from_secs(2);

/// Send a best-effort desktop notification on the user's host session bus.
pub(crate) async fn send_notification(summary: &str, body: &str, urgent: bool) {
    let work = async {
        let conn = zbus::Connection::session().await?;
        let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
        let urgency: u8 = if urgent { 2 } else { 1 };
        hints.insert("urgency", Value::U8(urgency));
        hints.insert("desktop-entry", Value::from("agent-screen"));
        let actions: Vec<&str> = Vec::new();
        let _id: u32 = conn
            .call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &(
                    "Agent Screen",
                    0_u32,
                    "agent-screen",
                    summary,
                    body,
                    actions,
                    hints,
                    if urgent { 0_i32 } else { 5_000_i32 },
                ),
            )
            .await?
            .body()
            .deserialize()?;
        anyhow::Ok(())
    };
    match tokio::time::timeout(NOTIFY_TIMEOUT, work).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => tracing::debug!("desktop notification unavailable: {err}"),
        Err(_) => tracing::debug!("desktop notification timed out"),
    }
}
