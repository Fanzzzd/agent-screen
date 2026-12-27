//! Which accessible root is a window's. An app is told by its process; its name
//! counts only when the bus could place every app and none is the window's.

use super::{
    ATSPI_REGISTRY_BUS, ATSPI_ROOT_PATH, AtspiRef, Connection, Context, Result, SwayWindow,
    get_children, get_name, patience,
};
use patience::{heard, is_error, within};
use tokio::task::JoinSet;

/// An app the registry knows, and its process where the bus could say.
pub(crate) struct App {
    pub(crate) at: AtspiRef,
    pub(crate) pid: Result<u32>,
}

fn atspi_app_matches_window(app_name: &str, window_app_id: &str) -> bool {
    let norm = |s: &str| s.trim().trim_end_matches(".desktop").to_ascii_lowercase();
    let (a, w) = (norm(app_name), norm(window_app_id));
    if a.is_empty() || w.is_empty() || w == "unknown" {
        return false;
    }
    if a == w {
        return true;
    }
    if a.contains('.') && w.contains('.') {
        return false;
    }
    a.rsplit('.').next() == w.rsplit('.').next()
}

/// The AT-SPI2 root of `window`. Only apps that can own it are asked, so one
/// that hangs elsewhere on the display holds up nothing.
pub(super) async fn find_window_accessible(
    conn: &Connection,
    window: &SwayWindow,
) -> Result<Option<AtspiRef>> {
    within(patience::LOOK, async {
        frame_among(conn, registered(conn).await?, window).await
    })
    .await
}

/// Every app of the registry that is still on the bus.
pub(crate) async fn registered(conn: &Connection) -> Result<Vec<App>> {
    let root = AtspiRef {
        bus_name: ATSPI_REGISTRY_BUS.to_string(),
        path: ATSPI_ROOT_PATH.to_string(),
    };
    let (listed, missing) = get_children(conn, &root)
        .await
        .map_err(heard)
        .context("the apps of the display could not be listed")?;
    let mut apps = Vec::new();
    for at in listed {
        match connection_pid(conn, &at.bus_name).await {
            Err(why) if is_error(&why, "NameHasNoOwner") => {}
            pid => apps.push(App {
                at,
                pid: pid.map_err(|why| heard(why.into())),
            }),
        }
    }
    if !missing.is_empty() {
        apps.push(App {
            at: root,
            pid: Err(anyhow::anyhow!("the registry did not list every app")),
        });
    }
    Ok(apps)
}

/// The root of `window` among `apps`. An error where the app that owns it may
/// be one that could not be asked: another app's window can look the same.
pub(crate) async fn frame_among(
    conn: &Connection,
    apps: Vec<App>,
    window: &SwayWindow,
) -> Result<Option<AtspiRef>> {
    let target_pid = u32::try_from(window.pid).ok();
    let (mut ours, mut others, mut unplaced) = (Vec::new(), Vec::new(), None);
    for App { at, pid } in apps {
        match pid {
            Ok(pid) if Some(pid) == target_pid => ours.push(at),
            Ok(_) => others.push(at),
            Err(why) => unplaced = Some(why),
        }
    }
    let found = if !ours.is_empty() {
        frame_by_pid(conn, ours, window).await?
    } else if let Some(why) = unplaced {
        return Err(why.context("an app of the display could not be identified"));
    } else {
        frame_by_name(conn, others, window).await?
    };
    if found.is_none() {
        tracing::debug!("no unambiguous AT-SPI2 match for {window:?}");
    }
    Ok(found)
}

/// The one of `frames` there is.
fn only(mut frames: Vec<AtspiRef>) -> Option<AtspiRef> {
    let last = frames.pop();
    last.filter(|_| frames.is_empty())
}

/// Every window of `app` and its title. One that could not be read may be the
/// window asked for, or a second like it, so it is an error.
async fn frames_of(conn: &Connection, app: &AtspiRef) -> Result<Vec<(String, AtspiRef)>> {
    let (listed, missing) = get_children(conn, app).await.map_err(heard)?;
    anyhow::ensure!(missing.is_empty(), "the app did not list all its windows");
    let mut frames = Vec::new();
    for frame in listed {
        frames.push((get_name(conn, &frame).await.map_err(heard)?, frame));
    }
    Ok(frames)
}

/// The window with the title of `window` in `apps`, all of its process, or
/// the only one they have.
async fn frame_by_pid(
    conn: &Connection,
    apps: Vec<AtspiRef>,
    window: &SwayWindow,
) -> Result<Option<AtspiRef>> {
    let (mut titled, mut all) = (Vec::new(), Vec::new());
    for app in apps {
        for (title, frame) in frames_of(conn, &app).await? {
            if !window.title.is_empty() && title == window.title {
                titled.push(frame.clone());
            }
            all.push(frame);
        }
    }
    Ok(only(if titled.is_empty() { all } else { titled }))
}

/// The only window titled as `window` in those of `apps` with the name of its
/// app. All are asked at once. One that does not say may own `window`, so its
/// error is the answer.
async fn frame_by_name(
    conn: &Connection,
    apps: Vec<AtspiRef>,
    window: &SwayWindow,
) -> Result<Option<AtspiRef>> {
    if window.title.is_empty() {
        return Ok(None);
    }
    let mut asks = JoinSet::new();
    for app in apps {
        let (conn, window) = (conn.clone(), window.clone());
        asks.spawn(async move {
            within(patience::CALL, app_frames_by_name(&conn, &app, &window)).await
        });
    }
    let mut titled = Vec::new();
    for frames in asks.join_all().await {
        titled.extend(frames.map_err(heard)?);
    }
    Ok(only(titled))
}

async fn app_frames_by_name(
    conn: &Connection,
    app: &AtspiRef,
    window: &SwayWindow,
) -> Result<Vec<AtspiRef>> {
    if !atspi_app_matches_window(&get_name(conn, app).await?, &window.app_id) {
        return Ok(Vec::new());
    }
    let mut frames = frames_of(conn, app).await?;
    frames.retain(|(title, _)| *title == window.title);
    Ok(frames.into_iter().map(|(_, frame)| frame).collect())
}

async fn connection_pid(conn: &Connection, bus_name: &str) -> zbus::Result<u32> {
    let bus = "org.freedesktop.DBus";
    conn.call_method(
        Some(bus),
        "/org/freedesktop/DBus",
        Some(bus),
        "GetConnectionUnixProcessID",
        &(bus_name,),
    )
    .await?
    .body()
    .deserialize()
}
