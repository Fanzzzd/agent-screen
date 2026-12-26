use super::{Window, all, why_away_on};
use crate::mac::{ax, cg};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::hosted_panel::{self, Attached, Departure, HostedPanel, Listed, Sheet};
use agent_screen_model::presence::{ClosedMarks, Presence};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

#[expect(
    clippy::disallowed_types,
    reason = "crates/model's sinks use std::sync::RwLock because parking_lot pulls libc, which model forbids"
)]
mod model_sinks {
    use crate::model::DisplayId;
    use agent_screen_model::model::{SessionDisplaysMap, UnheldMap};
    use std::collections::BTreeMap;
    use std::sync::{Arc, LazyLock, RwLock};

    /// Active window-to-display ownership snapshot bound directly to
    /// `Core::displays` (`Displays::bind_recorded_owners`, L3), so every
    /// `windows::on_display`, `counts`, dismissal, spare, and input-routing check
    /// resolves ownership with one rule (`effective_agent_display`, ADR 0018).
    pub(super) static RECORDED_OWNERS: LazyLock<Arc<RwLock<BTreeMap<u32, DisplayId>>>> =
        LazyLock::new(|| Arc::new(RwLock::new(BTreeMap::new())));

    pub(super) static SPACE_ELIGIBLE: LazyLock<
        Arc<RwLock<agent_screen_model::model::SpaceEligibleMap>>,
    > = LazyLock::new(|| Arc::new(RwLock::new(BTreeMap::new())));

    pub(super) static RECORDED_SERIALS: LazyLock<
        Arc<RwLock<agent_screen_model::model::RecordSerialsMap>>,
    > = LazyLock::new(|| Arc::new(RwLock::new(BTreeMap::new())));

    /// Live Agent Displays no Agent Session holds (`Displays::unheld_ids`), bound
    /// to `Core::displays`, for a give-back off the main thread.
    pub(super) static UNHELD: LazyLock<Arc<RwLock<UnheldMap>>> =
        LazyLock::new(|| Arc::new(RwLock::new(UnheldMap::new())));

    /// Each live Agent Display an Agent Session uses, with the session
    /// (`Displays::session_displays`), for the catches' threads.
    pub(super) static SESSION_DISPLAYS: LazyLock<Arc<RwLock<SessionDisplaysMap>>> =
        LazyLock::new(|| Arc::new(RwLock::new(SessionDisplaysMap::new())));

    pub(crate) fn session_displays_handle() -> Arc<RwLock<SessionDisplaysMap>> {
        SESSION_DISPLAYS.clone()
    }

    pub(crate) fn unheld_handle() -> Arc<RwLock<UnheldMap>> {
        UNHELD.clone()
    }

    pub(crate) fn recorded_owners_handle() -> Arc<RwLock<BTreeMap<u32, DisplayId>>> {
        RECORDED_OWNERS.clone()
    }

    pub(crate) fn space_eligible_handle() -> Arc<RwLock<agent_screen_model::model::SpaceEligibleMap>>
    {
        SPACE_ELIGIBLE.clone()
    }

    pub(crate) fn record_serials_handle() -> Arc<RwLock<agent_screen_model::model::RecordSerialsMap>>
    {
        RECORDED_SERIALS.clone()
    }
}

use model_sinks::{RECORDED_OWNERS, RECORDED_SERIALS, SESSION_DISPLAYS, SPACE_ELIGIBLE, UNHELD};
pub(crate) use model_sinks::{
    record_serials_handle, recorded_owners_handle, session_displays_handle, space_eligible_handle,
    unheld_handle,
};

/// The lifetime of live Agent Display `id` if no Agent Session holds it,
/// such as one the user made with Peek's +.
pub(crate) fn unheld_lifetime(id: DisplayId) -> Option<u64> {
    UNHELD.read().ok()?.get(&id).copied()
}

/// The other live Agent Displays of the session using `display`.
pub(crate) fn session_siblings(display: DisplayId) -> Vec<DisplayId> {
    let Ok(all) = SESSION_DISPLAYS.read() else {
        return Vec::new();
    };
    let Some(session) = all.get(&display) else {
        return Vec::new();
    };
    all.iter()
        .filter(|&(id, key)| *id != display && key == session)
        .map(|(id, _)| *id)
        .collect()
}

fn record_serial(display: DisplayId, window_id: u32) -> Option<(u64, u64, Option<u64>, bool)> {
    RECORDED_SERIALS
        .read()
        .ok()?
        .get(&(display, window_id))
        .copied()
}

/// Whether `(display, window_id)` still holds an active record matching
/// `(lifetime, serial, handing_over)` (#413).
pub(crate) fn has_record_serial(
    display: DisplayId,
    lifetime: u64,
    window_id: u32,
    serial: u64,
    handing_over: Option<u64>,
) -> bool {
    record_serial(display, window_id)
        .is_some_and(|(lt, s, ho, _)| (lt, s, ho) == (lifetime, serial, handing_over))
}

pub(crate) fn is_record_left(display: DisplayId, window_id: u32) -> bool {
    record_serial(display, window_id).is_some_and(|(_, _, _, left)| left)
}

pub(crate) fn space_eligible_owner(window_id: u32) -> Option<(DisplayId, i32)> {
    SPACE_ELIGIBLE
        .read()
        .ok()
        .and_then(|g| g.get(&window_id).copied())
}

pub(crate) fn recorded_owners_snapshot() -> BTreeMap<u32, DisplayId> {
    RECORDED_OWNERS
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub(crate) fn recorded_owner(window_id: u32) -> Option<DisplayId> {
    RECORDED_OWNERS
        .read()
        .ok()
        .and_then(|g| g.get(&window_id).copied())
}

pub(crate) fn online_display_areas() -> Vec<(DisplayId, Rect, bool)> {
    cg::active_displays()
        .into_iter()
        .map(|id| {
            (
                id,
                cg::display_bounds(id),
                cg::window_display_role(id) == crate::model::DisplayRole::Agent,
            )
        })
        .collect()
}

struct DisplayScope {
    display: DisplayId,
    area: Rect,
    is_agent: bool,
    others: Vec<Rect>,
}

impl DisplayScope {
    fn for_display(
        display: DisplayId,
        online_displays: &[(DisplayId, Rect, bool)],
    ) -> Option<Self> {
        let &(_, area, is_agent) = online_displays.iter().find(|&&(id, _, _)| id == display)?;
        let others = if is_agent {
            Vec::new()
        } else {
            online_displays
                .iter()
                .filter(|&&(id, _, _)| id != display)
                .map(|&(_, r, _)| r)
                .collect()
        };
        Some(Self {
            display,
            area,
            is_agent,
            others,
        })
    }

    fn contains(
        &self,
        window_id: u32,
        bounds: &Rect,
        online_displays: &[(DisplayId, Rect, bool)],
        recorded_owners: &BTreeMap<u32, DisplayId>,
    ) -> bool {
        if !self.is_agent {
            return belongs(bounds, &self.area, &self.others);
        }
        agent_screen_model::arrangement::effective_agent_display(
            bounds,
            online_displays,
            recorded_owners.get(&window_id).copied(),
        )
        .is_some_and(|(owner, _)| owner == self.display)
    }
}

/// Pure ownership filter used by `on_display`, `counts`, and unit tests.
pub(crate) fn filter_on_display(
    display: DisplayId,
    windows: &[Window],
    online_displays: &[(DisplayId, Rect, bool)],
    recorded_owners: &BTreeMap<u32, DisplayId>,
) -> Vec<Window> {
    let Some(scope) = DisplayScope::for_display(display, online_displays) else {
        return Vec::new();
    };
    windows
        .iter()
        .filter(|w| {
            scope.contains(
                w.target.window_id,
                &w.bounds,
                online_displays,
                recorded_owners,
            )
        })
        .map(|w| Window {
            bounds: w.bounds.offset(-scope.area.x, -scope.area.y),
            off_display: scope.is_agent && !w.bounds.intersects(&scope.area),
            ..w.clone()
        })
        .collect()
}

/// Pure check returning every display in `ids` whose online bounds are
/// physically covered by any window in `windows` (center on the display or more
/// than half of the window's area on it, `M1`), regardless of recorded
/// ownership (`L4`). Prevents `pick_spare` from handing out a spare covered by
/// another display's unshifted recorded window without flagging narrow edge
/// overhangs from an adjacent display.
pub(crate) fn physically_occupied_displays(
    ids: &[DisplayId],
    windows: &[Window],
    online_displays: &[(DisplayId, Rect, bool)],
) -> HashSet<DisplayId> {
    ids.iter()
        .copied()
        .filter(|&id| {
            online_displays
                .iter()
                .find(|&&(oid, _, _)| oid == id)
                .is_some_and(|&(_, area, _)| {
                    windows
                        .iter()
                        .any(|w| agent_screen_model::spares::window_covers_spare(&w.bounds, &area))
                })
        })
        .collect()
}

/// Whether a window with `bounds` is on the display covering `area`: it
/// overlaps it, and no other display holds its center instead.
fn belongs(bounds: &Rect, area: &Rect, others: &[Rect]) -> bool {
    agent_screen_model::arrangement::window_belongs_to_area(bounds, area, others)
}

pub(super) fn other_displays(display: DisplayId) -> Vec<Rect> {
    cg::active_displays()
        .into_iter()
        .filter(|&d| d != display)
        .map(cg::display_bounds)
        .collect()
}

/// How many windows each of `displays` shows, by `filter_on_display`. A
/// display missing from `online` is left out: macOS didn't list it, or its
/// list failed, so its count is unknown, not 0 (#453).
pub(super) fn counts_on(
    displays: &[DisplayId],
    windows: &[Window],
    online: &[(DisplayId, Rect, bool)],
    owners: &BTreeMap<u32, DisplayId>,
) -> HashMap<DisplayId, usize> {
    displays
        .iter()
        .filter(|&&id| online.iter().any(|&(o, _, _)| o == id))
        .map(|&id| (id, filter_on_display(id, windows, online, owners).len()))
        .collect()
}

/// How many windows each online display has (`counts_on`), plus which
/// displays have any window physically intersecting their viewport (`L4`).
pub(crate) fn counts_and_physical(
    displays: &[DisplayId],
) -> (HashMap<DisplayId, usize>, HashSet<DisplayId>) {
    if displays.is_empty() {
        return (HashMap::new(), HashSet::new());
    }
    let windows = all();
    let online = online_display_areas();
    let owners = recorded_owners_snapshot();
    let counts = counts_on(displays, &windows, &online, &owners);
    let physical = physically_occupied_displays(displays, &windows, &online);
    (counts, physical)
}

/// How many windows each display has, from one window list and one display
/// layout snapshot, honoring `RECORDED_OWNERS` (ADR 0018).
pub(crate) fn counts(displays: &[DisplayId]) -> HashMap<DisplayId, usize> {
    counts_and_physical(displays).0
}

/// Windows on a display, with display-relative bounds, resolved through
/// `effective_agent_display` and `RECORDED_OWNERS` (ADR 0018).
pub(crate) fn on_display(display: DisplayId) -> Vec<Window> {
    on_display_in(display, &all())
}

/// `on_display`, by a window list (`all`) the caller read.
pub(crate) fn on_display_in(display: DisplayId, windows: &[Window]) -> Vec<Window> {
    let online = online_display_areas();
    let owners = recorded_owners_snapshot();
    let on = filter_on_display(display, windows, &online, &owners);
    note_seen(display, &on);
    on
}

/// Whether `target` is physically located on `display` by on-screen geometry
/// alone, ignoring `RECORDED_OWNERS` (#414).
pub(crate) fn physically_on_display(display: DisplayId, target: WindowTarget) -> bool {
    let windows = all();
    let online = online_display_areas();
    let owners = BTreeMap::new();
    filter_on_display(display, &windows, &online, &owners)
        .into_iter()
        .any(|w| w.target == target)
}

/// The Open and Save panels on `display` that keep one of the apps `pids`
/// from taking input (`agent_screen_model::hosted_panel`): drawn by another
/// process at the frame of a window Accessibility can't move. Blocking: two
/// window lists, and with a candidate its app's own list and Accessibility
/// reads of the app.
pub(crate) fn hosted_panels_on(display: DisplayId, pids: &[i32]) -> Vec<HostedPanel> {
    if pids.is_empty() {
        return Vec::new();
    }
    let shown = on_display(display);
    if !shown.iter().any(|w| pids.contains(&w.target.pid)) {
        return Vec::new();
    }
    let area = cg::display_bounds(display);
    let mut panels = panels_among(&shown, area, &cg::remote_panels(), pids);
    let unmovable = crate::mac::input::unmovable_hosts(panels.iter().map(|p| p.target));
    panels.retain(|p| unmovable.contains(&p.target.window_id));
    let ids: HashSet<u32> = panels.iter().map(|p| p.target.window_id).collect();
    if panels.is_empty() {
        return panels;
    }
    let on_screen = cg::on_screen_ids();
    let mut sheets_on: HashMap<u32, Vec<Sheet>> = HashMap::new();
    for panel in &mut panels {
        let WindowTarget { pid, window_id: id } = panel.target;
        panel.beside = siblings(pid, &shown, &cg::windows_of(pid), &on_screen, |window| {
            cg::space_count(window) == 0
        });
        panel.beside.retain(|w| !ids.contains(w));
        let ancestors = cg::window_ancestors(id).map(|mut windows| {
            windows.retain(|w| !ids.contains(w));
            windows
        });
        let mut sheets = Vec::new();
        for &window_id in &panel.beside {
            let on = sheets_on.entry(window_id).or_insert_with(|| {
                ax::sheets(WindowTarget { pid, window_id })
                    .unwrap_or_else(|_| vec![Sheet::unread(window_id)])
            });
            sheets.extend(on.iter().copied());
        }
        sheets.retain(|s| s.window.is_none_or(|w| w == id || !ids.contains(&w)));
        let frame = shown
            .iter()
            .find(|w| w.target == panel.target)
            .map(|w| w.bounds.offset(area.x, area.y));
        if let Some(frame) = frame {
            panel.attached =
                hosted_panel::attached((id, frame), ancestors.as_deref(), &panel.beside, &sheets);
        }
    }
    panels
}

/// The windows of app `pid` that a panel on a display may belong to: those
/// `shown` there, and of all it has `listed` those a user would find again,
/// minimized, hidden or on another Space. One its app `ordered_out` is none.
pub(super) fn siblings(
    pid: i32,
    shown: &[Window],
    listed: &[cg::WindowInfo],
    on_screen: &HashSet<u32>,
    ordered_out: impl Fn(u32) -> bool,
) -> Vec<u32> {
    let here = shown.iter().map(|w| w.target).filter(|t| t.pid == pid);
    let out_of_sight = listed.iter().filter(|w| {
        w.target.pid == pid
            && (0..=8).contains(&w.layer)
            && w.bounds.width > 40.0
            && w.bounds.height > 40.0
            && !on_screen.contains(&w.target.window_id)
            && !ordered_out(w.target.window_id)
    });
    let ids: std::collections::BTreeSet<u32> = here
        .chain(out_of_sight.map(|w| w.target))
        .map(|t| t.window_id)
        .collect();
    ids.into_iter().collect()
}

/// The windows of `shown`, as `on_display` lists a display covering `area`,
/// that `views` draw for the apps `pids`.
pub(super) fn panels_among(
    shown: &[Window],
    area: Rect,
    views: &[cg::WindowInfo],
    pids: &[i32],
) -> Vec<HostedPanel> {
    // Recorded here, but elsewhere by now: no panel left on the display.
    let here: Vec<&Window> = shown.iter().filter(|w| !w.off_display).collect();
    let listed: Vec<Listed> = here
        .iter()
        .map(|w| Listed {
            target: w.target,
            frame: w.bounds.offset(area.x, area.y),
            layer: w.layer,
        })
        .collect();
    let views: Vec<Listed> = views
        .iter()
        .map(|v| Listed {
            target: v.target,
            frame: v.bounds,
            layer: v.layer,
        })
        .collect();
    hosted_panel::pair(&listed, &views, pids)
        .into_iter()
        .map(|i| HostedPanel {
            target: here[i].target,
            app: here[i].app.clone(),
            size: (here[i].bounds.width, here[i].bounds.height),
            attached: Attached::Unknown,
            beside: Vec::new(),
        })
        .collect()
}

/// Where `target` is once its app left `display`
/// (`agent_screen_model::hosted_panel::settled`): a sheet follows its window
/// a moment later, and one `AeroSpace` just filed moves with its next
/// refresh. Blocking for up to 2 s.
pub(crate) fn departure(display: DisplayId, target: WindowTarget) -> Departure {
    let start = std::time::Instant::now();
    loop {
        let seen = placed(display, target, &all(), &online_display_areas())
            .unwrap_or_else(|| off_screen_departure(display, target));
        let waited = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        if let Some(settled) = hosted_panel::settled(seen, waited) {
            return settled;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Whether one of `targets`, which returned, still shows on `display`: one
/// `AeroSpace` just filed moves with its next refresh. Blocking for up to
/// 2 s, and only while one does.
pub(crate) fn any_still_shows(display: DisplayId, targets: &[WindowTarget]) -> bool {
    let start = std::time::Instant::now();
    let long_enough = std::time::Duration::from_millis(hosted_panel::CONFIRM_MS);
    while any_shows_among(display, targets, &all(), &online_display_areas()) {
        if start.elapsed() >= long_enough {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

pub(super) fn any_shows_among(
    display: DisplayId,
    targets: &[WindowTarget],
    windows: &[Window],
    online: &[(DisplayId, Rect, bool)],
) -> bool {
    targets
        .iter()
        .any(|&t| placed(display, t, windows, online) == Some(Departure::Here))
}

/// What shows that an on-screen window already left a display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeftWhen {
    /// It is off the display, wherever it is: an ordinary window may sit in
    /// `AeroSpace`'s closet, which no display list has.
    OffDisplay,
    /// An ordinary window after a failed Transit move. Its disappearance
    /// can be a side effect of the move.
    AfterTransit,
    /// It is on another listed display, for a Hosted Panel.
    OnAnother,
}

/// Whether on-screen `target` left `display`. Blocking.
pub(crate) fn already_left(display: DisplayId, target: WindowTarget, when: LeftWhen) -> bool {
    left_when(when, display, target, &all(), &online_display_areas())
}

pub(super) fn left_when(
    when: LeftWhen,
    display: DisplayId,
    target: WindowTarget,
    windows: &[Window],
    online: &[(DisplayId, Rect, bool)],
) -> bool {
    match placed(display, target, windows, online) {
        Some(Departure::Left) => true,
        Some(Departure::Unknown) => when != LeftWhen::OnAnother,
        Some(Departure::Here) | None => false,
    }
}

/// Where on-screen `target` is, from `display`, or None when `windows`
/// doesn't list it.
pub(super) fn placed(
    display: DisplayId,
    target: WindowTarget,
    windows: &[Window],
    online: &[(DisplayId, Rect, bool)],
) -> Option<Departure> {
    let window = windows.iter().find(|w| w.target == target)?;
    let on = |id| {
        window_belongs_on_display(
            id,
            target.window_id,
            &window.bounds,
            online,
            &BTreeMap::new(),
        )
    };
    Some(if on(display) {
        Departure::Here
    } else if online.iter().any(|&(id, _, _)| on(id)) {
        Departure::Left
    } else {
        Departure::Unknown
    })
}

/// Where a window no screen shows is, from `display`: minimized or on
/// another Space, its Spaces still name its display.
fn off_screen_departure(display: DisplayId, target: WindowTarget) -> Departure {
    let spaces = cg::window_spaces(target.window_id);
    let own = cg::display_uuid(display);
    let is_own = |uuid: &str| {
        own.as_ref()
            .is_some_and(|own| uuid.eq_ignore_ascii_case(own))
    };
    // macOS gives a lost display's Spaces to another one: a Space tells only
    // while the display has its own.
    let displays = cg::display_spaces()
        .filter(|displays| displays.iter().any(|d| is_own(&d.uuid)))
        .unwrap_or_default();
    let exists = cg::window_exists(target.window_id);
    hosted_panel::departed_off_screen(exists, spaces.as_deref(), |space| {
        displays
            .iter()
            .any(|d| !is_own(&d.uuid) && (d.current == space || d.user_spaces.contains(&space)))
    })
}

/// Which virtual Agent Display `target` physically sits on right now, purely
/// from window and display geometry (ignoring `RECORDED_OWNERS`).
pub(crate) fn physical_display_of(target: WindowTarget) -> Option<DisplayId> {
    let window = all().into_iter().find(|w| w.target == target)?;
    let online = online_display_areas();
    agent_screen_model::arrangement::effective_agent_display(&window.bounds, &online, None)
        .map(|(id, _)| id)
}

/// Windows on a physical User Display, including system permission dialogs,
/// alerts and modal panels above layer 8 (excluding the menu bar and status
/// items at layers 24-25).
pub(crate) fn on_user_display(display: DisplayId) -> Vec<Window> {
    let windows: Vec<Window> = cg::on_screen_where(|_, layer, bounds| {
        (0..1000).contains(&layer)
            && layer != 24
            && layer != 25
            && bounds.width > 40.0
            && bounds.height > 40.0
    })
    .into_iter()
    .map(|w| Window {
        target: w.target,
        app: w.owner_name,
        title: w.title,
        bounds: w.bounds,
        layer: w.layer,
        off_display: false,
    })
    .collect();
    let online = online_display_areas();
    let owners = BTreeMap::new();
    filter_on_display(display, &windows, &online, &owners)
}

/// The display each window was last listed on by `on_display`, and the
/// window as listed, so a window that goes out of sight without closing is
/// still that display's to describe (`held_off_screen`), whether or not a
/// record holds it: a window an app opened straight onto the display has
/// none. The window server's lists leave out a hidden or minimized window,
/// so this is where its app and title come from. A window leaves it when
/// it closes, shows elsewhere, or goes home (`forget_seen`).
static LAST_SEEN: LazyLock<parking_lot::Mutex<HashMap<u32, (DisplayId, Window)>>> =
    LazyLock::new(Default::default);

/// Recorded windows `held_off_screen` found closed, skipped until they
/// show on screen again.
static CLOSED: LazyLock<parking_lot::Mutex<ClosedMarks>> = LazyLock::new(Default::default);

fn note_seen(display: DisplayId, windows: &[Window]) {
    let mut seen = LAST_SEEN.lock();
    // Closed windows leave at the next look; this bounds what never does.
    if seen.len() > 4096 {
        seen.clear();
    }
    for w in windows {
        seen.insert(w.target.window_id, (display, w.clone()));
    }
}

/// The window went home or to the user: it is no display's to describe.
pub(crate) fn forget_seen(window: u32) {
    LAST_SEEN.lock().remove(&window);
}

/// The window as display `display` last listed it.
pub(crate) fn seen_on(display: DisplayId, window: u32) -> Option<Window> {
    LAST_SEEN
        .lock()
        .get(&window)
        .filter(|(d, _)| *d == display)
        .map(|(_, w)| w.clone())
}

/// Whether `window_id` is currently on `display` (honoring `RECORDED_OWNERS`,
/// ADR 0018) or on screen elsewhere, using one zero-string-allocation
/// WindowServer scan instead of `on_display` + `cg::on_screen_ids`.
pub(crate) fn window_presence(display: DisplayId, window_id: u32) -> (bool, bool) {
    let Some((pid, layer, bounds)) = cg::on_screen_window_frame(window_id) else {
        return (false, false);
    };
    let own = crate::num::own_pid();
    let eligible =
        pid != own && (0..=8).contains(&layer) && bounds.width > 40.0 && bounds.height > 40.0;
    if !eligible {
        return (false, true);
    }
    let online = online_display_areas();
    let owners = recorded_owners_snapshot();
    let here = window_belongs_on_display(display, window_id, &bounds, &online, &owners);
    (here, !here)
}

/// Where `target`, a window display `display` holds, is now
/// (`agent_screen_model::presence`). Blocking: one on-screen scan; off
/// screen, one SkyLight call, whose Space count says whether the window
/// still exists (the window server's lists leave out a hidden or
/// minimized window), and for one that does an Accessibility read.
pub(crate) fn presence(display: DisplayId, target: WindowTarget) -> Presence {
    let (here, elsewhere) = window_presence(display, target.window_id);
    off_screen_presence(here, elsewhere, target)
}

fn off_screen_presence(here: bool, elsewhere: bool, target: WindowTarget) -> Presence {
    let spaces = std::cell::Cell::new((-1, -1));
    Presence::of(
        here,
        elsewhere,
        || {
            spaces.set(cg::spaces(target.window_id));
            // On no Space it is gone. -1: SkyLight can't say, so
            // Accessibility is asked.
            spaces.get().0 != 0
        },
        || why_away_on(target, spaces.get()),
    )
}

/// The windows display `display` holds, by the records' `recorded` or as
/// it last listed them, other than `shown` and `not_its`, that are open but
/// show nowhere: minimized, of a hidden app, or on a Space no display
/// shows (`agent_screen_model::presence`). Nothing to ask while every one
/// shows; then one id scan, and for each one off screen a SkyLight call,
/// and an Accessibility read for one that still exists. A window found
/// closed is skipped until it shows on screen again (`ClosedMarks`).
/// Blocking.
pub(crate) fn held_off_screen(
    display: DisplayId,
    recorded: &[WindowTarget],
    shown: &HashSet<u32>,
    not_its: &HashSet<u32>,
) -> Vec<(Window, Presence)> {
    let mut held: BTreeMap<u32, Option<Window>> =
        recorded.iter().map(|t| (t.window_id, None)).collect();
    for (w, (d, window)) in LAST_SEEN.lock().iter() {
        if *d == display {
            held.insert(*w, Some(window.clone()));
        }
    }
    held.retain(|w, _| !shown.contains(w) && !not_its.contains(w));
    if held.is_empty() {
        return Vec::new();
    }
    let on = cg::on_screen_ids();
    {
        let mut closed = CLOSED.lock();
        held.retain(|w, _| !closed.skip(*w, on.contains(w)));
    }
    let looked: Vec<(u32, Option<Window>, WindowTarget, Presence)> = held
        .into_iter()
        .filter_map(|(w, window)| {
            let target = window
                .as_ref()
                .map(|w| w.target)
                .or_else(|| recorded.iter().find(|t| t.window_id == w).copied())?;
            let presence = off_screen_presence(false, on.contains(&w), target);
            Some((w, window, target, presence))
        })
        .collect();
    {
        let mut closed = CLOSED.lock();
        for (w, _, _, presence) in &looked {
            closed.note(*w, *presence);
        }
    }
    looked
        .into_iter()
        .filter_map(|(w, window, target, presence)| {
            let Some(_) = presence.off_screen() else {
                // On screen elsewhere, or closed: no longer this display's
                // to describe.
                if matches!(presence, Presence::Elsewhere | Presence::Closed) {
                    forget_seen(w);
                }
                return None;
            };
            let window = window.unwrap_or_else(|| Window {
                target,
                app: crate::mac::app::name(target.pid).unwrap_or_default(),
                title: String::new(),
                bounds: Rect::new(0.0, 0.0, 0.0, 0.0),
                layer: 0,
                off_display: false,
            });
            Some((window, presence))
        })
        .collect()
}

pub(super) fn window_belongs_on_display(
    display: DisplayId,
    window_id: u32,
    bounds: &Rect,
    online_displays: &[(DisplayId, Rect, bool)],
    recorded_owners: &BTreeMap<u32, DisplayId>,
) -> bool {
    DisplayScope::for_display(display, online_displays)
        .is_some_and(|scope| scope.contains(window_id, bounds, online_displays, recorded_owners))
}

/// Pop-ups on a display, open or fading out, front to back: menus at the
/// pop-up menu level (kCGPopUpMenuWindowLevel), as a web page's select
/// shows, and pop-ups an app draws itself, as a chat app's profile card
/// (`agent_screen_model::open_menu::Menu::of`).
pub(crate) fn menus_on(display: DisplayId) -> Vec<agent_screen_model::open_menu::Menu> {
    agent_screen_model::open_menu::popups(&cg::on_screen_listed(), cg::display_bounds(display))
}

/// The open menus on `display` after an input, the menus the agent's next
/// input may be meant for. A menu that was open before it (`seen`) and is
/// still opaque may be flashing the item the input chose: look again for
/// a moment, unless `waited`, until it fades out or the moment is over
/// (`agent_screen_model::open_menu`). Blocks for up to 300 ms.
pub(crate) fn menus_after_input(display: DisplayId, seen: &[u32], waited: bool) -> Vec<u32> {
    use agent_screen_model::open_menu::{CLOSING_WAIT_MS, LOOK_EVERY_MS, after_input};
    let until = std::time::Instant::now() + std::time::Duration::from_millis(CLOSING_WAIT_MS);
    let mut waited = waited;
    loop {
        if let Some(open) = after_input(seen, &menus_on(display), waited) {
            return open;
        }
        std::thread::sleep(std::time::Duration::from_millis(LOOK_EVERY_MS));
        waited = std::time::Instant::now() >= until;
    }
}
