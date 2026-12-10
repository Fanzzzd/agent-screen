use super::arrange::{listed, plan};
use super::policy::wall;
use super::{VirtualDisplay, landing_refused};
use crate::mac::cg;
use agent_screen_model::arrangement;
use agent_screen_model::landing::{
    self, Landing, OnLanding, RecentMirrors, StoredSets, UserBefore,
};
use std::ffi::c_void;

/// Once one display in `made` has landed on the user's screen, turn the
/// mirror off and keep them all (`unmirror`). Where that isn't allowed or
/// doesn't hold, release every display in `made`: that one's unit number.
pub(super) fn release_if_on_user(
    made: &mut Vec<VirtualDisplay>,
    others: &[u32],
    before: &[arrangement::Screen],
) -> Option<u32> {
    let ids: Vec<u32> = made.iter().map(|d| d.id).collect();
    let (at, landed) = made.iter().enumerate().find_map(|(i, d)| {
        let mut also = others.to_vec();
        also.extend(ids.iter().copied().filter(|&o| o != d.id));
        let landed = landed(d.id, &also, before);
        landed.takes_user_display().then_some((i, landed))
    })?;
    if unmirror(&ids, others, before) {
        return None;
    }
    let on_user = made.remove(at);
    for other in made.drain(..) {
        crate::lifecycle::note("released", other.id, "unit twin");
    }
    Some(release_on_user(on_user, landed, before))
}

/// The displays online as WindowServer keys a stored arrangement
/// (`landing::arrangement_key`), with each display in `before` at the size
/// it had then: a user display mirroring a new one runs at the new one's
/// size meanwhile. None when a display has no identity.
fn arrangement_key(before: &[arrangement::Screen]) -> Option<String> {
    let now = cg::online()
        .into_iter()
        .map(|d| {
            let b = cg::display_bounds(d);
            let uuid = crate::mac::colorsync::uuid_of(d)?;
            Some((d, uuid, (b.width as u32, b.height as u32)))
        })
        .collect::<Option<Vec<_>>>()?;
    let sizes: Vec<(u32, (u32, u32))> = before
        .iter()
        .map(|s| (s.id, (s.rect.width as u32, s.rect.height as u32)))
        .collect();
    Some(landing::arrangement_key_before(&now, &sizes))
}

/// A display mode CoreGraphics gave, released with this.
struct Mode(*const c_void);

// Only the display worker touches it; CoreGraphics modes are immutable.
unsafe impl Send for Mode {}

impl Drop for Mode {
    fn drop(&mut self) {
        unsafe { CGDisplayModeRelease(self.0) };
    }
}

/// The user's displays before the display worker's current creation or
/// reuse: origin, the display each mirrored, and mode
/// (`snapshot_users`). `unmirror` puts them back as they were.
static USERS_BEFORE: std::sync::Mutex<Vec<(UserBefore, Option<Mode>)>> =
    std::sync::Mutex::new(Vec::new());

/// Take `USERS_BEFORE` from the user displays among `before`.
pub(super) fn snapshot_users(before: &[arrangement::Screen]) {
    let users = before
        .iter()
        .filter(|s| s.role == arrangement::Role::User)
        .map(|s| {
            let mode = unsafe { CGDisplayCopyDisplayMode(s.id) };
            let user = UserBefore {
                id: s.id,
                origin: (s.rect.x, s.rect.y),
                mirrors: cg::mirrors(s.id),
            };
            (user, (!mode.is_null()).then_some(Mode(mode)))
        })
        .collect();
    *USERS_BEFORE.lock().unwrap_or_else(|e| e.into_inner()) = users;
}

/// New displays `new` of which one landed on the user's screen, with
/// Agent Screen's displays `others` and the displays `before` them: take
/// the new displays out of their mirror set, keep every mirror the user
/// chose, give the user's displays back their origins and modes
/// (`USERS_BEFORE`, `landing::unmirror_plan`) and park `new`, in one change
/// that WindowServer stores for this set of displays
/// (`landing::OnLanding::Unmirror`). True once every display in `new` is
/// clear of the user's screen. False for a set Agent Screen stored before
/// and macOS mirrored anyway, a change WindowServer refused, or a mirror
/// still on after 8 s: the caller releases.
pub(super) fn unmirror(new: &[u32], others: &[u32], before: &[arrangement::Screen]) -> bool {
    // A test's injected landing has no mirror to turn off: it takes the
    // release path.
    if landing_refused() {
        return false;
    }
    let Some(key) = arrangement_key(before) else {
        log::warn!("displays {new:?}: a display has no identity; releasing");
        return false;
    };
    let now = wall();
    // The machine's `arrangements`: the arrangements are WindowServer's, so
    // every instance shares them.
    let set =
        crate::state::store().update(|stored: StoredSets| match stored.on_landing(&key, now) {
            OnLanding::Release => {
                let mut stored = stored;
                stored.forget(&key);
                (OnLanding::Release, Some(stored))
            }
            OnLanding::Unmirror => (OnLanding::Unmirror, None),
        });
    if set == OnLanding::Release {
        crate::lifecycle::line(&format!(
            "displays {new:?} landed on the user's screen although Agent Screen stored this arrangement less than 30 min ago, or unmirrored this set twice in 30 min; releasing"
        ));
    }
    // Every landing counts, a released one too: each flashed the screen.
    // The instance's `mirrors`: when its displays landed lately.
    let decision = crate::state::store().update(|mut mirrors: RecentMirrors| {
        let decision = mirrors.on_landing(set, now);
        mirrors.landed(now);
        (decision, Some(mirrors))
    });
    if decision == OnLanding::Release {
        if set == OnLanding::Unmirror {
            crate::lifecycle::line(&format!(
                "displays {new:?} landed on the user's screen, the third of this instance's in 30 min; releasing"
            ));
        }
        return false;
    }
    let started = std::time::Instant::now();
    let online = cg::online();
    // The user's displays where they were, Agent Screen's others too; the
    // new ones wherever macOS put them, for the plan to park.
    let mut screens: Vec<arrangement::Screen> = before
        .iter()
        .filter(|s| online.contains(&s.id))
        .cloned()
        .collect();
    for &d in new {
        screens.retain(|s| s.id != d);
        screens.push(arrangement::Screen {
            id: d,
            rect: cg::display_bounds(d),
            role: arrangement::Role::Ours {
                order: u64::from(cg::serial(d)),
            },
        });
    }
    let parked = plan(&screens, new);
    let mirrors_now: Vec<(u32, u32)> = online
        .iter()
        .filter_map(|&d| cg::mirrors(d).map(|m| (d, m)))
        .collect();
    let users = USERS_BEFORE.lock().unwrap_or_else(|e| e.into_inner());
    let plan = landing::unmirror_plan(
        &users.iter().map(|(u, _)| *u).collect::<Vec<_>>(),
        &mirrors_now,
        new,
    );
    log::info!("displays {new:?}: unmirroring, mirrors {mirrors_now:?}, plan {plan:?}");
    // One change: the new displays out of their mirror set, the user's own
    // mirrors kept, the user's displays back at their origins and modes,
    // the new ones parked, stored for this set of displays. The next time
    // the set comes, at these sizes, WindowServer applies it, not its
    // default, which mirrors (#220). WindowServer had already stored the
    // mirror for the set when it added the display; a change for the
    // session only would leave that. Split in two, the user's screen came
    // back no sooner (1.4 s for the session part alone).
    let completed = unsafe {
        let mut config = std::ptr::null_mut();
        if CGBeginDisplayConfiguration(&mut config) != 0 {
            return false;
        }
        for &d in &plan.unmirror {
            CGConfigureDisplayMirrorOfDisplay(config, d, 0);
        }
        for &(d, master) in &plan.remirror {
            CGConfigureDisplayMirrorOfDisplay(config, d, master);
        }
        for &d in &plan.modes {
            if let Some((_, Some(mode))) = users.iter().find(|(u, _)| u.id == d) {
                CGConfigureDisplayWithDisplayMode(config, d, mode.0, std::ptr::null());
            }
        }
        for &(d, (x, y)) in plan.origins.iter().chain(&parked) {
            CGConfigureDisplayOrigin(config, d, x as i32, y as i32);
        }
        CGCompleteDisplayConfiguration(config, PERMANENTLY)
    };
    drop(users);
    // A refused change leaves the mirror on: release at once, as 0.1.39.
    if completed != 0 {
        log::warn!("displays {new:?}: unmirroring refused ({completed}); releasing");
        return false;
    }
    let stored_ms = started.elapsed().as_millis();
    let clear = || {
        new.iter().all(|&d| {
            let mut also = others.to_vec();
            also.extend(new.iter().copied().filter(|&o| o != d));
            !landed(d, &also, before).takes_user_display()
        })
    };
    // The app reads the change late while WindowServer reconfigures: the
    // user's screen was back 0.8 s after creation on 2026-11-18, and the
    // app saw it 4 s after.
    while !clear() && started.elapsed().as_secs() < 8 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let ms = started.elapsed().as_millis();
    if !clear() {
        log::warn!("displays {new:?}: still on the user's screen {ms} ms after unmirroring");
        return false;
    }
    let stored = arrangement_key(&[]).unwrap_or(key);
    crate::state::store().update(|mut sets: StoredSets| {
        sets.stored(&stored, wall());
        ((), Some(sets))
    });
    for &d in new {
        crate::lifecycle::note(
            "unmirrored",
            d,
            &format!("mirror off and arrangement stored in {stored_ms} ms, seen clear in {ms} ms"),
        );
    }
    true
}

/// The online displays but the closet, as the arrangement sees them. A
/// display in a mirror set may be missing from the active list. Never the
/// lid-closed stand-in: there is no user display there to land on or put
/// back (#363).
pub(super) fn online_screens(virtual_ids: &[u32]) -> Vec<arrangement::Screen> {
    let online: Vec<u32> = cg::online()
        .into_iter()
        .filter(|&d| !cg::is_closet(d))
        .collect();
    listed(&online, virtual_ids, &[])
}

/// Where Agent Screen's display `id` landed among the displays `before`
/// it (`landing::landing`).
pub(super) fn landed(id: u32, others: &[u32], before: &[arrangement::Screen]) -> Landing {
    let mut ids = others.to_vec();
    ids.push(id);
    let online: Vec<u32> = cg::online();
    let mirrored: Vec<u32> = online
        .iter()
        .copied()
        .filter(|&d| cg::in_mirror_set(d))
        .collect();
    let landed = landing::landing(id, before, &online_screens(&ids), &mirrored);
    if landed.takes_user_display() {
        return landed;
    }
    if landing_refused() {
        return Landing::OnUser {
            user: cg::main_display(),
        };
    }
    Landing::Clear
}

/// Release a display that landed on the user's screen, now, and note
/// whether the user's display got back the size it had `before`. macOS
/// restores it; Agent Screen doesn't touch the user's display mode. The
/// display's unit number.
pub(super) fn release_on_user(
    display: VirtualDisplay,
    landed: Landing,
    before: &[arrangement::Screen],
) -> u32 {
    let id = display.id;
    let unit = cg::unit_number(id);
    log::warn!("display {id} landed on the user's screen ({landed:?}); releasing it at once");
    crate::lifecycle::note("released", id, &format!("on the user's screen: {landed:?}"));
    drop(display);
    // WindowServer removes it a moment later; until then the displays
    // online, which the next decision reads, still count it.
    let going = std::time::Instant::now();
    while cg::is_online(id) && going.elapsed().as_secs() < 3 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let user = match landed {
        Landing::OnUser { user } | Landing::UserResized { user, .. } => user,
        Landing::Clear => return unit,
    };
    let Some(was) = before.iter().find(|s| s.id == user).map(|s| s.rect) else {
        return unit;
    };
    let size = || {
        let now = cg::display_bounds(user);
        (now.width, now.height)
    };
    let started = std::time::Instant::now();
    while size() != (was.width, was.height) && started.elapsed().as_secs() < 3 {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let (w, h) = size();
    let back = (w, h) == (was.width, was.height);
    let state = if back { "back at" } else { "not back at" };
    // A smaller user display moved the displays right of it; put back
    // those still off where they were. Another instance's may be parking
    // meanwhile, and parks its own.
    if back {
        let moved: Vec<(u32, (f64, f64))> = before
            .iter()
            .filter(|s| s.id != id && s.role != arrangement::Role::Fixed && cg::is_online(s.id))
            .filter(|s| {
                let now = cg::display_bounds(s.id);
                (now.x, now.y) != (s.rect.x, s.rect.y)
            })
            .map(|s| (s.id, (s.rect.x, s.rect.y)))
            .collect();
        if !moved.is_empty() {
            log::info!("display {id}: putting back displays macOS moved for it: {moved:?}");
            put_back(&moved);
        }
    }
    crate::lifecycle::line(&format!(
        "user display {user} {state} {}x{} {} ms after display {id} went, now {w}x{h}",
        was.width,
        was.height,
        started.elapsed().as_millis()
    ));
    unit
}

/// Move each display to its origin, in one change for this session.
fn put_back(origins: &[(u32, (f64, f64))]) {
    unsafe {
        let mut config = std::ptr::null_mut();
        if CGBeginDisplayConfiguration(&mut config) == 0 {
            for &(d, (x, y)) in origins {
                CGConfigureDisplayOrigin(config, d, x as i32, y as i32);
            }
            CGCompleteDisplayConfiguration(config, FOR_SESSION);
        }
    }
}

/// Refresh rate and backing scale of new displays. Test builds read them
/// from AGENTSCREEN_DISPLAY_HZ and AGENTSCREEN_DISPLAY_SCALE, to measure
/// what each costs.
pub(super) fn mode_settings() -> (f64, u32) {
    let read = |name: &str| {
        cfg!(debug_assertions)
            .then(|| std::env::var(name).ok())
            .flatten()
    };
    let hz = read("AGENTSCREEN_DISPLAY_HZ")
        .and_then(|v| v.parse().ok())
        .unwrap_or(60.0);
    let scale = read("AGENTSCREEN_DISPLAY_SCALE")
        .and_then(|v| v.parse().ok())
        .filter(|s| *s == 1 || *s == 2)
        .unwrap_or(2);
    (hz, scale)
}

/// Switch display `id` back to `width` × `height`, after macOS picked
/// another of its modes. True once it runs at that size.
pub fn restore_mode(id: u32, width: u32, height: u32) -> bool {
    let (_, scale) = mode_settings();
    for _ in 0..25 {
        if use_mode(id, width, height, scale) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let now = cg::display_bounds(id);
    (now.width as u32, now.height as u32) == (width, height)
}

/// Switch display `id` to `width` × `height` points at `scale`. True once
/// it runs that way.
pub(super) fn use_mode(id: u32, width: u32, height: u32, scale: u32) -> bool {
    let (width, height) = (width as usize, height as usize);
    let is_wanted = |mode: *const c_void| unsafe {
        CGDisplayModeGetWidth(mode) == width
            && CGDisplayModeGetHeight(mode) == height
            && CGDisplayModeGetPixelWidth(mode) == width * scale as usize
    };
    // A display in a mirror set shares its mode with the display it
    // mirrors: setting it would resize that one (#220).
    if cg::in_mirror_set(id) {
        return false;
    }
    unsafe {
        let current = CGDisplayCopyDisplayMode(id);
        if !current.is_null() {
            let done = is_wanted(current);
            CGDisplayModeRelease(current);
            if done {
                return true;
            }
        }
        use core_foundation::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
        use core_foundation::base::CFRelease;
        use core_foundation::base::TCFType;
        // HiDPI modes only show among the "duplicate" ones.
        let options = core_foundation::dictionary::CFDictionary::from_CFType_pairs(&[(
            core_foundation::string::CFString::wrap_under_get_rule(
                kCGDisplayShowDuplicateLowResolutionModes,
            ),
            core_foundation::boolean::CFBoolean::true_value(),
        )]);
        let modes = CGDisplayCopyAllDisplayModes(id, options.as_concrete_TypeRef() as *const c_void)
            as CFArrayRef;
        if modes.is_null() {
            return false;
        }
        let wanted = (0..CFArrayGetCount(modes))
            .map(|i| CFArrayGetValueAtIndex(modes, i))
            .find(|&mode| is_wanted(mode));
        log::debug!(
            "display {id}: {} modes, {width}×{height} at {scale}x among them: {}",
            CFArrayGetCount(modes),
            wanted.is_some()
        );
        if let Some(mode) = wanted {
            let mut config = std::ptr::null_mut();
            if CGBeginDisplayConfiguration(&mut config) == 0 {
                let set = CGConfigureDisplayWithDisplayMode(config, id, mode, std::ptr::null());
                // kCGConfigureForSession. Made permanent, macOS would store
                // the whole arrangement for this set of displays, a mirror
                // that formed meanwhile included, and apply it again after
                // logout and restart. Each new display asks for its mode
                // anyway (`settle_mode`).
                let done = CGCompleteDisplayConfiguration(config, FOR_SESSION);
                log::debug!("display {id}: mode set {set}, completed {done}");
            }
        }
        CFRelease(modes as *const c_void);
    }
    false
}

/// Display `id`'s panel size in its own pixels: the pixels of its native
/// mode, whatever mode it runs in. A scaled mode's backing store is larger
/// or smaller than the panel (4112 pixels wide for 2056 points on a
/// 3456-pixel panel), so the current mode doesn't say. None when no mode
/// is marked native.
pub fn native_pixels(id: u32) -> Option<(u32, u32)> {
    use core_foundation::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
    use core_foundation::base::{CFRelease, TCFType};
    /// IOKit's kDisplayModeNativeFlag.
    const NATIVE: u32 = 0x0200_0000;
    unsafe {
        let options = core_foundation::dictionary::CFDictionary::from_CFType_pairs(&[(
            core_foundation::string::CFString::wrap_under_get_rule(
                kCGDisplayShowDuplicateLowResolutionModes,
            ),
            core_foundation::boolean::CFBoolean::true_value(),
        )]);
        let modes = CGDisplayCopyAllDisplayModes(id, options.as_concrete_TypeRef() as *const c_void)
            as CFArrayRef;
        if modes.is_null() {
            return None;
        }
        let native = (0..CFArrayGetCount(modes))
            .map(|i| CFArrayGetValueAtIndex(modes, i))
            .filter(|&mode| CGDisplayModeGetIOFlags(mode) & NATIVE != 0)
            .map(|mode| {
                (
                    CGDisplayModeGetPixelWidth(mode) as u32,
                    CGDisplayModeGetPixelHeight(mode) as u32,
                )
            })
            .max();
        CFRelease(modes as *const c_void);
        native
    }
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGDisplayCopyAllDisplayModes(display: u32, options: *const c_void) -> *const c_void;
    static kCGDisplayShowDuplicateLowResolutionModes: core_foundation::string::CFStringRef;
    fn CGDisplayCopyDisplayMode(display: u32) -> *const c_void;
    fn CGDisplayModeGetWidth(mode: *const c_void) -> usize;
    fn CGDisplayModeGetHeight(mode: *const c_void) -> usize;
    fn CGDisplayModeGetPixelWidth(mode: *const c_void) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: *const c_void) -> usize;
    fn CGDisplayModeGetIOFlags(mode: *const c_void) -> u32;
    fn CGDisplayModeRelease(mode: *const c_void);
    fn CGConfigureDisplayWithDisplayMode(
        config: *mut c_void,
        display: u32,
        mode: *const c_void,
        options: *const c_void,
    ) -> i32;
    pub(super) fn CGBeginDisplayConfiguration(config: *mut *mut c_void) -> i32;
    pub(super) fn CGCancelDisplayConfiguration(config: *mut c_void) -> i32;
    pub(super) fn CGConfigureDisplayOrigin(
        config: *mut c_void,
        display: u32,
        x: i32,
        y: i32,
    ) -> i32;
    pub(super) fn CGCompleteDisplayConfiguration(config: *mut c_void, option: u32) -> i32;
    fn CGConfigureDisplayMirrorOfDisplay(config: *mut c_void, display: u32, master: u32) -> i32;
}

/// `CGCompleteDisplayConfiguration` options.
pub(super) const FOR_SESSION: u32 = 1;
pub(super) const PERMANENTLY: u32 = 2;
