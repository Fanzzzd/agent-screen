//! A `CGVirtualDisplay`, created through the private CoreGraphics classes
//! (the same interface `DeskPad` and `BetterDisplay` use).

use super::cg;
use agent_screen_model::arrangement;
use agent_screen_model::input_queue::DisplayGeometry;
use agent_screen_model::inventory::{AGENT_PRODUCT, AGENT_VENDOR};
use agent_screen_model::landing::Outcome;
use agent_screen_model::model::{SerialBook, SerialSizes};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_foundation::{NSArray, NSSize as CGSize, NSString};

mod arrange;
mod config;
mod policy;
mod unmirror;

pub(crate) use arrange::{
    ArrangeError, arrange, arrangement_connected, filler_ids, is_ours, is_tucked, old_side,
    origins, release_fillers, release_fillers_twinning_ours, set_in_use, set_side, set_strays,
    side, switch_side, tuck_away,
};
use arrange::{FILLERS, MAX_FILLERS, screens, tuck_away_restoring, tucked, twins_ours};
#[cfg(debug_assertions)]
pub(crate) use policy::debug_pause_new_displays;
pub(crate) use policy::{
    allow_new_displays, creation_refusal, extend_new_displays, hold_again_after_panic,
    paused_by_mirror, restore_connect_policy, restore_connect_policy_after_panic,
};
use policy::{record, refusal_after, secs, wall};
use unmirror::{
    landed, mode_settings, online_screens, release_if_on_user, release_on_user, snapshot_users,
    unmirror,
};
pub(crate) use unmirror::{native_pixels, restore_mode};

use std::sync::OnceLock;

static PARK_FILLERS: OnceLock<fn(&[u32])> = OnceLock::new();

pub(crate) fn set_park_fillers_hook(hook: fn(&[u32])) {
    PARK_FILLERS.get_or_init(|| hook);
}

pub(crate) struct VirtualDisplay {
    pub id: u32,
    /// Keeps the display alive; macOS removes it when this is released.
    handle: Option<Retained<AnyObject>>,
    /// Its serial, free again once the display has gone.
    serial: Option<Serial>,
}

impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        super::claims::remove_display(self.id);
        let id = self.id;
        if self.handle.is_some() {
            crate::mac::app::forget_screen_name(id);
        }
        // With another Agent Display staying, the displays left are a set
        // macOS may never have seen, one with no stored arrangement: it
        // would mirror them as it does a new display. Without one, they
        // are the user's own set, arranged before.
        let extend = self.handle.is_some()
            && cg::online()
                .into_iter()
                .any(|d| d != id && cg::is_agent_screen(d));
        let extend = extend.then(extend_new_displays);
        drop(self.handle.take());
        // WindowServer removes the display a moment later. Its serial waits
        // for that: a display with it now would be refused, or share its
        // identity with the one going. The policy comes back once it has
        // gone, or after 3 s.
        let serial = self.serial.take();
        if serial.is_none() && extend.is_none() {
            return;
        }
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let mut extend = extend;
            let mut wait = std::time::Duration::from_millis(50);
            while cg::is_online(id) {
                if started.elapsed() > std::time::Duration::from_secs(3) {
                    drop(extend.take());
                }
                std::thread::sleep(wait);
                wait = (wait * 2).min(std::time::Duration::from_secs(5));
            }
            drop(extend);
            drop(serial);
        });
    }
}

/// Sets the policy back when dropped, with the process's last one
/// (`extend_new_displays`).
pub(crate) struct Extending(bool);

/// Serials of this app's displays, spares included, and of displays being
/// made.
static SERIALS: parking_lot::Mutex<std::collections::BTreeSet<u32>> =
    parking_lot::Mutex::new(std::collections::BTreeSet::new());

/// This instance's `serials` record, read on the first lease.
static SIZES: parking_lot::Mutex<SerialBook> = parking_lot::Mutex::new(SerialBook::new());

fn load_sizes() -> Result<Option<SerialSizes>, agent_screen_store::Unreadable> {
    crate::state::store().try_get()
}

/// Read the `serials` record now, off the main thread, so the first lease
/// never opens the database there.
pub(crate) fn preload_serials() {
    let spawned = std::thread::Builder::new()
        .name("serials-preload".into())
        .spawn(|| {
            // Read before taking the lock, so a lease meanwhile never waits.
            let read = load_sizes();
            SIZES.lock().load(|| read);
        });
    if let Err(error) = spawned {
        tracing::warn!("serials: no preload thread: {error}");
    }
}

/// A serial held for one display (`lowest_free_serial` and `SerialSizes`
/// say why), and the first of its instance's range.
pub(crate) struct Serial(u32, u32);

impl Serial {
    /// The serial from `first` for a display of `size`, in points, that no
    /// display of this app holds: the one last leased at that size where
    /// it can (`SerialSizes::serial_for`). The sizes are the instance's
    /// `serials` record.
    pub(crate) fn lease(first: u32, size: (u32, u32)) -> Self {
        let mut taken = SERIALS.lock();
        // Only this instance writes its `serials`, so the copy in memory is
        // the record. The main thread leases, so the save never waits
        // here for the disk (`update_later`).
        let at = wall();
        let serial = SIZES.lock().lease(load_sizes, first, &taken, size, at);
        // Noted on the stored record, so a lease made while it couldn't be
        // read never writes over the stored history.
        crate::state::store().update_later(move |mut stored: SerialSizes| {
            stored.leased(serial, size, at);
            Some(stored)
        });
        taken.insert(serial);
        Self(serial, first)
    }

    pub(crate) fn get(&self) -> u32 {
        self.0
    }

    /// Its place in its instance's range, from 1.
    pub(crate) fn slot(&self) -> u32 {
        self.0 + 1 - self.1
    }
}

impl Drop for Serial {
    fn drop(&mut self) {
        SERIALS.lock().remove(&self.0);
    }
}

// SAFETY: made on a background thread and then only held, never messaged, on the main thread, until released there; the
// handle's ObjC object is not touched from two threads at once.
unsafe impl Send for VirtualDisplay {}

impl VirtualDisplay {
    /// A `HiDPI` display of `width` × `height` points, with a unit number no
    /// other display has (`cg::unit_twin`). A display that gets a taken one
    /// stays until another comes, so WindowServer hands that one the next
    /// unit; up to three tries, each with the next free serial, so a retry
    /// leaves no identity that never comes back.
    ///
    /// A display that lands on the user's screen (`landing::landing`, from
    /// the displays `before` it among `others`, Agent Screen's) has its
    /// mirror turned off and its arrangement stored (`unmirror`): macOS
    /// mirrored it with the user's display, which runs at its size
    /// meanwhile (#220). Where that isn't allowed or doesn't hold, it goes
    /// at once, its twins with it, and no other is made.
    pub(crate) fn create(
        name: &str,
        width: u32,
        height: u32,
        serial: Serial,
        others: &[u32],
        before: &[arrangement::Screen],
        mut reservations: crate::mac::claims::DisplayClaims,
    ) -> Result<Self, NotMade> {
        // No mirror to flash the user's screen: WindowServer extends onto
        // a new display with no stored arrangement until this returns.
        let _extend = extend_new_displays();
        let first = serial.1;
        let mut serial = Some(serial);
        let mut twinned: Vec<Self> = Vec::new();
        for attempt in 0..3u32 {
            // The next display, a unit-twin retry's included, would get a
            // unit number macOS put on the user's screen before.
            if let Some(why) = creation_refusal() {
                for twinned in twinned {
                    crate::lifecycle::note("released", twinned.id, "unit twin");
                }
                return Err(NotMade::Refused(why));
            }
            let lease = if let Some(lease) = serial.take() {
                lease
            } else {
                let lease = Serial::lease(first, (width, height));
                reservations = crate::mac::claims::reserve_display(name, lease.get())
                    .map_err(NotMade::Refused)?;
                lease
            };
            if attempt == 0 && !reservations.serial_matches(lease.get()) {
                return Err(NotMade::Refused(
                    "a display claim reservation does not name this display".into(),
                ));
            }
            let number = lease.get();
            let mut display =
                Self::create_once(name, width, height, number).ok_or(NotMade::MacRefused)?;
            display.serial = Some(lease);
            let display_id = display.id;
            // Claim it before any provider wait, then recover a display that
            // landed on the user's screen before that wait can block.
            crate::mac::claims::add_display(display_id);
            crate::lifecycle::note("created", display_id, &format!("serial={number}"));
            twinned.push(display);
            // Every display of this call: macOS may mirror an earlier one
            // once a later one comes, as it did display 65 (#220).
            if let Some(unit) = release_if_on_user(&mut twinned, others, before) {
                return Err(NotMade::OnUser { unit });
            }
            let display = twinned.pop().expect("just pushed");
            crate::mac::claims::confirm_display(&mut reservations, display_id)
                .map_err(NotMade::Refused)?;
            // macOS keeps the resolution last used for a display's serial,
            // and serials repeat across launches: a display that once ran
            // at another size comes back at it, maybe at 1x, and shows
            // blurry. Ask for this size at 2x, once it is clear of the
            // user's displays: in a mirror set the user's display would
            // take the size too.
            let _ = restore_mode(display.id, width, height);
            let Some(twin) = cg::unit_twin(display.id).or_else(|| forced_twin(&twinned)) else {
                twinned.push(display);
                if let Some(unit) = release_if_on_user(&mut twinned, others, before) {
                    return Err(NotMade::OnUser { unit });
                }
                let display = twinned.pop().expect("just pushed");
                let mut fillers = FILLERS.lock();
                for twinned in twinned {
                    if fillers.len() < MAX_FILLERS && !twins_ours(twinned.id) {
                        crate::lifecycle::note("kept", twinned.id, "filler");
                        fillers.push(twinned);
                    } else {
                        crate::lifecycle::note("released", twinned.id, "unit twin");
                    }
                }
                return Ok(display);
            };
            let display_id = display.id;
            tracing::warn!(
                "display {display_id} got the unit number of display {twin}; making another"
            );
            twinned.push(display);
        }
        // Still twinned: capture refuses it, rather than show the other.
        twinned.pop().ok_or(NotMade::MacRefused)
    }

    /// Its serial, and the serial's place in its instance's range, from 1.
    pub(crate) fn serial(&self) -> Option<(u32, u32)> {
        self.serial.as_ref().map(|s| (s.get(), s.slot()))
    }

    /// Run at `width` × `height` points from now on: one display change,
    /// where a new display would be one more display online for every
    /// later change to cost. False when it can't, as for a display made
    /// with less room.
    pub(crate) fn resize(&mut self, width: u32, height: u32) -> bool {
        let Some(handle) = &self.handle else {
            return false;
        };
        if !apply_mode(handle, width, height) {
            return false;
        }
        restore_mode(self.id, width, height)
    }

    fn create_once(name: &str, width: u32, height: u32, serial: u32) -> Option<Self> {
        let (_, scale) = mode_settings();
        // SAFETY: `CGVirtualDisplay` is a private CoreGraphics API; the selectors and argument types below (object,
        // `u32`, `NSSize`, ...) are those of its descriptor class, which `class` looked up by name and returns None for
        // when this macOS lacks it. Every object is retained by `Retained`, and the callback queue lives for the app.
        unsafe {
            let descriptor: Retained<AnyObject> =
                msg_send![class("CGVirtualDisplayDescriptor")?, new];
            // The display's own callbacks run on a queue of Agent Screen's,
            // not the main one, which draws the menu bar icon and Viewer.
            let _: () = msg_send![&descriptor, setQueue: callback_queue()];
            let _: () = msg_send![&descriptor, setName: &*NSString::from_str(name)];
            // Room for the largest size an agent may ask for, so a spare
            // can take any size later: a mode change, not a new display.
            let largest = if knob("AGENTSCREEN_MAX_PIXELS").as_deref() == Some("fit") {
                (width, height)
            } else {
                LARGEST
            };
            let _: () = msg_send![&descriptor, setMaxPixelsWide: largest.0.max(width) * scale];
            let _: () = msg_send![&descriptor, setMaxPixelsHigh: largest.1.max(height) * scale];
            // A ~110 ppi panel, so macOS picks sensible default scaling.
            let mm = 25.4 / 110.0;
            let physical = CGSize::new(f64::from(width) * mm, f64::from(height) * mm);
            let _: () = msg_send![&descriptor, setSizeInMillimeters: physical];
            let _: () = msg_send![&descriptor, setVendorID: AGENT_VENDOR];
            let _: () = msg_send![&descriptor, setProductID: AGENT_PRODUCT];
            let _: () = msg_send![&descriptor, setSerialNum: serial];

            let handle: Option<Retained<AnyObject>> = msg_send![msg_send![class("CGVirtualDisplay")?, alloc], initWithDescriptor: &*descriptor];
            let handle = handle?;

            if !apply_mode(&handle, width, height) {
                return None;
            }
            let id: u32 = msg_send![&handle, displayID];
            // WindowServer refused it, as it does a display whose identity
            // another online display has.
            if id == 0 {
                return None;
            }
            crate::mac::app::remember_screen_name(id, name);
            Some(Self {
                id,
                handle: Some(handle),
                serial: None,
            })
        }
    }
}

const LARGEST: (u32, u32) = (2560, 1600);

/// The serial queue virtual displays call back on.
fn callback_queue() -> &'static AnyObject {
    static QUEUE: OnceLock<usize> = OnceLock::new();
    let queue = *QUEUE.get_or_init(|| {
        let queue = dispatch2::DispatchQueue::new("app.agentscreen.virtual-displays", None);
        // Kept for the app's life.
        dispatch2::DispatchRetained::into_raw(queue).as_ptr() as usize
    });
    // SAFETY: `queue` is the address of the dispatch queue created above, which is retained for the life of the app,
    // and a dispatch queue is an ObjC object, so it is valid as `&AnyObject` for `'static`.
    unsafe { &*(queue as *const AnyObject) }
}

/// Give the display one mode, `width` × `height` points at the build's
/// refresh rate and scale.
fn apply_mode(handle: &AnyObject, width: u32, height: u32) -> bool {
    let (hz, scale) = mode_settings();
    let Some((mode_class, settings_class)) =
        class("CGVirtualDisplayMode").zip(class("CGVirtualDisplaySettings"))
    else {
        return false;
    };
    // SAFETY: the selectors and argument types are those of the private `CGVirtualDisplay` mode and settings classes,
    // which were looked up by name above; `handle` is a live `CGVirtualDisplay`, and each object is retained by
    // `Retained` across the calls.
    unsafe {
        let mode: Retained<AnyObject> = msg_send![
            msg_send![mode_class, alloc],
            initWithWidth: width, height: height, refreshRate: hz
        ];
        let settings: Retained<AnyObject> = msg_send![settings_class, new];
        let _: () = msg_send![&settings, setHiDPI: u32::from(scale == 2)];
        let modes = NSArray::from_retained_slice(&[mode]);
        let _: () = msg_send![&settings, setModes: &*modes];
        let applied: Bool = msg_send![handle, applySettings: &*settings];
        applied.as_bool()
    }
}

/// Display configuration runs on a thread of its own. Each change waits
/// on WindowServer for 100 ms or more, which on the main thread stalls the
/// menu bar, Peek and the Viewer. One at a time, since each picks a free
/// spot from where the others are.
pub(crate) async fn configure<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> T {
    type Job = Box<dyn FnOnce() + Send>;
    static WORKER: OnceLock<parking_lot::Mutex<std::sync::mpsc::Sender<Job>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (send, receive) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("agent-screen-displays".into())
            .spawn(move || {
                // A job that panics loses only its own answer: the jobs
                // after it still run (#288). Its caller hears the panic as
                // the job ending without one.
                for job in receive {
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                        tracing::error!("display job panicked; the display thread goes on");
                    }
                }
            })
            .expect("display thread");
        parking_lot::Mutex::new(send)
    });
    let (done, result) = futures::channel::oneshot::channel();
    let job: Job = Box::new(move || {
        // The caller dropped its receiver: nobody waits for the result.
        done.send(job()).ok();
    });
    if worker.lock().send(job).is_err() {
        tracing::error!("display thread is gone; the job was dropped");
    }
    result.await.expect("display job panicked")
}

/// Why no display came of a creation.
#[derive(Clone, PartialEq, Debug)]
pub(crate) enum NotMade {
    /// WindowServer refused the display: nothing changed on screen.
    MacRefused,
    /// It got unit number `unit`, landed on the user's screen and went at
    /// once.
    OnUser { unit: u32 },
    /// Parking never verified a safe position, and it went.
    Unparked,
    /// None was made, for the reason given to the agent
    /// (`creation_refusal`).
    Refused(String),
}

/// The first display of a creation counts as a unit twin, in an isolated
/// debug instance with `AGENTSCREEN_TEST_UNIT_TWIN` set, so a test takes the
/// twin path, a display made and another released, without a unit number
/// taken. Says the twin is display 0.
fn forced_twin(earlier: &[VirtualDisplay]) -> Option<u32> {
    (earlier.is_empty()
        && knob("AGENTSCREEN_TEST_UNIT_TWIN").is_some()
        && std::env::var("AGENTSCREEN_INSTANCE").as_deref() == Ok("e2e"))
    .then_some(0)
}

/// Report a display on the user's screen without one there, in an
/// isolated debug instance, so a test can take the release path without
/// resizing the user's screen.
fn landing_refused() -> bool {
    knob("AGENTSCREEN_TEST_LANDED_ON_USER").is_some()
        && std::env::var("AGENTSCREEN_INSTANCE").as_deref() == Ok("e2e")
}

/// A new display, parked from here as soon as macOS has made it, with the
/// displays macOS moved for it put back. `others` are the app's other
/// virtual displays. The main thread isn't involved: each new display
/// stalls it for a while, and parking after that would wait it out.
pub(crate) async fn create_parked(
    name: String,
    width: u32,
    height: u32,
    serial: Serial,
    others: Vec<u32>,
) -> Result<VirtualDisplay, Option<String>> {
    create_parked_inner(name, width, height, serial, others, None).await
}

/// Like [`create_parked`], for background warm spares: aborts cleanly on the
/// display worker without creating or recording a failure if the user's
/// displays went to sleep, the screen locked or the user came back while
/// the job waited (#423, #524).
pub(crate) async fn create_spare_parked(
    name: String,
    width: u32,
    height: u32,
    serial: Serial,
    others: Vec<u32>,
    geometry: DisplayGeometry,
    still_idle: fn() -> bool,
) -> Result<VirtualDisplay, Option<String>> {
    create_parked_inner(
        name,
        width,
        height,
        serial,
        others,
        Some((geometry, still_idle)),
    )
    .await
}

type SpareCheck = (DisplayGeometry, fn() -> bool);

fn create_if_idle<T>(still_idle: Option<fn() -> bool>, create: impl FnOnce() -> T) -> Option<T> {
    still_idle.is_none_or(|check| check()).then(create)
}

#[test]
fn regression_529_user_activity_while_queued_skips_spare_creation() {
    let made =
        futures::executor::block_on(configure(|| create_if_idle(Some(|| false), || "spare")));
    assert_eq!(made, None);
    assert_eq!(create_if_idle(Some(|| true), || "spare"), Some("spare"));
    assert_eq!(create_if_idle(None, || "requested"), Some("requested"));
}

async fn create_parked_inner(
    name: String,
    width: u32,
    height: u32,
    serial: Serial,
    others: Vec<u32>,
    spare: Option<SpareCheck>,
) -> Result<VirtualDisplay, Option<String>> {
    let reservations = match crate::mac::claims::reserve_display(&name, serial.get()) {
        Ok(reservations) => reservations,
        Err(why) => {
            tracing::warn!("not making {name}: {why}");
            return Err(Some(why));
        }
    };
    // Creation and parking share the display worker. Otherwise two new
    // displays can choose positions from an incomplete set of origins.
    configure(move || {
        if spare.is_some() && (!cg::users_awake() || cg::screen_locked()) {
            return Err(None);
        }
        if let Some(why) = creation_refusal() {
            tracing::warn!("not making {name}: {why}");
            return Err(Some(why));
        }
        let before = origins();
        let before_screens = online_screens(&others);
        snapshot_users(&before_screens);
        let online = cg::online().len();
        let previous_fillers = filler_ids();
        let _change = match &spare {
            Some((geometry, _)) => Some(geometry.begin_change().ok_or(None)?),
            None => None,
        };
        let made = create_if_idle(spare.map(|(_, check)| check), || {
            VirtualDisplay::create(
                &name,
                width,
                height,
                serial,
                &others,
                &before_screens,
                reservations,
            )
        })
        .ok_or(None)?;
        let parked = made.and_then(|made| park_owned(made, others, &before, &before_screens, true));
        match &parked {
            Ok(_) => record(Outcome::Parked),
            Err(NotMade::OnUser { unit }) => record(Outcome::Mirrored {
                unit: *unit,
                online,
                at: wall(),
            }),
            Err(NotMade::Unparked) if !cg::users_awake() || cg::screen_locked() => {
                record(Outcome::Unverifiable);
            }
            Err(NotMade::Unparked) => record(Outcome::Failed {
                online,
                secs: secs(),
            }),
            Err(NotMade::MacRefused | NotMade::Refused(_)) => {}
        }
        if parked.is_err() {
            // A unit-twin retry can retain fillers before it returns its
            // usable target. Failed creation owns those handles too.
            let mut fillers = FILLERS.lock();
            let (kept, released): (Vec<_>, Vec<_>) = std::mem::take(&mut *fillers)
                .into_iter()
                .partition(|d| previous_fillers.contains(&d.id));
            *fillers = kept;
            drop(fillers);
            for filler in released {
                crate::lifecycle::note("released", filler.id, "filler from failed creation");
            }
        }
        parked.map_err(|not_made| refusal_after(&not_made))
    })
    .await
}

/// Reuse a spare without publishing it while a larger mode overlaps the
/// user's screens. Its old origin is not necessarily safe at its new size.
pub(crate) async fn reuse_parked(
    mut handle: VirtualDisplay,
    width: u32,
    height: u32,
    resize: bool,
    others: Vec<u32>,
) -> Option<VirtualDisplay> {
    configure(move || {
        let before = origins();
        let before_screens = online_screens(&others);
        snapshot_users(&before_screens);
        // Another size is another set of displays, maybe one with no
        // stored arrangement: it would mirror as a new display does.
        if resize
            && !{
                let _extend = extend_new_displays();
                handle.resize(width, height)
            }
        {
            crate::lifecycle::note("released", handle.id, "spare could not resize");
            return None;
        }
        let mut ids = others;
        ids.push(handle.id);
        // With the spare gone, one display fewer is online.
        let online = cg::online().len().saturating_sub(1);
        let landed = landed(handle.id, &others_of(&ids, handle.id), &before_screens);
        if landed.takes_user_display()
            && !unmirror(&[handle.id], &others_of(&ids, handle.id), &before_screens)
        {
            let unit = release_on_user(handle, landed, &before_screens);
            record(Outcome::Mirrored {
                unit,
                online,
                at: wall(),
            });
            return None;
        }
        if is_tucked(handle.id, &ids) {
            record(Outcome::Reused);
            return Some(handle);
        }
        let parked = park_owned(handle, ids, &before, &before_screens, false);
        match &parked {
            Ok(_) => record(Outcome::Reused),
            Err(NotMade::OnUser { unit }) => record(Outcome::Mirrored {
                unit: *unit,
                online,
                at: wall(),
            }),
            Err(_) => {}
        }
        parked.ok()
    })
    .await
}

/// `ids` without `id`.
fn others_of(ids: &[u32], id: u32) -> Vec<u32> {
    ids.iter().copied().filter(|&d| d != id).collect()
}

/// Runs only on the display worker, for a new handle (`new`) or a resized
/// spare. macOS may put a display in a mirror set a moment after making it:
/// one that lands on the user's screen meanwhile is unmirrored once
/// (`unmirror`), and goes at once if that fails or the mirror comes back.
///
/// A new display parks on the current side, wherever macOS put it: one it
/// restored to a spot on the frozen old side is not kept there (ADR 0026).
fn park_owned(
    made: VirtualDisplay,
    mut ids: Vec<u32>,
    before: &[(u32, (f64, f64))],
    before_screens: &[arrangement::Screen],
    new: bool,
) -> Result<VirtualDisplay, NotMade> {
    let id = made.id;
    // Include fillers retained during this creation, not just the ones
    // known when the UI queued the job.
    let fillers = filler_ids();
    // The displays that came with this creation, the twins kept for it too.
    let arriving: Vec<u32> = if new {
        std::iter::once(id)
            .chain(fillers.iter().copied().filter(|f| !ids.contains(f)))
            .collect()
    } else {
        Vec::new()
    };
    ids.push(id);
    ids.extend(fillers.iter().copied());
    ids.sort_unstable();
    ids.dedup();
    let mut unmirrored = false;
    for attempt in 0..75 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let landed = landed(id, &others_of(&ids, id), before_screens);
        if landed.takes_user_display() {
            // Once: a mirror that comes back goes to the refusal.
            if !unmirrored && unmirror(&[id], &others_of(&ids, id), before_screens) {
                unmirrored = true;
                continue;
            }
            let unit = release_on_user(made, landed, before_screens);
            return Err(NotMade::OnUser { unit });
        }
        if let Some(park) = PARK_FILLERS.get() {
            park(&ids);
        }
        if tuck_away_restoring(id, &ids, before, &arriving)
            && tucked(id, &ids, &arriving)
            && fillers
                .iter()
                .all(|&f| !cg::is_online(f) || tucked(f, &ids, &arriving))
        {
            crate::lifecycle::note("parked", id, &format!("tries={}", attempt + 1));
            return Ok(made);
        }
    }
    let why = parking_failure(id, &ids, &fillers, before, &arriving);
    tracing::warn!("display {id}: macOS did not verify a safe position ({why}); releasing it");
    crate::lifecycle::note("released", id, &format!("parking failed: {why}"));
    Err(NotMade::Unparked)
}

/// Why the last parking check failed, for the display log: each display
/// not back where it was before, whether `id` and each filler is out of
/// the way, and where every display is.
fn parking_failure(
    id: u32,
    ids: &[u32],
    fillers: &[u32],
    before: &[(u32, (f64, f64))],
    arriving: &[u32],
) -> String {
    // The closet included, which macOS may move too.
    let online = cg::online();
    let rect = |d: u32| {
        let b = cg::display_bounds(d);
        format!("{},{} {}x{}", b.x, b.y, b.width, b.height)
    };
    let role = |d: u32| {
        if ids.contains(&d) {
            "ours"
        } else if cg::is_agent_screen(d) {
            "other instance"
        } else if cg::is_closet(d) {
            "closet"
        } else {
            "user"
        }
    };
    let moved: Vec<String> = before
        .iter()
        .filter(|&&(d, _)| d != id && online.contains(&d))
        .filter_map(|&(d, (x, y))| {
            let now = cg::display_bounds(d);
            ((now.x, now.y) != (x, y))
                .then(|| format!("{d} ({}) {x},{y} -> {},{}", role(d), now.x, now.y))
        })
        .collect();
    let untucked: Vec<String> = fillers
        .iter()
        .filter(|&&f| cg::is_online(f) && !tucked(f, ids, arriving))
        .map(ToString::to_string)
        .collect();
    let all: Vec<String> = online
        .iter()
        .map(|&d| format!("{d} {} {}", role(d), rect(d)))
        .collect();
    format!(
        "tucked={} attached={} not restored=[{}] untucked fillers=[{}] online=[{}]",
        tucked(id, ids, arriving),
        arrangement::attached(id, &screens(&cg::active_displays(), ids, &[])),
        moved.join("; "),
        untucked.join(", "),
        all.join("; ")
    )
}

/// A setting a test build takes from the environment, to measure what a
/// choice costs (`cargo e2e changecost`). None in a release build.
fn knob(name: &str) -> Option<String> {
    cfg!(debug_assertions)
        .then(|| std::env::var(name).ok())
        .flatten()
}

/// Keep the Viewer and the test display on the same frame budget.
pub(crate) fn viewer_fps() -> i32 {
    crate::num::trunc_i32(mode_settings().0.round()).clamp(1, 120)
}

fn class(name: &str) -> Option<&'static AnyClass> {
    let name = std::ffi::CString::new(name).ok()?;
    AnyClass::get(&name)
}
