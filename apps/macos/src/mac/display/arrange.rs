use super::config::{Config, FOR_SESSION, PERMANENTLY};
use super::{SERIALS, VirtualDisplay, knob};
use crate::mac::cg;
use agent_screen_model::arrangement;
/// Displays that got a taken unit number, kept online while Agent Screen has
/// displays. WindowServer numbers a new display by how many are online, so
/// once a unit is gone from the middle, as when the user unplugs a monitor
/// that came before AeroSpace's closet, every new display gets a taken one.
/// Making it again and releasing the twin each time is two display changes
/// more, and each change moves the other displays and may drop their
/// windows on the user's screen. A kept twin fills the gap.
pub(super) static FILLERS: parking_lot::Mutex<Vec<VirtualDisplay>> =
    parking_lot::Mutex::new(Vec::new());
pub(super) const MAX_FILLERS: usize = 2;

/// Whether `id` is one of this instance's displays, Spares included: an
/// Agent Screen display whose serial this app holds. `Serial::lease` skips
/// the serials of other instances' displays.
pub(crate) fn is_ours(id: u32) -> bool {
    cg::is_agent_screen(id) && SERIALS.lock().contains(&cg::serial(id))
}

/// Ids of the kept twins.
pub(crate) fn filler_ids() -> Vec<u32> {
    FILLERS.lock().iter().map(|d| d.id).collect()
}

/// The fillers, each with its serial and the first of its range.
pub(crate) fn fillers() -> Vec<(u32, (u32, u32))> {
    let fillers = FILLERS.lock();
    fillers
        .iter()
        .filter_map(|d| Some((d.id, d.lease()?)))
        .collect()
}

/// They went, whatever the old side says.
pub(crate) fn drop_fillers() {
    let gone = std::mem::take(&mut *FILLERS.lock());
    drop(gone);
}

pub(crate) fn add_filler(display: VirtualDisplay) {
    FILLERS.lock().push(display);
}

/// Whether `id` shares its unit number with a display of Agent Screen's,
/// any instance's. Capture refuses both of a pair, so a filler like that
/// would leave a display in use with no picture for as long as it stays.
pub(super) fn twins_ours(id: u32) -> bool {
    cg::unit_twin(id).is_some_and(cg::is_agent_screen)
}

/// Release kept twins that share a unit number with a display of Agent
/// Screen's: the displays changed, and a filler that filled a gap may now
/// pair with one in use. One frozen on the old side stays: it takes part in
/// the arrangement, and a busy display may hang on it (ADR 0026).
/// `virtual_ids` are this instance's displays.
pub(crate) fn release_fillers_twinning_ours(virtual_ids: &[u32]) {
    if filler_ids().is_empty() {
        return;
    }
    let old = old_side(virtual_ids);
    let mut fillers = FILLERS.lock();
    let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut *fillers)
        .into_iter()
        .partition(|f| twins_ours(f.id) && !old.frozen(f.id));
    *fillers = kept;
    drop(fillers);
    for filler in gone {
        tracing::warn!(
            "released filler {}: it shared a unit number with an Agent Display",
            filler.id
        );
        crate::lifecycle::note("released", filler.id, "filler twinning an agent display");
    }
}

/// Release the kept twins, once Agent Screen has no other display, but
/// those `old` keeps on the old side (`OldSide::stays`). Whether one went.
pub(crate) fn release_fillers(old: &arrangement::OldSide) -> bool {
    let mut fillers = FILLERS.lock();
    let (kept, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut *fillers)
        .into_iter()
        .partition(|f| old.stays(f.id));
    *fillers = kept;
    drop(fillers);
    for filler in &gone {
        crate::lifecycle::note("released", filler.id, "filler");
    }
    !gone.is_empty()
}

/// Park Agent Screen's displays where `arrangement::plan` puts them: a
/// compact grid off a top corner of the user's displays, on the side the
/// user picked (`side`), out of the real cursor's way.
///
/// True once display `id` sits somewhere `arrangement::out_of_the_way`
/// accepts, or stays frozen on the other side (`arrangement::OldSide`), the
/// plan or wherever macOS attached it instead, and is attached to the
/// user's displays (`arrangement::attached`). A display
/// WindowServer has only just added ignores the configuration, so callers
/// try again.
pub(crate) fn tuck_away(id: u32, virtual_ids: &[u32]) -> bool {
    tuck_away_restoring(id, virtual_ids, &[], &[])
}

/// Where every display is now, to put back with `tuck_away_restoring`.
pub(crate) fn origins() -> Vec<(u32, (f64, f64))> {
    cg::active_displays()
        .into_iter()
        .map(|d| {
            let b = cg::display_bounds(d);
            (d, (b.x, b.y))
        })
        .collect()
}

/// `tuck_away` for a display just made, putting the other displays back
/// where `before` had them in the same change. macOS adds a display beside
/// the main one and moves a display already there out of its way, then
/// remembers that arrangement for this set of displays: without this, the
/// user's monitor would stay moved, and move again each time. `arriving`
/// are the displays just made, which park on the current side wherever
/// macOS put them (`OldSide::arriving`).
pub(super) fn tuck_away_restoring(
    id: u32,
    virtual_ids: &[u32],
    before: &[(u32, (f64, f64))],
    arriving: &[u32],
) -> bool {
    if knob("AGENTSCREEN_NO_PARK").is_some() {
        return true;
    }
    let online = cg::active_displays();
    // A display of ours that floated before stays where macOS attached it.
    let restore = arrangement::put_back(&screens(&online, virtual_ids, &[]), before, id);
    let screens = screens(&online, virtual_ids, &restore);
    let mut moves: Vec<(u32, (f64, f64))> = plan(&screens, arriving)
        .into_iter()
        .filter(|&(d, (x, y))| {
            let now = cg::display_bounds(d);
            (now.x, now.y) != (x, y)
        })
        .collect();
    for &(d, pos) in &restore {
        if !moves.iter().any(|&(m, _)| m == d) {
            moves.push((d, pos));
        }
    }
    if !restore.is_empty() {
        tracing::info!("display {id}: putting back displays macOS moved for it: {restore:?}");
    }
    if !moves.is_empty()
        && let Ok(mut config) = Config::begin()
    {
        for &(d, (x, y)) in &moves {
            config.origin(d, crate::num::trunc_i32(x), crate::num::trunc_i32(y));
        }
        // For this session only. Made permanent, macOS took a second
        // longer to finish, 2.3 s against 1.3 s, and still showed the
        // next display with the serial at its default spot first.
        config.complete(FOR_SESSION);
    }
    let after = cg::active_displays();
    let restored = restore.iter().all(|&(d, (x, y))| {
        let now = cg::display_bounds(d);
        !after.contains(&d) || (now.x, now.y) == (x, y)
    });
    let screens = self::screens(&after, virtual_ids, &[]);
    // Attached too: a display verified floating moved at the next display
    // change, and the next creation could never put it back.
    !parking_refused()
        && restored
        && placed(id, &screens, arriving)
        && arrangement::attached(id, &screens)
}

/// Why the user's arrangement from the Displays window didn't apply.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ArrangeError {
    /// macOS refused the display configuration, with its `CGError`.
    #[error("macOS refused the display configuration (CGError {0})")]
    Refused(i32),
    /// A display to move is no longer online, or is no user display.
    #[error("display list changed during arrangement")]
    Changed,
    /// macOS took the configuration but put display `id` elsewhere.
    #[error("macOS placed display {0} elsewhere")]
    Moved(u32),
}

/// Move the user's displays to `origins`, the main display at 0,0, in one
/// display configuration, and park this instance's displays off the new
/// arrangement in the same configuration, so no Agent Display ever meets
/// a moved screen along an edge. Stored permanently, as System Settings
/// stores the user's arrangement. Runs on the display worker
/// (`configure`): the configuration waits on WindowServer.
pub(crate) fn arrange(
    tiles: &[agent_screen_model::display_drag::Tile],
    virtual_ids: &[u32],
) -> Result<(), ArrangeError> {
    let online = cg::active_displays();
    let mut live_editable: Vec<u32> = online
        .iter()
        .copied()
        .filter(|&d| !cg::is_agent_screen(d) && !cg::is_closet(d) && cg::mirrors(d).is_none())
        .collect();
    live_editable.sort_unstable();
    let mut draft_ids: Vec<u32> = tiles.iter().map(|t| t.id).collect();
    draft_ids.sort_unstable();
    draft_ids.dedup();
    if tiles.is_empty()
        || draft_ids != live_editable
        || tiles.iter().any(|t| {
            let now = cg::display_bounds(t.id);
            (now.width - t.rect.width).abs() > 0.5 || (now.height - t.rect.height).abs() > 0.5
        })
        || !agent_screen_model::display_drag::valid(tiles)
    {
        return Err(ArrangeError::Changed);
    }
    let origins: Vec<(u32, (f64, f64))> =
        tiles.iter().map(|t| (t.id, (t.rect.x, t.rect.y))).collect();
    let screens = screens(&online, virtual_ids, &origins);
    let parked = plan(&screens, &[]);
    let mut config = Config::begin().map_err(ArrangeError::Refused)?;
    for &(d, (x, y)) in origins.iter().chain(&parked) {
        let err = config.origin(
            d,
            crate::num::trunc_i32(x.round()),
            crate::num::trunc_i32(y.round()),
        );
        if err != 0 {
            config.cancel();
            tracing::warn!("arrangement {origins:?}: stage display {d} refused ({err})");
            return Err(ArrangeError::Refused(err));
        }
    }
    let code = config.complete(PERMANENTLY);
    if code != 0 {
        tracing::warn!("arrangement {origins:?}: refused ({code})");
        return Err(ArrangeError::Refused(code));
    }
    tracing::info!("arrangement: user displays {origins:?}, Agent Displays {parked:?}");
    // WindowServer reports the new bounds a moment after the change.
    let started = std::time::Instant::now();
    loop {
        let off = origins.iter().find(|&&(d, (x, y))| {
            let now = cg::display_bounds(d);
            (now.x - x).abs() > 0.5 || (now.y - y).abs() > 0.5
        });
        match off {
            None => return Ok(()),
            Some(&(d, _)) if started.elapsed().as_secs() >= 3 => {
                tracing::warn!(
                    "arrangement: display {d} is at {:?}, not where it was put",
                    cg::display_bounds(d)
                );
                return Err(ArrangeError::Moved(d));
            }
            Some(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
}

/// The side Agent Screen's displays park on, and the displays of ours that
/// are busy: with a session (`in_use`), or with windows left on a spare or
/// ended display (`with_windows`). While one of them sits on the old side
/// after a change of side, that side is frozen (`arrangement::OldSide`).
/// `Core` sets them; the display worker reads them, and so does every
/// release and hand-out path, at the moment it acts (`old_side`).
struct Parking {
    side: arrangement::Side,
    in_use: Vec<u32>,
    with_windows: Vec<u32>,
    /// False from a change of side until a probe has counted the windows on
    /// the unused displays: till then the old side stays whole
    /// (`OldSide::unprobed`).
    probed: bool,
}

static PARKING: parking_lot::Mutex<Parking> = parking_lot::Mutex::new(Parking {
    side: arrangement::Side::Right,
    in_use: Vec::new(),
    with_windows: Vec::new(),
    probed: true,
});

fn parking() -> parking_lot::MutexGuard<'static, Parking> {
    PARKING.lock()
}

/// The side the user picked for Agent Displays.
pub(crate) fn side() -> arrangement::Side {
    parking().side
}

/// The side at launch, from the setting's file.
pub(crate) fn set_side(side: arrangement::Side) {
    parking().side = side;
}

/// The user changed the side. What the last probe counted on the unused
/// displays was counted for the other side, or not at all: the old side
/// stays whole until the next probe (`set_strays`).
pub(crate) fn switch_side(side: arrangement::Side) {
    let mut p = parking();
    p.side = side;
    p.probed = false;
}

/// The displays of ours with a session, as `Core` has them now. Set on the
/// UI thread only, so a probe that started earlier never puts back an
/// older list.
pub(crate) fn set_in_use(in_use: Vec<u32>) {
    parking().in_use = in_use;
}

/// The unused displays of ours a probe found windows on.
pub(crate) fn set_strays(with_windows: Vec<u32>) {
    let mut p = parking();
    p.with_windows = with_windows;
    p.probed = true;
}

fn old_side_in(screens: &[arrangement::Screen]) -> (arrangement::OldSide, arrangement::Side) {
    let p = parking();
    let old = if p.probed {
        arrangement::OldSide::new(screens, p.side, &p.in_use, &p.with_windows)
    } else {
        arrangement::OldSide::unprobed(screens, p.side, &p.in_use)
    };
    (old, p.side)
}

/// The old side as the displays stand now, among `virtual_ids`, the
/// displays of this instance: what every release and hand-out path asks
/// at the moment it lets a display go (ADR 0026). A few display queries
/// and the model's rule, cheap enough for the UI thread.
pub(crate) fn old_side(virtual_ids: &[u32]) -> arrangement::OldSide {
    let online = cg::active_displays();
    old_side_in(&screens(&online, virtual_ids, &[])).0
}

/// `screens` as the plan sees them for the current side, and the frozen
/// displays of ours on the other side. The `arriving` ones, just made, are
/// never among them.
fn for_side(
    screens: &[arrangement::Screen],
    arriving: &[u32],
) -> (Vec<arrangement::Screen>, arrangement::Side, Vec<u32>) {
    let (old, side) = old_side_in(screens);
    let frozen = old.arriving(arriving).frozen_ids();
    (arrangement::as_fixed(screens, &frozen), side, frozen)
}

/// `arrangement::plan` on the current side, the frozen old side kept where
/// it is.
pub(super) fn plan(screens: &[arrangement::Screen], arriving: &[u32]) -> Vec<(u32, (f64, f64))> {
    let (screens, side, _) = for_side(screens, arriving);
    arrangement::plan(&screens, side)
}

/// Whether display `id` of ours sits where it belongs: parked safely on the
/// current side, or frozen on the other side, where it was parked safely.
fn placed(id: u32, screens: &[arrangement::Screen], arriving: &[u32]) -> bool {
    let (screens, side, kept) = for_side(screens, arriving);
    kept.contains(&id) || arrangement::parked_safely(id, &screens, side)
}

/// Exercise an unverified parking result without leaving a test display
/// beside the user's screen. The real configuration and restoration still
/// run; only their verification is refused, in an isolated debug instance.
fn parking_refused() -> bool {
    knob("AGENTSCREEN_TEST_PARK_REFUSED").is_some()
        && std::env::var("AGENTSCREEN_INSTANCE").as_deref() == Ok("e2e")
}

/// The displays `online`, as the arrangement sees them, with the user's at
/// the origins in `restore` where it has one. With no user display online
/// at all, as with the lid closed, the main display takes their place
/// (`arrangement::with_stand_in`, #363). Parking only: the landing check and
/// the snapshot of the user's displays take `listed`.
pub(super) fn screens(
    online: &[u32],
    virtual_ids: &[u32],
    restore: &[(u32, (f64, f64))],
) -> Vec<arrangement::Screen> {
    let screens = listed(online, virtual_ids, restore);
    if screens.iter().any(|s| s.role == arrangement::Role::User) {
        return screens;
    }
    let main = cg::main_display();
    let users_online = users_online() != Some(false);
    arrangement::with_stand_in(&screens, users_online, (main, cg::display_bounds(main)))
}

/// Whether a display of the user's is online, awake or asleep. None when the
/// list can't be read.
pub(crate) fn users_online() -> Option<bool> {
    cg::try_online().map(|all| {
        all.into_iter()
            .any(|d| !cg::is_closet(d) && !cg::is_agent_screen(d))
    })
}

/// Whether parking can be checked now. With the user's displays asleep or the
/// screen locked, no spot can be verified out of their way and reconfiguring
/// displays can stall `CoreDisplay` (#286, #423). With none online, the main
/// display is there to check against (`screens`).
pub(crate) fn can_verify_parking() -> bool {
    (cg::users_awake() || users_online() == Some(false)) && !cg::screen_locked()
}

/// `screens` with every display in its own role.
pub(super) fn listed(
    online: &[u32],
    virtual_ids: &[u32],
    restore: &[(u32, (f64, f64))],
) -> Vec<arrangement::Screen> {
    online
        .iter()
        .map(|&d| {
            let mut rect = cg::display_bounds(d);
            if let Some(&(_, (x, y))) = restore.iter().find(|(r, _)| *r == d) {
                (rect.x, rect.y) = (x, y);
            }
            let role = if virtual_ids.contains(&d) {
                arrangement::Role::Ours {
                    order: u64::from(cg::serial(d)),
                }
            } else if cg::is_agent_screen(d) {
                arrangement::Role::Fixed
            } else {
                arrangement::Role::User
            };
            arrangement::Screen { id: d, rect, role }
        })
        .collect()
}

/// Whether display `id` is still out of the cursor's way, on its side of
/// the user's displays and touching them at most at a corner. The user may have
/// dragged it elsewhere in System Settings.
pub(crate) fn is_tucked(id: u32, virtual_ids: &[u32]) -> bool {
    tucked(id, virtual_ids, &[])
}

/// `is_tucked`, with the displays just made (`arriving`) held to the
/// current side.
pub(super) fn tucked(id: u32, virtual_ids: &[u32], arriving: &[u32]) -> bool {
    if parking_refused() {
        return false;
    }
    // Only the existing debug-only cost comparison may skip parking.
    if knob("AGENTSCREEN_NO_PARK").is_some() {
        return true;
    }
    let online = cg::active_displays();
    if !online.contains(&id) || !virtual_ids.contains(&id) {
        return false;
    }
    placed(id, &screens(&online, virtual_ids, &[]), arriving)
}

/// Whether every online virtual display of ours in `virtual_ids` reaches a
/// user display through touching displays. When a corner display is released,
/// a sibling to its right may briefly float until `tuck_away` compacts it.
pub(crate) fn arrangement_connected(virtual_ids: &[u32]) -> bool {
    if knob("AGENTSCREEN_NO_PARK").is_some() {
        return true;
    }
    let online = cg::active_displays();
    arrangement::connected(&screens(&online, virtual_ids, &[]))
}
