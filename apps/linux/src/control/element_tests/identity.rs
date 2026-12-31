//! Two apps with the same name whose windows have the same titles.

use super::*;
use crate::linux::atspi::{frame_among, registered};

#[tokio::test(flavor = "multi_thread")]
async fn a_lookalike_never_stands_in_for_an_app_the_bus_could_not_place() {
    let desk = Desk::open().await;
    let display = desk.core.get_display(1).unwrap();
    let twin = app::serve(&display.env.atspi_address, &chat_app()).await;
    let bus_name = |app: &zbus::Connection| app.unique_name().unwrap().to_string();
    let (ours, twins) = (bus_name(&desk.app), bus_name(&twin));
    let windows = display.windows().unwrap();
    let window = windows.iter().find(|w| w.id == FIRST).unwrap();
    let pid = std::process::id();

    // Whose window is found, with what the bus says of each app's process.
    let found = async |our_pid: Option<u32>, twin_pid: Option<u32>| {
        let mut apps = registered(&twin).await.unwrap();
        assert_eq!(apps.len(), 2);
        for app in &mut apps {
            let said = if app.at.bus_name == ours {
                our_pid
            } else {
                twin_pid
            };
            app.pid = said.ok_or_else(|| anyhow::anyhow!("no answer"));
        }
        let frame = frame_among(&twin, apps, window).await;
        frame.map(|frame| frame.map(|frame| frame.bus_name))
    };
    // Only the other app says that it has such a window.
    *desk.world.stuck.lock() = &["Name"];
    found(None, Some(1)).await.unwrap_err();
    found(Some(2), Some(1)).await.unwrap_err();
    // Nor does one of the same process.
    found(Some(pid), Some(pid)).await.unwrap_err();
    *desk.world.stuck.lock() = &["GetChildren"];
    found(Some(pid), Some(pid)).await.unwrap_err();
    *desk.world.stuck.lock() = &[];
    found(None, None).await.unwrap_err();
    // An app of the window's own process needs no word on the others.
    assert_eq!(found(Some(pid), None).await.unwrap(), Some(ours.clone()));
    assert_eq!(found(Some(pid), Some(1)).await.unwrap(), Some(ours.clone()));
    assert_eq!(
        found(Some(1), Some(pid)).await.unwrap(),
        Some(twins.clone())
    );
    // Nothing tells these apart.
    assert_eq!(found(Some(pid), Some(pid)).await.unwrap(), None);
    assert_eq!(found(Some(1), Some(2)).await.unwrap(), None);

    // With one of them gone, the name is enough.
    let mut apps = registered(&twin).await.unwrap();
    apps.retain(|app| app.at.bus_name == twins);
    apps[0].pid = Ok(1);
    let frame = frame_among(&twin, apps, window).await.unwrap().unwrap();
    assert_eq!(frame.bus_name, twins);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_registry_that_cannot_be_asked_is_an_error() {
    let desk = Desk::open().await;
    let display = desk.core.get_display(1).unwrap();
    // A bus without one.
    let elsewhere = zbus::connection::Builder::address(display.env.dbus_address.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();
    assert!(registered(&elsewhere).await.is_err());
}
