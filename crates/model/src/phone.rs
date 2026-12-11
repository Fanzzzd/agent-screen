//! Connected phone screens: discovery metadata, session ownership, access
//! approval under Autonomy Mode, Takeover, coordinate mapping, and key/gesture
//! rules. Nothing here touches the OS.

use crate::autonomy::Mode;
use crate::model::Owner;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Canonical identifier for a connected phone or mobile simulator.
pub type PhoneId = String;

/// First display handle a phone gets (ADR 0033). Agents address a phone
/// by a `display_id` like any display; CoreGraphics display ids are small
/// counters or vendor hashes, and a real display with the same id still
/// wins at the control seam.
pub const PHONE_HANDLE_BASE: u32 = 0x7E00_0000;
const PHONE_HANDLE_SPAN: u32 = 0x0100_0000;

/// Whether `handle` lies in the range phone handles are drawn from.
pub fn is_phone_handle(handle: u32) -> bool {
    (PHONE_HANDLE_BASE..PHONE_HANDLE_BASE + PHONE_HANDLE_SPAN).contains(&handle)
}

/// The four supported phone connection backends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PhonePlatform {
    /// Android physical device (USB/wireless) or Android Emulator via ADB.
    Android,
    /// Physical iPhone/iPad connected over USB via WebDriverAgent / XCUITest.
    IosUsb,
    /// iPhone controlled through macOS iPhone Mirroring (`com.apple.ScreenContinuity`).
    IphoneMirroring,
    /// Xcode iOS Simulator via `xcrun simctl` + `Simulator.app`.
    IosSimulator,
}

impl PhonePlatform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Android => "android",
            Self::IosUsb => "ios_usb",
            Self::IphoneMirroring => "iphone_mirroring",
            Self::IosSimulator => "ios_simulator",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "android" | "adb" => Some(Self::Android),
            "ios_usb" | "ios-usb" | "wda" | "iphone_usb" | "iphone-usb" => Some(Self::IosUsb),
            "iphone_mirroring" | "iphone-mirroring" | "mirroring" | "mirror" => {
                Some(Self::IphoneMirroring)
            }
            "ios_simulator" | "ios-simulator" | "simulator" | "sim" | "simctl" => {
                Some(Self::IosSimulator)
            }
            _ => None,
        }
    }

    pub fn display_name_en(self) -> &'static str {
        match self {
            Self::Android => "Android",
            Self::IosUsb => "iPhone (USB)",
            Self::IphoneMirroring => "iPhone Mirroring",
            Self::IosSimulator => "iOS Simulator",
        }
    }

    pub fn display_name_zh(self) -> &'static str {
        match self {
            Self::Android => "Android",
            Self::IosUsb => "iPhone (USB)",
            Self::IphoneMirroring => "iPhone 镜像",
            Self::IosSimulator => "iOS 模拟器",
        }
    }

    pub fn is_ios(self) -> bool {
        matches!(
            self,
            Self::IosUsb | Self::IphoneMirroring | Self::IosSimulator
        )
    }
}

pub fn android_id(serial: &str) -> PhoneId {
    format!("android:{serial}")
}

pub fn ios_usb_id(udid: &str) -> PhoneId {
    format!("ios-usb:{udid}")
}

pub fn iphone_mirroring_id(key: &str) -> PhoneId {
    format!("ios-mirror:{key}")
}

pub fn ios_sim_id(udid: &str) -> PhoneId {
    format!("ios-sim:{udid}")
}

/// Specific transport/backend route selected for a discovered phone (ADR 0037).
///
/// Unlike [`PhonePlatform`], which names the user-facing device family and
/// identity prefix (`android:`, `ios-usb:`, `ios-mirror:`, `ios-sim:`),
/// `PhoneRoute` names the exact backend adapter that owns discovery, streaming,
/// capabilities, setup, and input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PhoneRoute {
    /// USB, emulator, or wireless ADB discovered directly from ADB.
    Adb,
    /// Saved remote Android endpoint managed by Agent Screen (`host:port`).
    AdbEndpoint,
    /// Physical USB iPhone/iPad running iOS/iPadOS 27+ via CoreDevice (`displayservice` + `dtuhidd`).
    IosCoreDevice,
    /// Physical USB iPhone/iPad running iOS 17–26 via WebDriverAgent over usbmuxd.
    IosWda,
    /// Saved remote WDA endpoint (`remote://host:port`).
    IosWdaEndpoint,
    /// Physical USB iPhone/iPad not yet paired or unlocked (route not decided yet).
    IosUsbPending,
    /// macOS iPhone Mirroring (`com.apple.ScreenContinuity`).
    IphoneMirroring,
    /// Xcode iOS Simulator (`simctl` + `Simulator.app`).
    IosSimulator,
    /// Synthetic test phone registered via `debugRegisterPhone`.
    Synthetic,
}

impl PhoneRoute {
    pub const ALL: [Self; 9] = [
        Self::Adb,
        Self::AdbEndpoint,
        Self::IosCoreDevice,
        Self::IosWda,
        Self::IosWdaEndpoint,
        Self::IosUsbPending,
        Self::IphoneMirroring,
        Self::IosSimulator,
        Self::Synthetic,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Adb => "adb",
            Self::AdbEndpoint => "adb_endpoint",
            Self::IosCoreDevice => "ios_coredevice",
            Self::IosWda => "ios_wda",
            Self::IosWdaEndpoint => "ios_wda_endpoint",
            Self::IosUsbPending => "ios_usb_pending",
            Self::IphoneMirroring => "iphone_mirroring",
            Self::IosSimulator => "ios_simulator",
            Self::Synthetic => "synthetic",
        }
    }

    pub fn is_remote(self) -> bool {
        matches!(self, Self::AdbEndpoint | Self::IosWdaEndpoint)
    }

    pub fn platform(self) -> Option<PhonePlatform> {
        match self {
            Self::Adb | Self::AdbEndpoint => Some(PhonePlatform::Android),
            Self::IosCoreDevice | Self::IosWda | Self::IosWdaEndpoint | Self::IosUsbPending => {
                Some(PhonePlatform::IosUsb)
            }
            Self::IphoneMirroring => Some(PhonePlatform::IphoneMirroring),
            Self::IosSimulator => Some(PhonePlatform::IosSimulator),
            Self::Synthetic => None,
        }
    }

    /// Default route for a `(platform, serial)` pair when no explicit CoreDevice
    /// or synthetic route is specified.
    pub fn default_for(platform: PhonePlatform, serial: &str) -> Self {
        match platform {
            PhonePlatform::Android => Self::Adb,
            PhonePlatform::IosUsb => {
                if crate::remote_phone::is_remote_ios_serial(serial) {
                    Self::IosWdaEndpoint
                } else {
                    Self::IosWda
                }
            }
            PhonePlatform::IphoneMirroring => Self::IphoneMirroring,
            PhonePlatform::IosSimulator => Self::IosSimulator,
        }
    }
}

/// Static + probed metadata of a discovered phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneInfo {
    pub id: PhoneId,
    pub platform: PhonePlatform,
    pub route: PhoneRoute,
    pub name: String,
    pub serial: String,
    pub os_version: Option<String>,
    /// Screen dimensions in screenshot pixels `(width, height)`.
    pub screen_size: (u32, u32),
    /// Whether the phone is currently ready to accept screenshots and input.
    pub available: bool,
    /// Human/agent explanation when `available` is false or setup is needed.
    pub status_note: Option<String>,
    /// True for real physical devices; false for Android emulators / iOS simulators.
    pub is_physical: bool,
}

impl PhoneInfo {
    /// The screen's size for layout. Before the phone reports one, a
    /// portrait phone's shape, so a Viewer opened that early is not a
    /// square window as wide as it is tall.
    pub fn logical_size(&self) -> (f64, f64) {
        match self.screen_size {
            (w, h) if w > 0 && h > 0 => (w as f64, h as f64),
            _ => UNKNOWN_SCREEN,
        }
    }

    pub fn platform_label_en(&self) -> &'static str {
        if self.platform == PhonePlatform::IosUsb && self.route.is_remote() {
            "iPhone (Remote)"
        } else {
            self.platform.display_name_en()
        }
    }

    pub fn platform_label_zh(&self) -> &'static str {
        if self.platform == PhonePlatform::IosUsb && self.route.is_remote() {
            "iPhone（远程）"
        } else {
            self.platform.display_name_zh()
        }
    }
}

/// Where the Agent Session last tapped or dragged on a phone, in screenshot pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PhonePointer {
    pub x: f64,
    pub y: f64,
    pub click: bool,
    pub seq: u64,
}

/// A connected phone's live control state inside Agent Screen.
#[derive(Clone, Debug, PartialEq)]
pub struct PhoneSession {
    pub info: PhoneInfo,
    pub owner: Option<Owner>,
    /// User took over control in the Viewer; agent input is refused until hand-back.
    pub takeover: bool,
    /// Pending help request reason & optional steps.
    pub help_reason: Option<String>,
    pub help_steps: Vec<String>,
    /// The user pressed Later on the Help Card: the card steps aside until
    /// the agent asks again.
    pub help_put_off: bool,
    /// Pending control request reason while in Takeover.
    pub control_request: Option<String>,
    pub pointer: Option<PhonePointer>,
    pub user_instruction: Option<String>,
    /// Optional declared purpose from `use_display` (#412).
    pub purpose: Option<String>,
    /// Optional declared expected duration in seconds from `use_display` (#412).
    pub expect_secs: Option<u64>,
    /// Monotonic attachment generation bumped on every fresh `attach` (from
    /// detached or from another session) and cleared on `detach`, so an
    /// in-flight call can detect a detach+reattach even by the same session.
    pub attachment_id: u64,
}

impl PhoneSession {
    pub fn new(info: PhoneInfo) -> Self {
        Self {
            info,
            owner: None,
            takeover: false,
            help_reason: None,
            help_steps: Vec::new(),
            help_put_off: false,
            control_request: None,
            pointer: None,
            user_instruction: None,
            purpose: None,
            expect_secs: None,
            attachment_id: 0,
        }
    }

    /// Whether this phone asks the user something: an open Help Request,
    /// or a Control Request during a Takeover.
    pub fn asking(&self) -> bool {
        self.is_live()
            && (self.help_reason.is_some() || (self.takeover && self.control_request.is_some()))
    }

    pub fn label(&self) -> String {
        match &self.owner {
            Some(owner) => format!("{} · {}", owner.client, self.info.name),
            None => self.info.name.clone(),
        }
    }

    pub fn agent_name(&self) -> &str {
        self.owner
            .as_ref()
            .map(|o| o.client.as_str())
            .unwrap_or("agent")
    }

    pub fn is_live(&self) -> bool {
        self.owner.is_some()
    }

    pub fn session_key(&self) -> Option<&str> {
        self.owner.as_ref().map(|o| o.session_key.as_str())
    }

    pub fn to_json(&self) -> Value {
        json!({
            "phoneId": self.info.id,
            "platform": self.info.platform.as_str(),
            "route": self.info.route.as_str(),
            "name": self.info.name,
            "serial": self.info.serial,
            "osVersion": self.info.os_version,
            "screenSize": {
                "width": self.info.screen_size.0,
                "height": self.info.screen_size.1,
            },
            "available": self.info.available,
            "statusNote": self.info.status_note,
            "isPhysical": self.info.is_physical,
            "attached": self.owner.is_some(),
            "attachedTo": self.owner.as_ref().map(|o| {
                let mut attached = json!({
                    "client": o.client,
                    "title": o.title,
                });
                if let Some(purpose) = &self.purpose {
                    attached["purpose"] = json!(purpose);
                }
                if let Some(expect_secs) = self.expect_secs {
                    attached["expectSeconds"] = json!(expect_secs);
                }
                attached
            }),
            "takeover": self.takeover,
            "helpRequested": self.help_reason.is_some(),
            "helpReason": self.help_reason,
            "controlRequested": self.control_request.is_some(),
        })
    }
}

/// Pick the phone `use_display` with `phone` names (ADR 0033): its
/// phone id, a platform (`android`, `ios_usb`, `iphone_mirroring`,
/// `ios_simulator`), part of its name, or `any`. Among several matches the
/// caller's own phone wins, then the only available one. The error lists
/// the phones to choose from.
pub fn choose<'a>(
    ordered: &[&'a PhoneSession],
    selector: &str,
    mine: impl Fn(&PhoneSession) -> bool,
) -> Result<&'a PhoneSession, String> {
    let wanted = selector.trim();
    let lower = wanted.to_ascii_lowercase();
    if ordered.is_empty() {
        return Err("no phone is connected; plug in an Android or iOS device, open iPhone Mirroring, or boot an iOS Simulator".into());
    }
    if let Some(exact) = ordered.iter().find(|p| p.info.id == wanted) {
        return Ok(exact);
    }
    let platform = PhonePlatform::parse(&lower);
    let matches: Vec<&'a PhoneSession> = ordered
        .iter()
        .copied()
        .filter(|p| match (lower.as_str(), platform) {
            ("" | "any", _) => true,
            (_, Some(platform)) => p.info.platform == platform,
            _ => p.info.name.to_ascii_lowercase().contains(&lower),
        })
        .collect();
    let list = |items: &[&PhoneSession]| {
        items
            .iter()
            .map(|p| {
                format!(
                    "{} ({}, {})",
                    p.info.id,
                    p.info.name,
                    p.info.platform.as_str()
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    if matches.is_empty() {
        return Err(format!(
            "no connected phone matches \"{wanted}\"; connected: {}",
            list(ordered)
        ));
    }
    // One phone seen two ways counts once: the entry Peek shows stands
    // for it, the other stays reachable by its id or platform.
    let hidden = hidden_duplicates(ordered);
    let matches: Vec<&'a PhoneSession> = if matches.len() > 1 {
        let kept: Vec<_> = matches
            .iter()
            .copied()
            .filter(|p| !hidden.contains(&p.info.id))
            .collect();
        if kept.is_empty() { matches } else { kept }
    } else {
        matches
    };
    if matches.len() == 1 {
        return Ok(matches[0]);
    }
    if let Some(own) = matches.iter().find(|p| mine(p)) {
        return Ok(own);
    }
    let available: Vec<_> = matches.iter().filter(|p| p.info.available).collect();
    if available.len() == 1 {
        return Ok(available[0]);
    }
    Err(format!(
        "several phones match \"{wanted}\": {}; pass a phone id",
        list(&matches)
    ))
}

/// The iPhone Mirroring entry and the USB iPhone it shows, when Agent
/// Screen can tell they are one phone (#378). iPhone Mirroring names no
/// device: no UDID, and its paired-device id in its preferences matches
/// none of `devicectl`'s. So:
///
/// - When the Mirroring window's title names a phone ("iPhone Mirroring
///   (name)"), the USB iPhone of that name is the one, and no other is.
/// - Otherwise, with exactly one iPhone on USB, it is that one: iPhone
///   Mirroring shows only an iPhone signed in to this Mac's Apple Account.
///   This guesses wrong only for a second person's iPhone plugged in
///   while yours is mirrored. iPads (`os_version` "iPadOS …") never pair.
/// - With several iPhones on USB and no name, none pairs.
pub fn mirrored_usb<'a>(
    phones: &[&'a PhoneSession],
) -> Option<(&'a PhoneSession, &'a PhoneSession)> {
    let mirroring = phones
        .iter()
        .copied()
        .find(|p| p.info.platform == PhonePlatform::IphoneMirroring)?;
    let iphones: Vec<&PhoneSession> = phones
        .iter()
        .copied()
        .filter(|p| {
            p.info.platform == PhonePlatform::IosUsb
                && !p.info.route.is_remote()
                && !p
                    .info
                    .os_version
                    .as_deref()
                    .is_some_and(|v| v.starts_with("iPadOS"))
        })
        .collect();
    let titled = mirroring
        .info
        .name
        .strip_prefix("iPhone Mirroring (")
        .and_then(|rest| rest.strip_suffix(')'))
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let usb = match titled {
        // Two iPhones of one name ("iPhone") can't be told apart: no pair.
        Some(name) => match iphones
            .iter()
            .copied()
            .filter(|p| p.info.name.trim().eq_ignore_ascii_case(name))
            .collect::<Vec<_>>()
            .as_slice()
        {
            [one] => *one,
            _ => return None,
        },
        None if iphones.len() == 1 => iphones[0],
        None => return None,
    };
    Some((mirroring, usb))
}

/// Which entry of a phone seen both over USB and through iPhone Mirroring
/// the user doesn't see (#378). The one an Agent Session uses shows; with
/// both in use, both do. Otherwise the one that works shows: USB while
/// WebDriverAgent answers, else iPhone Mirroring while its window is open,
/// else USB, the phone actually plugged in, whose note names both ways
/// to set it up.
pub fn hidden_duplicates(phones: &[&PhoneSession]) -> BTreeSet<PhoneId> {
    let mut hidden = BTreeSet::new();
    let Some((mirroring, usb)) = mirrored_usb(phones) else {
        return hidden;
    };
    let hide = match (usb.owner.is_some(), mirroring.owner.is_some()) {
        (true, true) => return hidden,
        (true, false) => mirroring,
        (false, true) => usb,
        (false, false) if usb.info.available => mirroring,
        (false, false) if mirroring.info.available => usb,
        (false, false) => mirroring,
    };
    hidden.insert(hide.info.id.clone());
    hidden
}

/// An unanswered request from an Agent Session to attach to a connected phone.
#[derive(Clone, Debug, PartialEq)]
pub struct PhoneAccessRequest {
    pub id: u64,
    pub phone_id: PhoneId,
    pub phone_name: String,
    pub platform: PhonePlatform,
    pub is_physical: bool,
    pub owner: Owner,
    /// Set when another Agent Session already owns this phone.
    pub held_by: Option<String>,
    /// True when the user previously declined or revoked this phone.
    pub kept_note: bool,
    pub reason: Option<String>,
}

/// Decision made by the Autonomy Mode & ownership rules when an Agent Session
/// asks to connect to a phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccessDecision {
    /// Proceed immediately without showing a confirmation card.
    Allow,
    /// Show the approval card and wait for the user's Allow / Decline answer.
    AskUser {
        kept_note: bool,
        held_by: Option<String>,
    },
}

/// Pure policy function for phone attachment under Autonomy Mode (ADR 0025 + ADR 0017).
///
/// - Another Agent Session's phone is never taken automatically in any mode.
/// - The user's explicit instruction in chat, relayed by the agent as
///   `user_instruction` (checked with `access::user_instruction`), replaces the
///   confirmation click in every mode, as it does for windows and Takeovers:
///   it allows an unclaimed phone, a Kept one too.
/// - Without one, a Kept phone (one the user declined or took back) asks.
/// - In Ask mode, without an instruction, the Phone Access Request card asks.
/// - In Auto mode, simulators/emulators auto-allow; physical phones auto-allow only
///   when the user's hands are At Rest.
/// - In YOLO mode, unclaimed non-kept phones allow immediately.
pub fn decide_access(
    mode: Mode,
    kept: bool,
    held_by_other: Option<String>,
    has_user_instruction: bool,
    is_physical: bool,
    hands_at_rest: bool,
) -> AccessDecision {
    if held_by_other.is_some() {
        return AccessDecision::AskUser {
            kept_note: false,
            held_by: held_by_other,
        };
    }
    if has_user_instruction {
        return AccessDecision::Allow;
    }
    if kept {
        return AccessDecision::AskUser {
            kept_note: true,
            held_by: None,
        };
    }
    match mode {
        Mode::Ask => AccessDecision::AskUser {
            kept_note: false,
            held_by: None,
        },
        Mode::Auto => {
            if !is_physical || hands_at_rest {
                AccessDecision::Allow
            } else {
                AccessDecision::AskUser {
                    kept_note: false,
                    held_by: None,
                }
            }
        }
        Mode::Yolo => AccessDecision::Allow,
    }
}

/// What the Help Card shows for a phone (ADR 0033).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhoneCard {
    /// A Phone Access Request, by its id.
    Access(u64),
    /// A Control Request during a phone's Takeover.
    Control(PhoneId),
    /// A phone's open Help Request.
    Help(PhoneId),
}

/// Pure state registry for discovered phones, claims, Takeover, Kept phones,
/// dismissed phones, and pending access requests.
#[derive(Default, Debug)]
pub struct Phones {
    pub devices: BTreeMap<PhoneId, PhoneSession>,
    /// Phones the user declined or explicitly disconnected from an agent.
    pub kept: BTreeSet<PhoneId>,
    /// Phones the user removed from Peek/Agent Screen until explicitly added
    /// back through Add Device.
    pub dismissed: BTreeSet<PhoneId>,
    /// Lowercased device name recorded when a named iPhone Mirroring entry is
    /// dismissed, persisted so restoring its matching USB iPhone while
    /// Mirroring is closed clears the Mirroring dismissal immediately.
    dismissed_mirroring_names: BTreeMap<PhoneId, String>,
    /// Lowercased device name recorded when a USB iPhone (non-iPadOS) is
    /// dismissed, persisted so restoring its matching Mirroring entry while USB
    /// is unplugged clears a unique offline USB dismissal immediately.
    dismissed_usb_names: BTreeMap<PhoneId, String>,
    /// Monotonic sequence number ordering user `dismiss` and `restore` actions
    /// across restarts so an older twin dismissal can never undo a newer
    /// explicit restore when an ambiguous same-name peer later disconnects.
    dismiss_seq: u64,
    /// Sequence number at which each currently dismissed phone was dismissed.
    dismissed_seq: BTreeMap<PhoneId, u64>,
    /// Sequence number at which each non-Mirroring phone ID was last explicitly
    /// restored (unique per device ID).
    restored_seq: BTreeMap<PhoneId, u64>,
    /// Sequence number at which iPhone Mirroring was last explicitly restored,
    /// keyed by lowercased device name (since Mirroring reuses one shared ID
    /// across different physical iPhones).
    restored_mirroring_seq: BTreeMap<String, u64>,
    /// Dismissed IDs loaded from a legacy array JSON file (pre-metadata schema)
    /// that have not yet been backfilled from a live scan. Only these IDs are
    /// eligible for one-time name backfill on `sync`; an explicit dismissal of
    /// an unnamed Mirroring window is never backfilled onto another iPhone.
    legacy_dismissed: BTreeSet<PhoneId>,
    pub requests: VecDeque<PhoneAccessRequest>,
    next_request_id: u64,
    next_attachment_id: u64,
    pointer_seq: u64,
    /// Display handles by phone, stable for the app's run so a phone
    /// unplugged and plugged back keeps its `display_id`.
    handles: BTreeMap<PhoneId, u32>,
    /// Last session `(session_key, connection)` that attached each phone in
    /// this app run, preserved across detach/unplug so an ended-display reply
    /// knows whether the calling session owned it in the current run.
    last_owner: BTreeMap<PhoneId, (String, u64)>,
    /// Consecutive discovery scans where a previously connected phone was
    /// absent, used by `sync_with_grace` so a momentary USB/ADB hiccup does
    /// not slam the Viewer shut or drop a live session.
    miss_counts: BTreeMap<PhoneId, u8>,
}

impl Phones {
    /// Merge a fresh discovery snapshot into the registry without losing live
    /// ownership, Takeover, or pointer state for phones that remain connected.
    /// Phones missing from `discovered` are removed immediately.
    pub fn sync(&mut self, discovered: Vec<PhoneInfo>) -> Vec<PhoneId> {
        self.sync_with_grace(discovered, 1)
    }

    /// Merge a fresh discovery snapshot while giving non-dismissed devices up
    /// to `max_misses - 1` transient scan misses (marked `available = false`
    /// while preserving ownership, Takeover, and Viewer state) before evicting
    /// them on miss `max_misses`. `max_misses <= 1` behaves identically to
    /// `sync()`.
    pub fn sync_with_grace(&mut self, discovered: Vec<PhoneInfo>, max_misses: u8) -> Vec<PhoneId> {
        let max_misses = max_misses.max(1);
        let mut seen = BTreeSet::new();
        for info in discovered {
            seen.insert(info.id.clone());
            self.miss_counts.remove(&info.id);
            if let Some(existing) = self.devices.get_mut(&info.id) {
                let preserved_size = if info.screen_size.0 > 0 && info.screen_size.1 > 0 {
                    info.screen_size
                } else {
                    existing.info.screen_size
                };
                existing.info = PhoneInfo {
                    screen_size: preserved_size,
                    ..info
                };
            } else {
                self.devices
                    .insert(info.id.clone(), PhoneSession::new(info));
            }
        }
        let missing: Vec<PhoneId> = self
            .devices
            .keys()
            .filter(|id| !seen.contains(*id))
            .cloned()
            .collect();
        let mut gone = Vec::new();
        for id in missing {
            // Dismissed devices leave immediately so offline-restore and
            // twin-propagation state stay exact.
            if self.dismissed.contains(&id) || max_misses == 1 {
                gone.push(id);
                continue;
            }
            let misses = self.miss_counts.entry(id.clone()).or_insert(0);
            *misses = misses.saturating_add(1);
            if *misses >= max_misses {
                gone.push(id);
            } else if let Some(session) = self.devices.get_mut(&id) {
                session.info.available = false;
                session.info.status_note =
                    Some("Device temporarily unreachable; reconnecting…".into());
            }
        }
        for id in &gone {
            self.devices.remove(id);
            self.miss_counts.remove(id);
            self.requests.retain(|r| &r.phone_id != id);
        }
        self.miss_counts
            .retain(|id, _| self.devices.contains_key(id));
        // Backfill device-name metadata ONLY for IDs loaded from a legacy array
        // JSON file (never for an explicit dismissal of an unnamed Mirroring
        // window, which must not later bind to whichever iPhone Mirroring opens).
        let legacy_online: Vec<PhoneId> = self
            .devices
            .keys()
            .filter(|id| self.dismissed.contains(*id) && self.legacy_dismissed.contains(*id))
            .cloned()
            .collect();
        for id in legacy_online {
            if self.note_dismissed_name_if_missing(&id) {
                self.legacy_dismissed.remove(&id);
            }
        }
        // Propagate dismissal across an active, explicitly named iPhone
        // Mirroring + USB pair (never for unnamed "iPhone Mirroring" or iPads),
        // UNLESS the visible side was explicitly restored more recently than
        // the hidden side was dismissed (scoped by Mirroring device name so
        // restoring Mirroring for iPhone A never suppresses propagation for
        // iPhone B, and dismissing Mirroring for iPhone A or an unnamed
        // Mirroring window never hides USB B).
        if let Some((mirroring_id, usb_id)) = self.active_named_mirroring_usb_pair() {
            let m_name = self
                .devices
                .get(&mirroring_id)
                .and_then(|p| Self::mirroring_device_name(&p.info));
            let m_dismissed = self.dismissed.contains(&mirroring_id);
            let u_dismissed = self.dismissed.contains(&usb_id);
            if m_dismissed && !u_dismissed {
                let name_matches = m_name.as_ref().is_some_and(|cur| {
                    self.dismissed_mirroring_names
                        .get(&mirroring_id)
                        .is_some_and(|recorded| recorded == cur)
                });
                let m_seq = self.dismissed_seq.get(&mirroring_id).copied().unwrap_or(0);
                let u_restored = self.restored_seq.get(&usb_id).copied();
                if name_matches && !u_restored.is_some_and(|r| r > m_seq) {
                    self.dismissed.insert(usb_id.clone());
                    self.dismissed_seq.insert(usb_id.clone(), m_seq);
                    self.restored_seq.remove(&usb_id);
                    self.note_dismissed_name(&mirroring_id);
                    self.note_dismissed_name(&usb_id);
                    self.detach(&usb_id, true);
                    self.requests.retain(|r| r.phone_id != usb_id);
                }
            } else if u_dismissed && !m_dismissed {
                let u_seq = self.dismissed_seq.get(&usb_id).copied().unwrap_or(0);
                let m_restored = m_name
                    .as_deref()
                    .and_then(|name| self.restored_mirroring_seq.get(name).copied());
                if !m_restored.is_some_and(|r| r > u_seq) {
                    self.dismissed.insert(mirroring_id.clone());
                    self.dismissed_seq.insert(mirroring_id.clone(), u_seq);
                    if let Some(name) = m_name {
                        self.restored_mirroring_seq.remove(&name);
                    }
                    self.note_dismissed_name(&mirroring_id);
                    self.note_dismissed_name(&usb_id);
                    self.detach(&mirroring_id, true);
                    self.requests.retain(|r| r.phone_id != mirroring_id);
                }
            }
        }
        gone
    }

    pub fn get(&self, id: &str) -> Option<&PhoneSession> {
        self.devices.get(id)
    }

    /// The display handle of `phone_id`, assigned on first use.
    pub fn handle(&mut self, phone_id: &str) -> u32 {
        if let Some(handle) = self.handles.get(phone_id) {
            return *handle;
        }
        let handle = PHONE_HANDLE_BASE + (self.handles.len() as u32 % PHONE_HANDLE_SPAN);
        self.handles.insert(phone_id.to_string(), handle);
        handle
    }

    /// The phone a display handle names, if it was ever assigned.
    pub fn by_handle(&self, handle: u32) -> Option<&PhoneId> {
        self.handles
            .iter()
            .find_map(|(id, h)| (*h == handle).then_some(id))
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut PhoneSession> {
        self.devices.get_mut(id)
    }

    /// Load persisted dismissed phone IDs (e.g. from the `dismissed-phones` record).
    pub fn load_dismissed(&mut self, ids: impl IntoIterator<Item = PhoneId>) {
        self.dismissed = ids.into_iter().filter(|id| !id.is_empty()).collect();
        self.dismissed_mirroring_names
            .retain(|id, _| self.dismissed.contains(id));
        self.dismissed_usb_names
            .retain(|id, _| self.dismissed.contains(id));
        self.dismissed_seq
            .retain(|id, _| self.dismissed.contains(id));
        self.restored_seq
            .retain(|id, _| !self.dismissed.contains(id));
        self.legacy_dismissed
            .retain(|id| self.dismissed.contains(id));
    }

    /// Load persisted dismissal state (both IDs and device-name pairing maps)
    /// from JSON, accepting either the current object schema or a legacy array.
    pub fn load_dismissed_json(&mut self, text: &str) {
        self.dismissed.clear();
        self.dismissed_mirroring_names.clear();
        self.dismissed_usb_names.clear();
        self.dismiss_seq = 0;
        self.dismissed_seq.clear();
        self.restored_seq.clear();
        self.restored_mirroring_seq.clear();
        self.legacy_dismissed.clear();
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return;
        };
        if let Some(arr) = value.as_array() {
            for item in arr {
                if let Some(id) = item.as_str().filter(|s| !s.is_empty()) {
                    self.dismissed.insert(id.to_string());
                    self.legacy_dismissed.insert(id.to_string());
                }
            }
            return;
        }
        let Some(obj) = value.as_object() else {
            return;
        };
        if let Some(arr) = obj.get("ids").and_then(serde_json::Value::as_array) {
            for item in arr {
                if let Some(id) = item.as_str().filter(|s| !s.is_empty()) {
                    self.dismissed.insert(id.to_string());
                }
            }
        }
        if let Some(map) = obj
            .get("mirroringNames")
            .and_then(serde_json::Value::as_object)
        {
            for (k, v) in map {
                if self.dismissed.contains(k)
                    && let Some(name) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
                {
                    self.dismissed_mirroring_names
                        .insert(k.clone(), name.to_lowercase());
                }
            }
        }
        if let Some(map) = obj.get("usbNames").and_then(serde_json::Value::as_object) {
            for (k, v) in map {
                if self.dismissed.contains(k)
                    && let Some(name) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
                {
                    self.dismissed_usb_names
                        .insert(k.clone(), name.to_lowercase());
                }
            }
        }
        let mut max_seq = obj
            .get("seq")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if let Some(map) = obj
            .get("dismissedSeq")
            .and_then(serde_json::Value::as_object)
        {
            for (k, v) in map {
                if self.dismissed.contains(k)
                    && let Some(seq) = v.as_u64()
                {
                    self.dismissed_seq.insert(k.clone(), seq);
                    max_seq = max_seq.max(seq);
                }
            }
        }
        if let Some(map) = obj
            .get("restoredSeq")
            .and_then(serde_json::Value::as_object)
        {
            for (k, v) in map {
                if !k.is_empty()
                    && !self.dismissed.contains(k)
                    && let Some(seq) = v.as_u64()
                {
                    self.restored_seq.insert(k.clone(), seq);
                    max_seq = max_seq.max(seq);
                }
            }
        }
        if let Some(map) = obj
            .get("restoredMirroringSeq")
            .and_then(serde_json::Value::as_object)
        {
            for (k, v) in map {
                let name = k.trim().to_lowercase();
                if !name.is_empty()
                    && let Some(seq) = v.as_u64()
                {
                    self.restored_mirroring_seq.insert(name, seq);
                    max_seq = max_seq.max(seq);
                }
            }
        }
        if let Some(arr) = obj.get("legacyIds").and_then(serde_json::Value::as_array) {
            for item in arr {
                if let Some(id) = item.as_str().filter(|s| !s.is_empty())
                    && self.dismissed.contains(id)
                {
                    self.legacy_dismissed.insert(id.to_string());
                }
            }
        }
        self.dismiss_seq = max_seq;
    }

    /// Serialize dismissed phone IDs and device-name pairing metadata to JSON.
    pub fn dismissed_to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "ids": self.dismissed.iter().collect::<Vec<_>>(),
            "mirroringNames": self.dismissed_mirroring_names,
            "usbNames": self.dismissed_usb_names,
            "seq": self.dismiss_seq,
            "dismissedSeq": self.dismissed_seq,
            "restoredSeq": self.restored_seq,
            "restoredMirroringSeq": self.restored_mirroring_seq,
            "legacyIds": self.legacy_dismissed.iter().collect::<Vec<_>>(),
        })
    }

    /// Parse persisted dismissed phone IDs from JSON (array or object schema),
    /// ignoring malformed input.
    pub fn dismissed_from_json(text: &str) -> BTreeSet<PhoneId> {
        let mut phones = Phones::default();
        phones.load_dismissed_json(text);
        phones.dismissed
    }

    fn mirroring_device_name(info: &PhoneInfo) -> Option<String> {
        if info.platform != PhonePlatform::IphoneMirroring || !info.available {
            return None;
        }
        let raw = info.name.trim();
        if raw.is_empty() || raw.eq_ignore_ascii_case("iPhone Mirroring") {
            return None;
        }
        let inner = if let Some(rest) = raw
            .strip_prefix("iPhone Mirroring (")
            .and_then(|rest| rest.strip_suffix(')'))
        {
            rest.trim()
        } else {
            raw
        };
        (!inner.is_empty()).then(|| inner.to_lowercase())
    }

    fn usb_iphone_name(info: &PhoneInfo) -> Option<String> {
        if info.platform != PhonePlatform::IosUsb
            || info
                .os_version
                .as_deref()
                .is_some_and(|v| v.starts_with("iPadOS"))
        {
            return None;
        }
        let trimmed = info.name.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_lowercase())
    }

    fn note_dismissed_name(&mut self, id: &str) {
        let Some(info) = self.devices.get(id).map(|p| &p.info) else {
            return;
        };
        if let Some(name) = Self::mirroring_device_name(info) {
            self.dismissed_mirroring_names.insert(id.to_string(), name);
        } else if let Some(name) = Self::usb_iphone_name(info) {
            self.dismissed_usb_names.insert(id.to_string(), name);
        }
    }

    fn note_dismissed_name_if_missing(&mut self, id: &str) -> bool {
        let Some(info) = self.devices.get(id).map(|p| &p.info) else {
            return false;
        };
        if let Some(name) = Self::mirroring_device_name(info) {
            self.dismissed_mirroring_names
                .entry(id.to_string())
                .or_insert(name);
            true
        } else if let Some(name) = Self::usb_iphone_name(info) {
            self.dismissed_usb_names
                .entry(id.to_string())
                .or_insert(name);
            true
        } else {
            false
        }
    }

    fn record_restored_seq(&mut self, pid: &str, seq: u64, mirroring_name: Option<String>) {
        let is_mirroring = mirroring_name.is_some()
            || self
                .devices
                .get(pid)
                .is_some_and(|p| p.info.platform == PhonePlatform::IphoneMirroring)
            || self.dismissed_mirroring_names.contains_key(pid);
        if is_mirroring {
            // Prefer an explicit pairing name (e.g. restoring USB A clears
            // Mirroring's saved A dismissal without recording a restore for B
            // if Mirroring currently displays B), then the dismissed name, then
            // the live Mirroring name.
            let name = mirroring_name
                .or_else(|| self.dismissed_mirroring_names.get(pid).cloned())
                .or_else(|| {
                    self.devices
                        .get(pid)
                        .and_then(|p| Self::mirroring_device_name(&p.info))
                });
            if let Some(name) = name {
                self.restored_mirroring_seq.insert(name, seq);
            }
        } else {
            self.restored_seq.insert(pid.to_string(), seq);
        }
    }

    /// Active `(mirroring_id, usb_id)` pair ONLY when Mirroring is currently
    /// available AND carries an explicit non-placeholder device name that
    /// uniquely matches one connected USB iPhone (excluding iPads).
    fn active_named_mirroring_usb_pair(&self) -> Option<(PhoneId, PhoneId)> {
        let ordered = self.ordered_all();
        let mirroring = ordered
            .iter()
            .copied()
            .find(|p| p.info.platform == PhonePlatform::IphoneMirroring && p.info.available)?;
        let device_name = Self::mirroring_device_name(&mirroring.info)?;
        let mut matches = ordered
            .iter()
            .copied()
            .filter(|p| Self::usb_iphone_name(&p.info).as_deref() == Some(device_name.as_str()));
        let usb = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some((mirroring.info.id.clone(), usb.info.id.clone()))
    }

    /// The mirrored/USB twin that shares dismissal state with `phone_id`.
    fn paired_dismiss_twin(&self, phone_id: &str) -> Option<PhoneId> {
        let (mirroring_id, usb_id) = self.active_named_mirroring_usb_pair()?;
        if mirroring_id == phone_id {
            Some(usb_id)
        } else if usb_id == phone_id {
            Some(mirroring_id)
        } else {
            None
        }
    }

    pub fn is_dismissed(&self, id: &str) -> bool {
        self.dismissed.contains(id)
    }

    /// Remove `id` (and its active named mirrored/USB twin for the same physical
    /// phone, if present) from Peek and agent discovery until the user adds it
    /// back. Detaches any live agent session and drops pending access requests
    /// for affected entries. Returns every affected `PhoneId`.
    pub fn dismiss(&mut self, id: &str) -> Vec<PhoneId> {
        let mut affected = vec![id.to_string()];
        if let Some(twin) = self.paired_dismiss_twin(id)
            && !affected.contains(&twin)
        {
            affected.push(twin);
        }
        self.dismiss_seq = self.dismiss_seq.saturating_add(1);
        let seq = self.dismiss_seq;
        for pid in &affected {
            self.dismissed.insert(pid.clone());
            self.legacy_dismissed.remove(pid);
            self.dismissed_seq.insert(pid.clone(), seq);
            self.restored_seq.remove(pid);
            if let Some(name) = self
                .devices
                .get(pid)
                .and_then(|p| Self::mirroring_device_name(&p.info))
            {
                self.restored_mirroring_seq.remove(&name);
            }
            self.note_dismissed_name(pid);
            self.miss_counts.remove(pid);
            self.detach(pid, true);
            self.requests.retain(|r| r.phone_id != *pid);
        }
        affected
    }

    /// Restore a previously removed phone (and its active or saved-name
    /// mirrored/USB counterpart, if uniquely matched) so it shows in Peek and
    /// is available to agents again without being re-hidden when the other
    /// transport reconnects.
    pub fn restore(&mut self, id: &str) -> bool {
        let direct_mirroring_name = self
            .devices
            .get(id)
            .and_then(|p| Self::mirroring_device_name(&p.info));
        let mut to_restore: Vec<(PhoneId, Option<String>)> =
            vec![(id.to_string(), direct_mirroring_name)];
        let has_id = |list: &[(PhoneId, Option<String>)], target: &str| {
            list.iter().any(|(pid, _)| pid == target)
        };
        if let Some(twin) = self.paired_dismiss_twin(id)
            && !has_id(&to_restore, &twin)
        {
            let twin_name = self
                .devices
                .get(&twin)
                .and_then(|p| Self::mirroring_device_name(&p.info));
            to_restore.push((twin, twin_name));
        }
        if let Some(info) = self.devices.get(id).map(|p| &p.info) {
            if let Some(name) = Self::usb_iphone_name(info) {
                let unique_connected_usb = self
                    .devices
                    .values()
                    .filter(|p| Self::usb_iphone_name(&p.info).as_deref() == Some(name.as_str()))
                    .count()
                    == 1;
                let other_dismissed_usb_same_name = self
                    .dismissed_usb_names
                    .iter()
                    .any(|(u_id, u_name)| u_id != id && u_name == &name);
                if unique_connected_usb && !other_dismissed_usb_same_name {
                    for (m_id, m_name) in &self.dismissed_mirroring_names {
                        if m_name == &name && !has_id(&to_restore, m_id) {
                            to_restore.push((m_id.clone(), Some(name.clone())));
                        }
                    }
                }
            } else if let Some(name) = Self::mirroring_device_name(info) {
                let matching_usb: Vec<PhoneId> = self
                    .dismissed_usb_names
                    .iter()
                    .filter(|(_, u_name)| *u_name == &name)
                    .map(|(u_id, _)| u_id.clone())
                    .collect();
                if matching_usb.len() == 1 {
                    let candidate = &matching_usb[0];
                    let other_connected_usb_same_name = self.devices.values().any(|p| {
                        &p.info.id != candidate
                            && Self::usb_iphone_name(&p.info).as_deref() == Some(name.as_str())
                    });
                    if !other_connected_usb_same_name && !has_id(&to_restore, candidate) {
                        to_restore.push((candidate.clone(), None));
                    }
                }
            }
        }
        let next_seq = self.dismiss_seq.saturating_add(1);
        let mut restored = false;
        for (pid, mirroring_name) in to_restore {
            if self.dismissed.remove(&pid) {
                restored = true;
                self.record_restored_seq(&pid, next_seq, mirroring_name);
            }
            self.legacy_dismissed.remove(&pid);
            self.dismissed_mirroring_names.remove(&pid);
            self.dismissed_usb_names.remove(&pid);
            self.dismissed_seq.remove(&pid);
        }
        if restored {
            self.dismiss_seq = next_seq;
        }
        restored
    }

    /// Restore only removed phone IDs that are currently offline (not in
    /// `self.devices`), keeping connected devices that the user chose to hide.
    /// Returns the number of restored offline IDs.
    pub fn restore_offline(&mut self) -> usize {
        let offline: Vec<PhoneId> = self
            .dismissed
            .iter()
            .filter(|id| !self.devices.contains_key(*id))
            .cloned()
            .collect();
        if offline.is_empty() {
            return 0;
        }
        self.dismiss_seq = self.dismiss_seq.saturating_add(1);
        let seq = self.dismiss_seq;
        for id in &offline {
            self.dismissed.remove(id);
            self.legacy_dismissed.remove(id);
            self.record_restored_seq(id, seq, None);
            self.dismissed_mirroring_names.remove(id);
            self.dismissed_usb_names.remove(id);
            self.dismissed_seq.remove(id);
        }
        offline.len()
    }

    /// Restore every removed phone ID. Returns the number restored.
    pub fn restore_all(&mut self) -> usize {
        let all: Vec<PhoneId> = self.dismissed.iter().cloned().collect();
        if all.is_empty() {
            return 0;
        }
        self.dismiss_seq = self.dismiss_seq.saturating_add(1);
        let seq = self.dismiss_seq;
        self.dismissed.clear();
        self.legacy_dismissed.clear();
        for id in &all {
            self.record_restored_seq(id, seq, None);
        }
        self.dismissed_mirroring_names.clear();
        self.dismissed_usb_names.clear();
        self.dismissed_seq.clear();
        all.len()
    }

    /// All discovered phones sorted by live/available/name/id, including
    /// dismissed ones.
    fn ordered_all(&self) -> Vec<&PhoneSession> {
        let mut list: Vec<&PhoneSession> = self.devices.values().collect();
        list.sort_by(|a, b| {
            let rank = |p: &PhoneSession| -> u8 {
                if p.owner.is_some() {
                    0
                } else if p.info.available {
                    1
                } else {
                    2
                }
            };
            rank(a)
                .cmp(&rank(b))
                .then_with(|| a.info.name.cmp(&b.info.name))
                .then_with(|| a.info.id.cmp(&b.info.id))
        });
        list
    }

    /// Ordered active (non-dismissed) phones for Peek and agent listings: live
    /// agent-owned phones first, then available idle phones, then unavailable
    /// ones, sorted by name/id.
    pub fn ordered(&self) -> Vec<&PhoneSession> {
        self.ordered_all()
            .into_iter()
            .filter(|p| !self.dismissed.contains(&p.info.id))
            .collect()
    }

    /// The phones the user sees, one per physical phone (#378): as
    /// [`Phones::ordered`], without the entry [`hidden_duplicates`] hides
    /// when iPhone Mirroring shows an iPhone that is also on USB.
    pub fn shown(&self) -> Vec<&PhoneSession> {
        let ordered = self.ordered();
        let hidden = hidden_duplicates(&ordered);
        ordered
            .into_iter()
            .filter(|p| !hidden.contains(&p.info.id))
            .collect()
    }

    /// Currently discovered phones the user previously removed, deduplicated
    /// only when both transports form an active uniquely named Mirroring+USB
    /// pair (so restoring that single row restores both together).
    pub fn dismissed_shown(&self) -> Vec<&PhoneSession> {
        let all = self.ordered_all();
        let hidden = match self.active_named_mirroring_usb_pair() {
            Some((m_id, u_id))
                if self.dismissed.contains(&m_id) && self.dismissed.contains(&u_id) =>
            {
                hidden_duplicates(&all)
            }
            _ => BTreeSet::new(),
        };
        all.into_iter()
            .filter(|p| self.dismissed.contains(&p.info.id) && !hidden.contains(&p.info.id))
            .collect()
    }

    /// Number of dismissed phone IDs that are not currently connected (offline),
    /// so Add Device can offer a way to clear stale removals.
    pub fn dismissed_offline_count(&self) -> usize {
        self.dismissed
            .iter()
            .filter(|id| !self.devices.contains_key(*id))
            .count()
    }

    /// The other entry for the same physical phone as `phone_id`, when
    /// [`mirrored_usb`] pairs them.
    pub fn same_phone(&self, phone_id: &str) -> Option<&PhoneId> {
        let ordered = self.ordered_all();
        let (mirroring, usb) = mirrored_usb(&ordered)?;
        if mirroring.info.id == phone_id {
            Some(&usb.info.id)
        } else if usb.info.id == phone_id {
            Some(&mirroring.info.id)
        } else {
            None
        }
    }
}

/// Whether `(caller_key, caller_conn)` matches `(owner_key, owner_conn)`.
/// When both sides carry a non-empty `session_key`, session identity takes
/// precedence over `connection` because distinct sessions can share one
/// control connection (ADR 0016).
pub fn owner_matches(owner_key: &str, owner_conn: u64, caller_key: &str, caller_conn: u64) -> bool {
    if !caller_key.is_empty() && !owner_key.is_empty() {
        owner_key == caller_key
    } else {
        owner_conn == caller_conn
    }
}

impl Phones {
    /// Whether `(session_key, connection)` was the last owner of `phone_id` in
    /// this app run.
    pub fn was_owned_by(&self, phone_id: &str, session_key: &str, connection: u64) -> bool {
        self.last_owner
            .get(phone_id)
            .is_some_and(|(key, conn)| owner_matches(key, *conn, session_key, connection))
    }

    /// Attach `owner` to `phone_id`, clearing any prior Kept mark. Returns the
    /// phone's `attachment_id` (bumped whenever transitioning from detached or
    /// another session).
    pub fn attach(
        &mut self,
        phone_id: &str,
        owner: Owner,
        user_instruction: Option<String>,
    ) -> Result<u64, &'static str> {
        if self.is_dismissed(phone_id) {
            return Err("phone has been removed");
        }
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return Err("phone not found");
        };
        let same_session = phone
            .owner
            .as_ref()
            .is_some_and(|o| o.session_key == owner.session_key);
        self.last_owner.insert(
            phone_id.to_string(),
            (owner.session_key.clone(), owner.connection),
        );
        phone.owner = Some(owner);
        if !same_session || phone.attachment_id == 0 {
            self.next_attachment_id += 1;
            phone.attachment_id = self.next_attachment_id;
        }
        if !same_session {
            phone.takeover = false;
            phone.help_reason = None;
            phone.help_steps.clear();
            phone.help_put_off = false;
            phone.control_request = None;
            phone.pointer = None;
            phone.user_instruction = None;
            phone.purpose = None;
            phone.expect_secs = None;
        }
        if user_instruction.is_some() {
            phone.user_instruction = user_instruction;
        }
        self.kept.remove(phone_id);
        Ok(phone.attachment_id)
    }

    /// Update structured negotiation intent declared on `use_display` (#412).
    pub fn set_intent(
        &mut self,
        phone_id: &str,
        purpose: Option<String>,
        expect_secs: Option<u64>,
    ) {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return;
        };
        if purpose.is_some() {
            phone.purpose = purpose;
        }
        if expect_secs.is_some() {
            phone.expect_secs = expect_secs;
        }
    }

    /// Detach `phone_id`. When `by_user` is true, marks the phone as Kept so
    /// Auto/YOLO will not immediately re-claim it.
    pub fn detach(&mut self, phone_id: &str, by_user: bool) -> bool {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return false;
        };
        let had = phone.owner.take().is_some();
        phone.attachment_id = 0;
        phone.takeover = false;
        phone.help_reason = None;
        phone.help_steps.clear();
        phone.help_put_off = false;
        phone.control_request = None;
        phone.pointer = None;
        phone.user_instruction = None;
        phone.purpose = None;
        phone.expect_secs = None;
        if by_user {
            self.kept.insert(phone_id.to_string());
        }
        had
    }

    /// Release all phones owned by a closed control connection.
    pub fn release_connection(&mut self, connection: u64) -> Vec<PhoneId> {
        let ids: Vec<PhoneId> = self
            .devices
            .iter()
            .filter(|(_, p)| p.owner.as_ref().is_some_and(|o| o.connection == connection))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            self.detach(id, false);
        }
        self.requests.retain(|r| r.owner.connection != connection);
        ids
    }

    /// Enqueue a pending user approval card for `phone_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_request(
        &mut self,
        phone_id: PhoneId,
        phone_name: String,
        platform: PhonePlatform,
        is_physical: bool,
        owner: Owner,
        held_by: Option<String>,
        kept_note: bool,
        reason: Option<String>,
    ) -> u64 {
        self.next_request_id += 1;
        let id = self.next_request_id;
        self.requests.push_back(PhoneAccessRequest {
            id,
            phone_id,
            phone_name,
            platform,
            is_physical,
            owner,
            held_by,
            kept_note,
            reason,
        });
        id
    }

    pub fn front_request(&self) -> Option<&PhoneAccessRequest> {
        self.requests.front()
    }

    pub fn take_request(&mut self, request_id: u64) -> Option<PhoneAccessRequest> {
        let idx = self.requests.iter().position(|r| r.id == request_id)?;
        self.requests.remove(idx)
    }

    pub fn begin_takeover(&mut self, phone_id: &str) -> bool {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return false;
        };
        if phone.owner.is_none() || phone.takeover {
            return false;
        }
        phone.takeover = true;
        true
    }

    pub fn end_takeover(&mut self, phone_id: &str) -> bool {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return false;
        };
        if !phone.takeover {
            return false;
        }
        phone.takeover = false;
        phone.control_request = None;
        phone.help_reason = None;
        phone.help_steps.clear();
        phone.help_put_off = false;
        true
    }

    pub fn request_help(&mut self, phone_id: &str, reason: String, steps: Vec<String>) -> bool {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return false;
        };
        if phone.owner.is_none() {
            return false;
        }
        phone.help_reason = Some(reason);
        phone.help_steps = steps;
        phone.help_put_off = false;
        true
    }

    /// Later on the Help Card: the card steps aside for this request; the
    /// orange icon and Peek still show it.
    pub fn put_off_help(&mut self, phone_id: &str) -> bool {
        match self.devices.get_mut(phone_id) {
            Some(phone) if phone.help_reason.is_some() => {
                phone.help_put_off = true;
                true
            }
            _ => false,
        }
    }

    /// Keep Control on a phone's Control Request card: the Takeover stays
    /// and the request goes.
    pub fn keep_control(&mut self, phone_id: &str) -> bool {
        self.devices
            .get_mut(phone_id)
            .is_some_and(|phone| phone.control_request.take().is_some())
    }

    /// What the Help Card shows for phones, if anything: the first Phone
    /// Access Request, then a Control Request, then a Help Request the user
    /// hasn't put off, whose phone the Viewer doesn't show and that no
    /// Takeover answers yet, as for a display (ADR 0033).
    pub fn card(&self, viewing: Option<&str>) -> Option<PhoneCard> {
        if let Some(request) = self.requests.front() {
            return Some(PhoneCard::Access(request.id));
        }
        let live = || self.devices.values().filter(|p| p.is_live());
        live()
            .find(|p| p.takeover && p.control_request.is_some())
            .map(|p| PhoneCard::Control(p.info.id.clone()))
            .or_else(|| {
                live()
                    .find(|p| {
                        p.help_reason.is_some()
                            && !p.takeover
                            && !p.help_put_off
                            && viewing != Some(p.info.id.as_str())
                    })
                    .map(|p| PhoneCard::Help(p.info.id.clone()))
            })
    }

    /// How many phone requests wait on the user, for the menu bar icon's
    /// count: access requests, open Help Requests, put off or not, and
    /// Control Requests.
    pub fn asking_count(&self) -> usize {
        self.requests.len() + self.devices.values().filter(|p| p.asking()).count()
    }

    pub fn clear_help(&mut self, phone_id: &str) -> bool {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return false;
        };
        let had = phone.help_reason.take().is_some();
        phone.help_steps.clear();
        phone.help_put_off = false;
        had
    }

    pub fn request_control(&mut self, phone_id: &str, reason: String) -> bool {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return false;
        };
        if !phone.takeover {
            return false;
        }
        phone.control_request = Some(reason);
        true
    }

    pub fn note_pointer(&mut self, phone_id: &str, x: f64, y: f64, click: bool) {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return;
        };
        self.pointer_seq += 1;
        phone.pointer = Some(PhonePointer {
            x,
            y,
            click,
            seq: self.pointer_seq,
        });
    }

    pub fn update_screen_size(&mut self, phone_id: &str, size: (u32, u32)) {
        if size.0 == 0 || size.1 == 0 {
            return;
        }
        if let Some(phone) = self.devices.get_mut(phone_id) {
            phone.info.screen_size = size;
        }
    }
}

/// Unified logical hardware/navigation keys across Android and iOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PhoneKey {
    Home,
    Back,
    Recents,
    Power,
    Lock,
    Unlock,
    Mute,
    VolumeUp,
    VolumeDown,
    Enter,
    Backspace,
    Tab,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Menu,
    Wake,
    Sleep,
}

impl PhoneKey {
    pub const ALL: [Self; 20] = [
        Self::Home,
        Self::Back,
        Self::Recents,
        Self::Power,
        Self::Lock,
        Self::Unlock,
        Self::Mute,
        Self::VolumeUp,
        Self::VolumeDown,
        Self::Enter,
        Self::Backspace,
        Self::Tab,
        Self::Escape,
        Self::Up,
        Self::Down,
        Self::Left,
        Self::Right,
        Self::Menu,
        Self::Wake,
        Self::Sleep,
    ];

    pub const fn index(self) -> u8 {
        match self {
            Self::Home => 0,
            Self::Back => 1,
            Self::Recents => 2,
            Self::Power => 3,
            Self::Lock => 4,
            Self::Unlock => 5,
            Self::Mute => 6,
            Self::VolumeUp => 7,
            Self::VolumeDown => 8,
            Self::Enter => 9,
            Self::Backspace => 10,
            Self::Tab => 11,
            Self::Escape => 12,
            Self::Up => 13,
            Self::Down => 14,
            Self::Left => 15,
            Self::Right => 16,
            Self::Menu => 17,
            Self::Wake => 18,
            Self::Sleep => 19,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "home" => Some(Self::Home),
            "back" => Some(Self::Back),
            "recents" | "app_switcher" | "appswitcher" | "overview" => Some(Self::Recents),
            "power" => Some(Self::Power),
            "lock" => Some(Self::Lock),
            "unlock" => Some(Self::Unlock),
            "mute" | "silent" | "ringer" | "action" => Some(Self::Mute),
            "volume_up" | "volumeup" | "vol_up" => Some(Self::VolumeUp),
            "volume_down" | "volumedown" | "vol_down" => Some(Self::VolumeDown),
            "enter" | "return" => Some(Self::Enter),
            "backspace" | "delete" => Some(Self::Backspace),
            "tab" => Some(Self::Tab),
            "escape" | "esc" => Some(Self::Escape),
            "up" | "arrow_up" => Some(Self::Up),
            "down" | "arrow_down" => Some(Self::Down),
            "left" | "arrow_left" => Some(Self::Left),
            "right" | "arrow_right" => Some(Self::Right),
            "menu" => Some(Self::Menu),
            "wake" | "wakeup" => Some(Self::Wake),
            "sleep" => Some(Self::Sleep),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Back => "back",
            Self::Recents => "recents",
            Self::Power => "power",
            Self::Lock => "lock",
            Self::Unlock => "unlock",
            Self::Mute => "mute",
            Self::VolumeUp => "volume_up",
            Self::VolumeDown => "volume_down",
            Self::Enter => "enter",
            Self::Backspace => "backspace",
            Self::Tab => "tab",
            Self::Escape => "escape",
            Self::Up => "up",
            Self::Down => "down",
            Self::Left => "left",
            Self::Right => "right",
            Self::Menu => "menu",
            Self::Wake => "wake",
            Self::Sleep => "sleep",
        }
    }

    /// Standard Android `KeyEvent` integer keycode (single source of truth in
    /// [`crate::phone_caps::android_keycode`]).
    pub fn android_keycode(self) -> Option<u32> {
        crate::phone_caps::android_keycode(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

impl ScrollDirection {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }
}

/// Map a window-local point `(x, y)` inside `content_rect` (`[x, y, w, h]`) to
/// phone screenshot pixels `(px, py)`. Returns `None` if outside the phone image.
pub fn map_viewer_point(
    point: (f64, f64),
    content_rect: [f64; 4],
    screen_size: (u32, u32),
) -> Option<(f64, f64)> {
    let [rx, ry, rw, rh] = content_rect;
    if rw <= 0.0 || rh <= 0.0 || screen_size.0 == 0 || screen_size.1 == 0 {
        return None;
    }
    let (px, py) = point;
    if px < rx || px > rx + rw || py < ry || py > ry + rh {
        return None;
    }
    let u = ((px - rx) / rw).clamp(0.0, 1.0);
    let v = ((py - ry) / rh).clamp(0.0, 1.0);
    Some((
        (u * (screen_size.0.saturating_sub(1) as f64)).round(),
        (v * (screen_size.1.saturating_sub(1) as f64)).round(),
    ))
}

/// What the Viewer should send to a phone with direct input. `T` names the
/// phone, so a lift always goes to the phone that got the matching down.
#[derive(Clone, Debug, PartialEq)]
pub enum PointerAction<T> {
    Down {
        target: T,
        point: (f64, f64),
        click_count: i64,
    },
    Drag {
        target: T,
        point: (f64, f64),
    },
    Up {
        target: T,
        point: (f64, f64),
        click_count: i64,
    },
}

/// The user's left button on a direct phone in the Viewer. It makes sure a
/// touch that went down is lifted exactly once, wherever the button comes up:
/// inside the picture, outside it, outside the window, or never seen at all.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewerPointer<T> {
    active: Option<(T, (f64, f64), i64)>,
}

impl<T> Default for ViewerPointer<T> {
    fn default() -> Self {
        Self { active: None }
    }
}

impl<T: Clone> ViewerPointer<T> {
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// The phone holding a touch, if any.
    pub fn target(&self) -> Option<&T> {
        self.active.as_ref().map(|(t, _, _)| t)
    }

    /// Button went down on `target`. A touch still held from before is lifted first.
    pub fn down(
        &mut self,
        target: T,
        point: (f64, f64),
        click_count: i64,
    ) -> Vec<PointerAction<T>> {
        let mut out: Vec<_> = self.cancel().into_iter().collect();
        self.active = Some((target.clone(), point, click_count));
        out.push(PointerAction::Down {
            target,
            point,
            click_count,
        });
        out
    }

    /// Pointer moved. `dragging` is whether the button is still held. A move
    /// without the button means the release was missed: lift now.
    pub fn move_to(
        &mut self,
        dragging: bool,
        point: Option<(f64, f64)>,
    ) -> Option<PointerAction<T>> {
        let (target, last, click_count) = self.active.as_mut()?;
        if dragging {
            let point = point?;
            *last = point;
            return Some(PointerAction::Drag {
                target: target.clone(),
                point,
            });
        }
        let click_count = *click_count;
        self.up(point, click_count)
    }

    /// Button came up (inside or outside the picture). `None` for a point
    /// lifts where the finger last was. No-op when nothing is held.
    pub fn up(&mut self, point: Option<(f64, f64)>, click_count: i64) -> Option<PointerAction<T>> {
        let (target, last, _) = self.active.take()?;
        Some(PointerAction::Up {
            target,
            point: point.unwrap_or(last),
            click_count,
        })
    }

    /// The phone went away (switch, unavailable, Viewer closed): lift where it was.
    pub fn cancel(&mut self) -> Option<PointerAction<T>> {
        let (target, last, click_count) = self.active.take()?;
        Some(PointerAction::Up {
            target,
            point: last,
            click_count,
        })
    }
}

/// Touch gesture synthesized from a user mouse press + drag + release in the Viewer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ViewerGesture {
    Tap {
        x: f64,
        y: f64,
    },
    LongPress {
        x: f64,
        y: f64,
        duration_ms: u64,
    },
    Swipe {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        duration_ms: u64,
    },
}

/// Classify a Viewer pointer press..release in phone screenshot pixels.
pub fn classify_gesture(
    start: (f64, f64),
    end: (f64, f64),
    elapsed_ms: u64,
    screen_size: (u32, u32),
) -> ViewerGesture {
    let dx = end.0 - start.0;
    let dy = end.1 - start.1;
    let dist = (dx * dx + dy * dy).sqrt();
    let min_dim = screen_size.0.min(screen_size.1).max(320) as f64;
    let threshold = (min_dim * 0.025).clamp(12.0, 36.0);
    if dist < threshold {
        if elapsed_ms >= 450 {
            ViewerGesture::LongPress {
                x: start.0,
                y: start.1,
                duration_ms: elapsed_ms.clamp(450, 3000),
            }
        } else {
            ViewerGesture::Tap {
                x: start.0,
                y: start.1,
            }
        }
    } else {
        ViewerGesture::Swipe {
            x1: start.0,
            y1: start.1,
            x2: end.0,
            y2: end.1,
            duration_ms: elapsed_ms.clamp(80, 2000),
        }
    }
}

/// Clamp a Viewer drag swipe duration for physical/remote iOS WDA so releasing
/// a mouse drag executes snappily after pointer release.
pub fn viewer_wda_swipe_duration_ms(held_ms: u32) -> u32 {
    held_ms.clamp(60, 150)
}

/// Translate a high-level scroll intent (`direction`, `amount` 1..=10) into a
/// crisp touch flick `((x1, y1), (x2, y2), duration_ms)` in screenshot pixels
/// (`80..=160 ms` so native iOS/Android scroll physics handles deceleration).
///
/// Scrolling *down* reveals lower content, so the finger moves *up* (`y2 < y1`).
pub fn scroll_to_swipe(
    origin: Option<(f64, f64)>,
    direction: ScrollDirection,
    amount: u32,
    screen_size: (u32, u32),
) -> ((f64, f64), (f64, f64), u64) {
    let w = screen_size.0.max(1) as f64;
    let h = screen_size.1.max(1) as f64;
    let (cx, cy) = origin.unwrap_or((w * 0.5, h * 0.5));
    let clamped = amount.clamp(1, 10);
    let factor = (clamped as f64) / 5.0; // 0.2 .. 2.0
    let span_y = (h * 0.25 * factor).clamp(h * 0.10, h * 0.72);
    let span_x = (w * 0.28 * factor).clamp(w * 0.12, w * 0.76);
    let mx = (w * 0.05).max(8.0);
    let my = (h * 0.08).max(16.0);
    let clamp_x = |x: f64| x.clamp(mx, (w - mx).max(mx));
    let clamp_y = |y: f64| y.clamp(my, (h - my).max(my));

    let ((x1, y1), (x2, y2)) = match direction {
        ScrollDirection::Down => (
            (clamp_x(cx), clamp_y(cy + span_y * 0.5)),
            (clamp_x(cx), clamp_y(cy - span_y * 0.5)),
        ),
        ScrollDirection::Up => (
            (clamp_x(cx), clamp_y(cy - span_y * 0.5)),
            (clamp_x(cx), clamp_y(cy + span_y * 0.5)),
        ),
        ScrollDirection::Right => (
            (clamp_x(cx + span_x * 0.5), clamp_y(cy)),
            (clamp_x(cx - span_x * 0.5), clamp_y(cy)),
        ),
        ScrollDirection::Left => (
            (clamp_x(cx - span_x * 0.5), clamp_y(cy)),
            (clamp_x(cx + span_x * 0.5), clamp_y(cy)),
        ),
    };
    let duration = (80 + ((clamped - 1) as u64) * 9).clamp(80, 160);
    ((x1.round(), y1.round()), (x2.round(), y2.round()), duration)
}

/// Compute the WebDriverAgent pixel-to-point scale factor (`px / pt`).
///
/// Prefers WDA's explicit `/wda/screen` `scale` when valid (`1.0..=4.0`).
/// Otherwise derives an orientation-invariant ratio from the long edges of the
/// screenshot and `/window/size` so landscape screenshots paired with portrait
/// `/window/size` reports (mobile-mcp #554) or Dynamic Island height deltas
/// (midscene #2683) do not corrupt touch coordinates.
pub fn wda_point_scale(
    pixel_size: (u32, u32),
    logical_size: Option<(f64, f64)>,
    reported_scale: Option<f64>,
) -> f64 {
    if let Some(scale) = reported_scale
        && scale.is_finite()
        && (1.0..=4.0).contains(&scale)
    {
        return scale;
    }
    if let Some((lw, lh)) = logical_size
        && lw.is_finite()
        && lh.is_finite()
        && lw > 0.0
        && lh > 0.0
        && pixel_size.0 > 0
        && pixel_size.1 > 0
    {
        let long_px = pixel_size.0.max(pixel_size.1) as f64;
        let long_pt = lw.max(lh);
        let raw = (long_px / long_pt).clamp(1.0, 4.0);
        let rounded = raw.round();
        if (raw - rounded).abs() <= 0.05 && (1.0..=4.0).contains(&rounded) {
            return rounded;
        }
        return raw;
    }
    3.0
}

/// [`PhoneInfo::logical_size`] of a phone that has not reported its size
/// yet: an iPhone 15 Pro's portrait screen.
pub const UNKNOWN_SCREEN: (f64, f64) = (1179., 2556.);

/// The part of a decoded `frame` that shows the phone's screen, anchored
/// at the frame's top-left corner.
///
/// An iPhone's CoreDevice stream codes whole blocks and says nothing of
/// the padding: a 1290 x 2796 screen arrives as 1296 x 2816 with black
/// columns at the right and rows at the bottom. When the frame is at most
/// [`MAX_FRAME_PADDING`] larger than `screen` (in the frame's orientation)
/// on each side, the screen's size is the visible part. Any other frame,
/// such as a stream scaled down, shows as a whole.
pub fn visible_frame(frame: (u32, u32), screen: (u32, u32)) -> (u32, u32) {
    let (fw, fh) = frame;
    let (mut sw, mut sh) = screen;
    if (sw > sh) != (fw > fh) {
        std::mem::swap(&mut sw, &mut sh);
    }
    let pad = |f: u32, s: u32| s > 0 && s <= f && f - s < MAX_FRAME_PADDING;
    if pad(fw, sw) && pad(fh, sh) {
        (sw, sh)
    } else {
        frame
    }
}

/// The most padding [`visible_frame`] cuts from either side: an encoder
/// rounds up to its 64-pixel coding block at most.
pub const MAX_FRAME_PADDING: u32 = 64;

/// Escape ASCII text for `adb shell input text`.
///
/// Returns `None` for non-ASCII text, control/newline characters, or strings
/// containing `%` (Android's `input text` expands `%s` after shell unescaping,
/// mangling literal `%` characters; callers fall back to IME/clipboard paste).
pub fn adb_escape_ascii(text: &str) -> Option<String> {
    if !text.is_ascii() {
        return None;
    }
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            ' ' => out.push_str("%s"),
            '%' => return None,
            '\\' | '"' | '\'' | '$' | '`' | '&' | ';' | '(' | ')' | '<' | '>' | '|' | '*' | '?'
            | '~' | '#' | '{' | '}' | '[' | ']' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' | '\r' | '\t' => return None,
            c if c.is_ascii_control() => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

/// Split ASCII text into bounded escaped bursts for `adb shell input text` so
/// long strings do not drop characters in Android's input queue (midscene #2056).
pub fn adb_ascii_chunks(text: &str, max_chars: usize) -> Option<Vec<String>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    if !text.is_ascii() {
        return None;
    }
    let step = max_chars.max(1);
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let end = (start + step).min(text.len());
        chunks.push(adb_escape_ascii(&text[start..end])?);
        start = end;
    }
    Some(chunks)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SimulatorTitleMatch {
    /// Window title includes a dash-separated OS suffix matching `os_version`.
    ExactOs,
    /// Bare device name (no OS suffix), or any dash suffix when `os_version`
    /// is unspecified.
    BareOrUnspecified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuntimeFamily {
    Ios,
    WatchOs,
    TvOs,
    VisionOs,
    MacOs,
    Other,
}

fn normalize_simulator_name(device_name: &str) -> &str {
    device_name
        .strip_suffix(" (Simulator)")
        .unwrap_or(device_name)
        .trim()
}

fn is_os_word(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "ios" | "ipados" | "watchos" | "tvos" | "visionos" | "xros" | "macos"
    )
}

fn is_prerelease_word(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "beta" | "rc" | "alpha" | "preview" | "seed" | "build"
    ) || matches!(word, "测试版" | "测试" | "预览版" | "预览")
}

/// Returns `(normalized_parts, specificity_tier)` where:
/// - tier 4: dotted version (`"18.2"`, `"iOS18.2"`, `"18.2.1"`)
/// - tier 3: known OS-labeled major version (`"iOS18"`, `"iPadOS18"`, or `"18"` after `"iOS"`)
/// - tier 2: non-prerelease compact localized major version (`"系统18"`) or standalone major integer
/// - tier 1: prerelease-qualified integer (`"Beta 2"`, `"测试版2"`, `"RC 1"`)
fn parse_version_token(raw: &str, prev: Option<&str>) -> Option<(Vec<u32>, u8)> {
    if raw.is_empty() {
        return None;
    }
    let bytes = raw.as_bytes();
    // Case 1: token starts with digits (e.g. "18.2", "18.2.1", "18", "18.2b1",
    // rejecting build IDs like "22C150" where digits without '.' hit a letter).
    if bytes[0].is_ascii_digit() {
        let mut i = 0;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
            i += 1;
        }
        let head = raw[..i].trim_end_matches('.');
        let dotted = head.contains('.');
        if !dotted && i < bytes.len() {
            return None;
        }
        let parts: Option<Vec<u32>> = head.split('.').map(|p| p.parse::<u32>().ok()).collect();
        let mut parts = parts?;
        if parts.is_empty() {
            return None;
        }
        while parts.len() > 1 && parts.last() == Some(&0) {
            parts.pop();
        }
        let tier = if dotted {
            4
        } else if prev.is_some_and(is_os_word) {
            3
        } else if prev.is_some_and(is_prerelease_word) {
            1
        } else {
            2
        };
        return Some((parts, tier));
    }
    // Case 2: non-digit prefix directly glued to a version (e.g. "iOS18.2",
    // "系统18.2", or compact major-only "iOS18" / "iPadOS18" / "系统18"). Never
    // match a bare integer glued to an arbitrary ASCII identifier like "C150"
    // or "Beta2".
    let digit_start = raw.find(|c: char| c.is_ascii_digit())?;
    let prefix = &raw[..digit_start];
    let tail = &raw[digit_start..];
    let tb = tail.as_bytes();
    let mut i = 0;
    while i < tb.len() && (tb[i].is_ascii_digit() || tb[i] == b'.') {
        i += 1;
    }
    let head = tail[..i].trim_end_matches('.');
    let dotted = head.contains('.');
    let mut known_os_prefix = false;
    let mut prerelease_prefix = false;
    if !dotted {
        if i < tb.len() {
            return None;
        }
        known_os_prefix = is_os_word(prefix);
        prerelease_prefix = is_prerelease_word(prefix);
        if !known_os_prefix && prefix.is_ascii() {
            return None;
        }
    }
    let parts: Option<Vec<u32>> = head.split('.').map(|p| p.parse::<u32>().ok()).collect();
    let mut parts = parts?;
    if parts.is_empty() {
        return None;
    }
    while parts.len() > 1 && parts.last() == Some(&0) {
        parts.pop();
    }
    let tier = if dotted {
        4
    } else if known_os_prefix {
        3
    } else if prerelease_prefix {
        1
    } else {
        2
    };
    Some((parts, tier))
}

fn parse_simulator_runtime(text: &str) -> Option<(RuntimeFamily, Vec<u32>)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let family = if lower.contains("watchos") {
        RuntimeFamily::WatchOs
    } else if lower.contains("tvos") {
        RuntimeFamily::TvOs
    } else if lower.contains("visionos") || lower.contains("xros") {
        RuntimeFamily::VisionOs
    } else if lower.contains("macos") {
        RuntimeFamily::MacOs
    } else if lower.contains("ipados") || lower.contains("ios") {
        RuntimeFamily::Ios
    } else {
        RuntimeFamily::Other
    };

    // Split on whitespace and wrapper punctuation so build/prerelease tokens
    // like "(22C150)", "Beta 2", or "测试版2" never override the OS version.
    let mut best: Option<(Vec<u32>, u8)> = None;
    let mut prev: Option<&str> = None;
    for tok in trimmed
        .split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | ',' | ';' | ':'))
        .filter(|t| !t.is_empty())
    {
        if let Some((parts, tier)) = parse_version_token(tok, prev) {
            if tier == 4 {
                return Some((family, parts));
            }
            if best.as_ref().is_none_or(|(_, prev_tier)| tier > *prev_tier) {
                best = Some((parts, tier));
            }
        }
        prev = Some(tok);
    }
    best.map(|(parts, _)| (family, parts))
}

/// Whether a Simulator.app runtime suffix (e.g. `"iOS 18.2"`, `"iPadOS 18.2"`,
/// `"iOS 18.2 (22C150)"`, or a localized label containing `"18.2"`) matches
/// `expected`. Treats `iOS` and `iPadOS` as the same CoreSimulator family and
/// rejects mismatched versions or incompatible Apple OS families (`watchOS`,
/// `tvOS`, `visionOS`, `macOS`).
pub fn simulator_runtime_matches(suffix: &str, expected: &str) -> bool {
    let suffix = suffix.trim();
    let expected = expected.trim();
    if suffix.is_empty() || expected.is_empty() {
        return false;
    }
    match (
        parse_simulator_runtime(suffix),
        parse_simulator_runtime(expected),
    ) {
        (Some((s_fam, s_ver)), Some((e_fam, e_ver))) => {
            let family_ok =
                s_fam == e_fam || s_fam == RuntimeFamily::Other || e_fam == RuntimeFamily::Other;
            family_ok && s_ver == e_ver
        }
        (_, None) => suffix.eq_ignore_ascii_case(expected),
        (None, Some(_)) => false,
    }
}

fn classify_simulator_title(
    title: &str,
    device_name: &str,
    os_version: Option<&str>,
) -> Option<SimulatorTitleMatch> {
    let name = normalize_simulator_name(device_name);
    if name.is_empty() {
        return None;
    }
    let title = title.trim();
    let rest = title.strip_prefix(name)?;
    if rest.is_empty() {
        return Some(SimulatorTitleMatch::BareOrUnspecified);
    }
    let trimmed = rest.trim_start();
    let after_dash = trimmed
        .strip_prefix('–')
        .or_else(|| trimmed.strip_prefix('—'))
        .or_else(|| trimmed.strip_prefix('-'))?;
    let suffix = after_dash.trim();
    match os_version.map(str::trim).filter(|s| !s.is_empty()) {
        Some(expected) => {
            simulator_runtime_matches(suffix, expected).then_some(SimulatorTitleMatch::ExactOs)
        }
        None => Some(SimulatorTitleMatch::BareOrUnspecified),
    }
}

/// A booted simulator record from `simctl list devices booted -j`, used to
/// detect same-name booted peers before accepting an unsuffixed window title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootedSimulator {
    pub udid: String,
    pub name: String,
    pub os_version: Option<String>,
}

/// Outcome of resolving a `Simulator.app` window for a booted simulator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimulatorWindowLookup<'a, T> {
    Unique(&'a T),
    NotFound,
    Ambiguous(usize),
}

/// Whether a `Simulator.app` window titled `title` shows the simulator named
/// `device_name` (as `simctl` names it, with or without " (Simulator)") and,
/// when `os_version` is given and the title includes a dash-separated OS
/// suffix, that suffix matches `os_version` (including `iOS`/`iPadOS` and
/// localized runtime labels carrying the same version).
///
/// Recent Xcode titles the window with the device name alone ("iPhone 16");
/// older releases or same-name pairs append the OS ("iPhone 16 – iOS 18.2").
/// A longer name that merely starts with it ("iPhone 16 Pro") is another
/// device.
pub fn simulator_title_matches_os(
    title: &str,
    device_name: &str,
    os_version: Option<&str>,
) -> bool {
    classify_simulator_title(title, device_name, os_version).is_some()
}

/// Whether a `Simulator.app` window titled `title` shows the simulator named
/// `device_name` without constraining the OS suffix.
pub fn simulator_title_matches(title: &str, device_name: &str) -> bool {
    simulator_title_matches_os(title, device_name, None)
}

/// Pick the unique `Simulator.app` window matching `device_name` and optional
/// `os_version` for a specific booted simulator `udid`, checking `booted` peers
/// so a bare window title ("iPhone 16") never routes to a different booted
/// same-name simulator (even if one has no open window), and duplicate booted
/// same-name + same-runtime simulators are refused as `Ambiguous`.
pub fn lookup_simulator_window_for_device<'a, T>(
    windows: &'a [(&str, T)],
    udid: &str,
    device_name: &str,
    os_version: Option<&str>,
    booted: &[BootedSimulator],
) -> SimulatorWindowLookup<'a, T> {
    let (effective_name, effective_os) = if !udid.is_empty() {
        let Some(live) = booted.iter().find(|peer| peer.udid == udid) else {
            return SimulatorWindowLookup::NotFound;
        };
        (live.name.as_str(), live.os_version.as_deref())
    } else {
        (device_name, os_version)
    };
    let target_name = normalize_simulator_name(effective_name);
    if target_name.is_empty() {
        return SimulatorWindowLookup::NotFound;
    }

    let mut same_name_peers = 0usize;
    let mut same_runtime_peers = 0usize;
    for peer in booted {
        if !udid.is_empty() && peer.udid == udid {
            continue;
        }
        if normalize_simulator_name(&peer.name) != target_name {
            continue;
        }
        same_name_peers += 1;
        let runtime_overlaps = match (
            effective_os.map(str::trim).filter(|s| !s.is_empty()),
            peer.os_version
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            (Some(a), Some(b)) => simulator_runtime_matches(a, b),
            _ => true,
        };
        if runtime_overlaps {
            same_runtime_peers += 1;
        }
    }

    let mut exact = Vec::new();
    let mut bare = Vec::new();
    for (title, item) in windows {
        match classify_simulator_title(title, effective_name, effective_os) {
            Some(SimulatorTitleMatch::ExactOs) => exact.push(item),
            Some(SimulatorTitleMatch::BareOrUnspecified) => bare.push(item),
            None => {}
        }
    }

    if !exact.is_empty() {
        return match exact.as_slice() {
            [only] if same_runtime_peers == 0 => SimulatorWindowLookup::Unique(only),
            [_] => SimulatorWindowLookup::Ambiguous(same_runtime_peers + 1),
            many => SimulatorWindowLookup::Ambiguous(many.len()),
        };
    }

    match bare.as_slice() {
        [only] if same_name_peers == 0 => SimulatorWindowLookup::Unique(only),
        [_] => SimulatorWindowLookup::Ambiguous(same_name_peers + 1),
        [] => SimulatorWindowLookup::NotFound,
        many => SimulatorWindowLookup::Ambiguous(many.len()),
    }
}

/// Pick the unique `Simulator.app` window matching `device_name` and optional
/// `os_version`, preferring explicit OS-suffix matches over bare-name matches.
/// Returns `Ambiguous(count)` when more than one window matches at the chosen
/// specificity level so input and streaming never route to the wrong simulator.
pub fn lookup_simulator_window<'a, T>(
    windows: &'a [(&str, T)],
    device_name: &str,
    os_version: Option<&str>,
) -> SimulatorWindowLookup<'a, T> {
    lookup_simulator_window_for_device(windows, "", device_name, os_version, &[])
}

/// Convenience wrapper around [`lookup_simulator_window`] returning `Some`
/// only when a single unambiguous `Simulator.app` window matches.
pub fn select_simulator_window<'a, T>(
    windows: &'a [(&str, T)],
    device_name: &str,
    os_version: Option<&str>,
) -> Option<&'a T> {
    match lookup_simulator_window(windows, device_name, os_version) {
        SimulatorWindowLookup::Unique(item) => Some(item),
        SimulatorWindowLookup::NotFound | SimulatorWindowLookup::Ambiguous(_) => None,
    }
}

/// Quote one argument for the POSIX `sh` that `adb shell` runs on the phone.
///
/// `adb shell` joins its arguments with spaces and hands the line to `sh`, so
/// every agent-supplied argument must be single-quoted. Returns `None` for NUL
/// or other control characters, which have no business in a package name or
/// URL and could end the command early.
pub fn sh_single_quote(arg: &str) -> Option<String> {
    if arg.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(format!("'{}'", arg.replace('\'', "'\\''")))
}

/// What `launch_app` starts on an Android phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AndroidLaunch {
    /// `package/activity`, started with `am start -n`.
    Component(String),
    /// A package name, started through its launcher intent with `monkey -p`.
    Package(String),
}

fn is_android_package(s: &str) -> bool {
    !s.is_empty()
        && s.split('.').all(|part| {
            part.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

fn is_android_class(s: &str) -> bool {
    let s = s.strip_prefix('.').unwrap_or(s);
    !s.is_empty()
        && s.split('.').all(|part| {
            part.chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        })
}

/// Where an `adb` binary came from. System/user `adb` takes precedence over
/// the app's bundled copy so Agent Screen shares the user's running port-5037
/// daemon (Android Studio / Homebrew) without killing it on a version mismatch,
/// while users without `adb` installed use the bundled copy seamlessly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdbSource {
    Env,
    System,
    Bundled,
    DevTarget,
}

impl AdbSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::System => "system",
            Self::Bundled => "bundled",
            Self::DevTarget => "dev_target",
        }
    }
}

/// Whether `exe_path` points to a binary inside a macOS `.app` bundle
/// (`.../Contents/MacOS/<exe>`), where a bundled sibling `adb` / resource
/// helper is expected to exist.
pub fn is_app_bundle_exe_path(exe_path: &str) -> bool {
    let lower = exe_path.to_ascii_lowercase();
    lower.contains(".app/contents/macos/")
}

/// Build an actionable warning when an explicit `ADB` override or a macOS
/// `.app` bundle's bundled `adb` is missing or unusable, naming the fallback
/// candidate that was selected (if any). Returns `None` when resolution is
/// healthy (including bare `cargo run` / `cargo test` outside an `.app`).
pub fn adb_resolution_warning(
    env_error: Option<(&str, &str)>,
    bundled_error: Option<(&str, &str)>,
    selected: Option<(AdbSource, &str)>,
) -> Option<String> {
    let mut parts = Vec::new();
    if let Some((path, reason)) = env_error {
        parts.push(format!("ADB override {path:?} is unusable ({reason})"));
    }
    if let Some((path, reason)) = bundled_error {
        parts.push(format!("bundled adb at {path:?} is unusable ({reason})"));
    }
    if parts.is_empty() {
        return None;
    }
    let fallback = match selected {
        Some((src, path)) => format!("falling back to {} adb at {path:?}", src.as_str()),
        None => "no working adb binary found".to_string(),
    };
    Some(format!("adb: {}; {fallback}", parts.join("; ")))
}

/// Extract an ADB port-5037 server version conflict line from `adb` stdout/stderr
/// (for example `adb server version (40) doesn't match this client (41); killing...`).
pub fn adb_server_version_mismatch_line(stdout: &str, stderr: &str) -> Option<String> {
    for stream in [stderr, stdout] {
        for line in stream.lines() {
            let trimmed = line.trim();
            let lower = trimmed.to_ascii_lowercase();
            if lower.contains("adb server version") && lower.contains("doesn't match") {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Whether an `adb` error indicates a transport, daemon, or device-availability
/// failure where retrying an alternate on-device command (such as raw
/// `screencap` or temp-file `uiautomator dump`) would only double latency and
/// mask the root cause.
pub fn is_adb_transport_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("timed out")
        || lower.contains("adb not found")
        || lower.contains("failed to start adb")
        || lower.contains("device offline")
        || lower.contains("device unauthorized")
        || lower.contains("device still authorizing")
        || lower.contains("not found") && lower.contains("device")
        || lower.contains("no devices/emulators found")
        || lower.contains("insufficient permissions")
        || lower.contains("cannot connect to daemon")
        || lower.contains("failed to check server version")
        || lower.contains("closed") && lower.contains("protocol fault")
}

/// Whether an `adb disconnect` error merely means the wireless target was
/// already disconnected.
pub fn is_adb_not_connected_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("no such device")
}

/// Pick the best existing `adb` candidate in priority order: explicit `ADB`
/// env override, existing system/SDK install, bundled binary inside
/// `Agent Screen.app`, then dev `target/` fallback.
pub fn select_adb_candidate<T>(candidates: &[(AdbSource, Option<T>)]) -> Option<(AdbSource, &T)> {
    for priority in [
        AdbSource::Env,
        AdbSource::System,
        AdbSource::Bundled,
        AdbSource::DevTarget,
    ] {
        if let Some((_, Some(val))) = candidates
            .iter()
            .find(|(src, opt)| *src == priority && opt.is_some())
        {
            return Some((priority, val));
        }
    }
    None
}

/// Structured Android setup blocker parsed from a device's `status_note` so
/// the Viewer can show state-specific guidance and one-click recovery actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AndroidSetupKind {
    Unauthorized,
    Offline,
    Other,
}

pub fn classify_android_setup(status_note: Option<&str>) -> AndroidSetupKind {
    let Some(note) = status_note else {
        return AndroidSetupKind::Other;
    };
    let lower = note.to_ascii_lowercase();
    if lower.contains("usb debugging") || lower.contains("unauthorized") {
        AndroidSetupKind::Unauthorized
    } else if lower.contains("offline") {
        AndroidSetupKind::Offline
    } else {
        AndroidSetupKind::Other
    }
}

/// Validate an Android `launch_app` target: a package name (`com.example.app`)
/// or a component (`com.example.app/.MainActivity`). Anything else is refused
/// before it reaches the phone's shell.
pub fn android_launch_target(app: &str) -> Result<AndroidLaunch, String> {
    let app = app.trim();
    match app.split_once('/') {
        Some((pkg, class)) if is_android_package(pkg) && is_android_class(class) => {
            Ok(AndroidLaunch::Component(app.to_string()))
        }
        None if is_android_package(app) => Ok(AndroidLaunch::Package(app.to_string())),
        _ => Err(format!(
            "invalid Android app {app:?}: use a package name (com.example.app) or a component (com.example.app/.MainActivity)"
        )),
    }
}

/// One `iproxy <port>:<device_port> -u <udid>` tunnel an instance started,
/// as its ledger lists it so the next launch can stop it if the run ended
/// without its quit path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelRecord {
    pub pid: i32,
    pub port: u16,
    pub device_port: u16,
    pub udid: String,
}

impl TunnelRecord {
    /// The record's ledger line: `<pid> <port> <device_port> <udid>`.
    pub fn line(&self) -> String {
        format!(
            "{} {} {} {}",
            self.pid, self.port, self.device_port, self.udid
        )
    }

    fn parse(line: &str) -> Option<Self> {
        let mut fields = line.split_whitespace();
        let record = Self {
            pid: fields.next()?.parse().ok()?,
            port: fields.next()?.parse().ok()?,
            device_port: fields.next()?.parse().ok()?,
            udid: fields.next()?.to_string(),
        };
        fields.next().is_none().then_some(record)
    }
}

/// The records in a tunnel ledger. Lines in any other form (an older
/// pid-only ledger) are skipped: a bare pid is not enough to stop a process.
pub fn parse_tunnel_ledger(text: &str) -> Vec<TunnelRecord> {
    text.lines().filter_map(TunnelRecord::parse).collect()
}

/// Whether `ps -o ppid=,args= -p <pid>` output shows the tunnel `record`
/// lists, orphaned: parent pid 1, an executable named exactly `iproxy`,
/// and the arguments the instance started it with. Anything else (another
/// program, someone's own `iproxy` on a reused pid, a live parent) stays.
pub fn is_leftover_tunnel(record: &TunnelRecord, ps_out: &str) -> bool {
    if record.pid <= 1 || record.udid.is_empty() {
        return false;
    }
    let out = ps_out.trim();
    if out.lines().count() != 1 {
        return false;
    }
    let Some((ppid, args)) = out.split_once(char::is_whitespace) else {
        return false;
    };
    if ppid != "1" {
        return false;
    }
    let tail = format!(" {}:{} -u {}", record.port, record.device_port, record.udid);
    let Some(exe) = args.trim().strip_suffix(&tail) else {
        return false;
    };
    exe == "iproxy" || exe.ends_with("/iproxy")
}

/// Whether `udid` may use an anonymous shared localhost WDA port (8100, 9100
/// or a single-device env override) without a per-UDID tunnel: only when
/// `connected_udids` contains that exact single USB iOS device. Zero devices,
/// multiple devices, or a departing UDID not in `connected_udids` must not
/// use a shared port.
pub fn allow_shared_wda_port(
    connected_udids: &std::collections::BTreeSet<String>,
    udid: &str,
) -> bool {
    connected_udids.len() == 1 && connected_udids.contains(udid)
}

/// Client timeout for one `/wda/keys` POST: 10 s plus 1 s per 10 characters,
/// capped at 120 s, so long text isn't retried while WDA is still typing.
pub fn wda_type_timeout(char_count: usize) -> std::time::Duration {
    let secs = (10 + char_count / 10).min(120);
    std::time::Duration::from_secs(secs as u64)
}

/// Longest side of an iPhone USB MJPEG frame for Peek and the cards.
pub const MJPEG_PEEK_DIM: u32 = 420;
/// Longest side of an iPhone USB MJPEG frame for the Viewer (covers 50% scaled
/// iPhone 16 Pro Max `660x1434` at 1:1 with zero extra rescale).
pub const MJPEG_VIEWER_DIM: u32 = 1440;

pub fn mjpeg_max_dim(is_viewer: bool) -> u32 {
    if is_viewer {
        MJPEG_VIEWER_DIM
    } else {
        MJPEG_PEEK_DIM
    }
}

/// What the stream supervisor does with an iPhone USB MJPEG transport.
///
/// Peek <-> Viewer size changes update `max_dim` atomically in place without
/// tearing down or reconnecting the MJPEG socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MjpegAction {
    /// Leave the transport (or the polling fallback) as it is.
    Keep,
    /// No transport: start one at `max_dim`.
    Start { max_dim: u32 },
    /// The MJPEG worker exited: drop the transport and back off before the
    /// next start, so a dead port 9100 isn't hammered.
    CleanupAndBackoff,
}

/// Decide the MJPEG transport's next step. `running_dim` is the current decode
/// cap of the installed transport (if any), `thread_ended` whether its worker
/// has exited, and `backoff_elapsed` whether the last failure is old enough to
/// retry.
pub fn mjpeg_action(
    running_dim: Option<u32>,
    thread_ended: bool,
    desired_dim: u32,
    backoff_elapsed: bool,
) -> MjpegAction {
    match running_dim {
        Some(_) if thread_ended => MjpegAction::CleanupAndBackoff,
        Some(_) => MjpegAction::Keep,
        None if backoff_elapsed => MjpegAction::Start {
            max_dim: desired_dim,
        },
        None => MjpegAction::Keep,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_phone_of_unknown_size_lays_out_as_a_portrait_phone() {
        let mut info = PhoneInfo {
            id: ios_usb_id("u"),
            platform: PhonePlatform::IosUsb,
            route: PhoneRoute::IosCoreDevice,
            name: "iPhone".into(),
            serial: "u".into(),
            os_version: None,
            screen_size: (0, 0),
            available: false,
            status_note: None,
            is_physical: true,
        };
        assert_eq!(info.logical_size(), UNKNOWN_SCREEN);
        info.screen_size = (1290, 0);
        assert_eq!(info.logical_size(), UNKNOWN_SCREEN);
        info.screen_size = (1290, 2796);
        assert_eq!(info.logical_size(), (1290., 2796.));
    }

    #[test]
    fn visible_frame_cuts_an_iphones_block_padding() {
        // Measured on an iPhone 15 Pro Max over CoreDevice.
        assert_eq!(visible_frame((1296, 2816), (1290, 2796)), (1290, 2796));
        // Rotated: the frame turns, the lockdown size does not.
        assert_eq!(visible_frame((2816, 1296), (1290, 2796)), (2796, 1290));
        // Exact streams and scaled-down streams show whole.
        assert_eq!(visible_frame((1080, 2400), (1080, 2400)), (1080, 2400));
        assert_eq!(visible_frame((720, 1600), (1080, 2400)), (720, 1600));
        // Too far off to be padding, or no size known.
        assert_eq!(visible_frame((1296, 2900), (1290, 2796)), (1296, 2900));
        assert_eq!(visible_frame((1296, 2816), (0, 0)), (1296, 2816));
    }

    #[test]
    fn shared_wda_port_only_for_sole_connected_udid() {
        use std::collections::BTreeSet;
        let none: BTreeSet<String> = BTreeSet::new();
        let one: BTreeSet<String> = ["A".to_string()].into_iter().collect();
        let two: BTreeSet<String> = ["A".to_string(), "B".to_string()].into_iter().collect();

        assert!(!allow_shared_wda_port(&none, "A"));
        assert!(allow_shared_wda_port(&one, "A"));
        assert!(!allow_shared_wda_port(&one, "B"));
        assert!(!allow_shared_wda_port(&two, "A"));
        assert!(!allow_shared_wda_port(&two, "B"));
    }

    #[test]
    fn wda_type_timeout_scales_with_text_and_caps() {
        use std::time::Duration;
        assert_eq!(wda_type_timeout(0), Duration::from_secs(10));
        assert_eq!(wda_type_timeout(50), Duration::from_secs(15));
        assert_eq!(wda_type_timeout(600), Duration::from_secs(70));
        assert_eq!(wda_type_timeout(5000), Duration::from_secs(120));
        assert!(wda_type_timeout(200) > wda_type_timeout(100));
    }

    fn up_at(t: &'static str, p: (f64, f64), c: i64) -> PointerAction<&'static str> {
        PointerAction::Up {
            target: t,
            point: p,
            click_count: c,
        }
    }

    #[test]
    fn pointer_down_move_up_inside() {
        let mut p = ViewerPointer::default();
        assert_eq!(
            p.down("a", (1.0, 2.0), 1),
            vec![PointerAction::Down {
                target: "a",
                point: (1.0, 2.0),
                click_count: 1
            }]
        );
        assert_eq!(
            p.move_to(true, Some((3.0, 4.0))),
            Some(PointerAction::Drag {
                target: "a",
                point: (3.0, 4.0)
            })
        );
        assert_eq!(p.up(Some((5.0, 6.0)), 1), Some(up_at("a", (5.0, 6.0), 1)));
        assert!(!p.is_active());
    }

    #[test]
    fn pointer_up_out_uses_clamped_point_or_last() {
        let mut p = ViewerPointer::default();
        p.down("a", (1.0, 1.0), 1);
        p.move_to(true, Some((9.0, 9.0)));
        assert_eq!(
            p.up(Some((10.0, 10.0)), 1),
            Some(up_at("a", (10.0, 10.0), 1))
        );
        p.down("a", (1.0, 1.0), 2);
        p.move_to(true, Some((9.0, 8.0)));
        assert_eq!(p.up(None, 2), Some(up_at("a", (9.0, 8.0), 2)));
    }

    #[test]
    fn missed_release_is_caught_by_move_once() {
        let mut p = ViewerPointer::default();
        p.down("a", (1.0, 1.0), 1);
        p.move_to(true, Some((2.0, 2.0)));
        assert_eq!(p.move_to(false, None), Some(up_at("a", (2.0, 2.0), 1)));
        assert_eq!(p.move_to(false, Some((3.0, 3.0))), None);
        assert_eq!(p.up(None, 1), None);
    }

    #[test]
    fn move_without_button_lifts_at_given_point() {
        let mut p = ViewerPointer::default();
        p.down("a", (1.0, 1.0), 1);
        assert_eq!(
            p.move_to(false, Some((7.0, 7.0))),
            Some(up_at("a", (7.0, 7.0), 1))
        );
    }

    #[test]
    fn no_duplicate_up_after_up_out() {
        let mut p = ViewerPointer::default();
        p.down("a", (1.0, 1.0), 1);
        assert!(p.up(Some((2.0, 2.0)), 1).is_some());
        assert_eq!(p.move_to(false, Some((3.0, 3.0))), None);
        assert_eq!(p.cancel(), None);
    }

    #[test]
    fn idle_pointer_ignores_everything() {
        let mut p: ViewerPointer<&str> = ViewerPointer::default();
        assert_eq!(p.move_to(true, Some((1.0, 1.0))), None);
        assert_eq!(p.up(Some((1.0, 1.0)), 1), None);
        assert_eq!(p.cancel(), None);
    }

    #[test]
    fn cancel_lifts_on_the_original_phone() {
        let mut p = ViewerPointer::default();
        p.down("a", (1.0, 1.0), 1);
        p.move_to(true, Some((4.0, 5.0)));
        assert_eq!(p.target(), Some(&"a"));
        assert_eq!(p.cancel(), Some(up_at("a", (4.0, 5.0), 1)));
        assert_eq!(p.target(), None);
    }

    #[test]
    fn down_while_held_lifts_the_old_touch_first() {
        let mut p = ViewerPointer::default();
        p.down("a", (1.0, 1.0), 1);
        let out = p.down("b", (2.0, 2.0), 1);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], up_at("a", (1.0, 1.0), 1));
        assert_eq!(p.target(), Some(&"b"));
    }

    #[test]
    fn mjpeg_cold_start_uses_the_surface_size() {
        assert_eq!(mjpeg_max_dim(false), 420);
        assert_eq!(mjpeg_max_dim(true), 1440);
        assert_eq!(
            mjpeg_action(None, false, 420, true),
            MjpegAction::Start { max_dim: 420 }
        );
        assert_eq!(
            mjpeg_action(None, false, 1440, true),
            MjpegAction::Start { max_dim: 1440 }
        );
        assert_eq!(mjpeg_action(None, false, 420, false), MjpegAction::Keep);
    }

    #[test]
    fn mjpeg_keeps_connection_across_peek_and_viewer_size_changes() {
        // Peek <-> Viewer switches update AtomicU32 max_dim in place without reconnecting.
        assert_eq!(
            mjpeg_action(Some(420), false, 1440, false),
            MjpegAction::Keep
        );
        assert_eq!(
            mjpeg_action(Some(1440), false, 420, true),
            MjpegAction::Keep
        );
    }

    #[test]
    fn mjpeg_thread_exit_cleans_up_backs_off_then_restarts() {
        assert_eq!(
            mjpeg_action(Some(420), true, 420, true),
            MjpegAction::CleanupAndBackoff
        );
        assert_eq!(
            mjpeg_action(Some(420), true, 1440, true),
            MjpegAction::CleanupAndBackoff
        );
        assert_eq!(mjpeg_action(None, false, 420, false), MjpegAction::Keep);
        assert_eq!(
            mjpeg_action(None, false, 420, true),
            MjpegAction::Start { max_dim: 420 }
        );
    }

    #[test]
    fn mjpeg_healthy_transport_is_kept() {
        assert_eq!(mjpeg_action(Some(420), false, 420, true), MjpegAction::Keep);
        assert_eq!(
            mjpeg_action(Some(1440), false, 1440, false),
            MjpegAction::Keep
        );
    }

    #[test]
    fn viewer_wda_swipe_duration_clamps_to_responsive_bounds() {
        assert_eq!(viewer_wda_swipe_duration_ms(0), 60);
        assert_eq!(viewer_wda_swipe_duration_ms(45), 60);
        assert_eq!(viewer_wda_swipe_duration_ms(60), 60);
        assert_eq!(viewer_wda_swipe_duration_ms(110), 110);
        assert_eq!(viewer_wda_swipe_duration_ms(150), 150);
        assert_eq!(viewer_wda_swipe_duration_ms(1450), 150);

        let ((dx1, dy1), (dx2, dy2), d_min) =
            scroll_to_swipe(None, ScrollDirection::Down, 1, (1179, 2556));
        assert_eq!(dx1, dx2);
        assert!(dy2 < dy1, "scroll down moves finger up");
        assert_eq!(d_min, 80);

        let ((ux1, uy1), (ux2, uy2), d_max) =
            scroll_to_swipe(None, ScrollDirection::Up, 99, (1179, 2556));
        assert_eq!(ux1, ux2);
        assert!(uy2 > uy1, "scroll up moves finger down");
        assert_eq!(d_max, 160);

        let ((rx1, ry1), (rx2, ry2), d_right) =
            scroll_to_swipe(None, ScrollDirection::Right, 3, (1179, 2556));
        assert_eq!(ry1, ry2);
        assert!(rx2 < rx1, "scroll right moves finger left");
        assert!((80..=160).contains(&d_right), "got {d_right}ms");

        let ((lx1, ly1), (lx2, ly2), d_left) =
            scroll_to_swipe(None, ScrollDirection::Left, 3, (1179, 2556));
        assert_eq!(ly1, ly2);
        assert!(lx2 > lx1, "scroll left moves finger right");
        assert!((80..=160).contains(&d_left), "got {d_left}ms");
    }

    #[test]
    fn side_keys_are_only_those_the_phone_can_press() {
        use crate::phone_caps::{base_caps, side_keys};
        let keys = |r| {
            side_keys(base_caps(r).keys)
                .into_iter()
                .map(|(k, _)| k)
                .collect::<Vec<_>>()
        };
        assert!(keys(PhoneRoute::IphoneMirroring).is_empty());
        assert_eq!(
            keys(PhoneRoute::Adb),
            [
                PhoneKey::Mute,
                PhoneKey::VolumeUp,
                PhoneKey::VolumeDown,
                PhoneKey::Power
            ]
        );
        assert_eq!(
            keys(PhoneRoute::IosWda),
            [PhoneKey::VolumeUp, PhoneKey::VolumeDown, PhoneKey::Power]
        );
        assert_eq!(
            side_keys(base_caps(PhoneRoute::IosSimulator).keys),
            [(PhoneKey::Power, true)]
        );
    }

    fn record() -> TunnelRecord {
        TunnelRecord {
            pid: 4242,
            port: 8103,
            device_port: 8100,
            udid: "00008130-00125586187A8D3A".into(),
        }
    }

    #[test]
    fn tunnel_ledger_round_trips_and_skips_bare_pids() {
        let r = record();
        let text = format!("1234\n{}\ngarbage line here x y\n", r.line());
        assert_eq!(parse_tunnel_ledger(&text), vec![r]);
    }

    #[test]
    fn leftover_tunnel_needs_orphan_iproxy_with_our_arguments() {
        let r = record();
        let ours = "    1 /opt/homebrew/bin/iproxy 8103:8100 -u 00008130-00125586187A8D3A";
        assert!(is_leftover_tunnel(&r, ours));
        assert!(is_leftover_tunnel(
            &r,
            "1 /Users/me/My Tools/iproxy 8103:8100 -u 00008130-00125586187A8D3A\n"
        ));
        assert!(is_leftover_tunnel(
            &r,
            "1 iproxy 8103:8100 -u 00008130-00125586187A8D3A"
        ));
        // A live parent: some run still owns it.
        assert!(!is_leftover_tunnel(
            &r,
            "  812 /opt/homebrew/bin/iproxy 8103:8100 -u 00008130-00125586187A8D3A"
        ));
        // Names that merely end in "iproxy".
        for exe in ["/usr/local/bin/cliproxy", "apiproxy", "/opt/x/iproxyd"] {
            let out = format!("1 {exe} 8103:8100 -u 00008130-00125586187A8D3A");
            assert!(!is_leftover_tunnel(&r, &out), "{exe}");
        }
        // The user's own iproxy on a reused pid: other port, phone or extra args.
        for args in [
            "8108:8100 -u 00008130-00125586187A8D3A",
            "8103:9100 -u 00008130-00125586187A8D3A",
            "8103:8100 -u 00008030-AAAAAAAAAAAAAAAA",
            "8103:8100 -u 00008130-00125586187A8D3A --debug",
            "8103:8100 -u 00008130-00125586187A8D3A -n",
        ] {
            let out = format!("1 /opt/homebrew/bin/iproxy {args}");
            assert!(!is_leftover_tunnel(&r, &out), "{args}");
        }
        // No process, or ps output that is not one line.
        assert!(!is_leftover_tunnel(&r, ""));
        assert!(!is_leftover_tunnel(&r, &format!("{ours}\n{ours}")));
        // Never pid 0 or 1.
        for pid in [0, 1, -1] {
            let r = TunnelRecord { pid, ..record() };
            assert!(!is_leftover_tunnel(&r, ours), "{pid}");
        }
    }

    fn session(id: &str, name: &str, platform: PhonePlatform, available: bool) -> PhoneSession {
        PhoneSession::new(PhoneInfo {
            id: id.into(),
            platform,
            route: PhoneRoute::default_for(platform, id),
            name: name.into(),
            serial: id.into(),
            os_version: None,
            screen_size: (1080, 2400),
            available,
            status_note: None,
            is_physical: true,
        })
    }

    #[test]
    fn choose_finds_a_phone_by_id_platform_name_or_any() {
        let pixel = session("android:p", "Pixel 8", PhonePlatform::Android, true);
        let sim = session("ios-sim:s", "iPhone 16", PhonePlatform::IosSimulator, true);
        let off = session("android:o", "Old Galaxy", PhonePlatform::Android, false);
        let all = [&pixel, &sim, &off];
        let pick = |sel: &str| choose(&all, sel, |_| false).map(|p| p.info.id.clone());
        assert_eq!(pick("ios-sim:s").unwrap(), "ios-sim:s");
        assert_eq!(pick("ios_simulator").unwrap(), "ios-sim:s");
        assert_eq!(pick("pixel").unwrap(), "android:p");
        // Two Android phones, one available.
        assert_eq!(pick("android").unwrap(), "android:p");
        let err = pick("any").unwrap_err();
        assert!(
            err.contains("several phones") && err.contains("iPhone 16"),
            "{err}"
        );
        let err = pick("nokia").unwrap_err();
        assert!(err.contains("Pixel 8"), "{err}");
        // The caller's own phone wins among several.
        let own = choose(&all, "any", |p| p.info.id == "ios-sim:s").unwrap();
        assert_eq!(own.info.id, "ios-sim:s");
        assert!(
            choose(&[], "any", |_| false)
                .unwrap_err()
                .contains("no phone")
        );
        assert_eq!(choose(&[&sim], "", |_| false).unwrap().info.id, "ios-sim:s");
    }

    fn mirroring(name: &str, available: bool) -> PhoneSession {
        session(
            "ios-mirror:default",
            name,
            PhonePlatform::IphoneMirroring,
            available,
        )
    }

    fn registry(list: &[&PhoneSession]) -> Phones {
        let mut phones = Phones::default();
        phones.sync(list.iter().map(|p| p.info.clone()).collect());
        for p in list {
            if let Some(owner) = &p.owner {
                phones.get_mut(&p.info.id).unwrap().owner = Some(owner.clone());
            }
        }
        phones
    }

    fn shown_ids(phones: &Phones) -> Vec<String> {
        phones.shown().iter().map(|p| p.info.id.clone()).collect()
    }

    #[test]
    fn one_iphone_on_usb_and_in_mirroring_shows_once() {
        // The issue's case: Mirroring's window is open, WDA isn't running.
        let usb = session("ios-usb:u", "fanzzzd", PhonePlatform::IosUsb, false);
        let mirror = mirroring("iPhone Mirroring", true);
        let phones = registry(&[&usb, &mirror]);
        assert_eq!(shown_ids(&phones), ["ios-mirror:default"]);
        assert_eq!(
            phones.same_phone("ios-usb:u").map(String::as_str),
            Some("ios-mirror:default")
        );
        assert_eq!(
            phones.same_phone("ios-mirror:default").map(String::as_str),
            Some("ios-usb:u")
        );
        // WebDriverAgent answering: USB is the one that does more.
        let usb_ready = session("ios-usb:u", "fanzzzd", PhonePlatform::IosUsb, true);
        let phones = registry(&[&usb_ready, &mirror]);
        assert_eq!(shown_ids(&phones), ["ios-usb:u"]);
        // Neither ready: the phone that is plugged in.
        let phones = registry(&[&usb, &mirroring("iPhone Mirroring", false)]);
        assert_eq!(shown_ids(&phones), ["ios-usb:u"]);
    }

    #[test]
    fn the_entry_an_agent_uses_stays_shown() {
        let mut usb = session("ios-usb:u", "fanzzzd", PhonePlatform::IosUsb, true);
        let mut mirror = mirroring("iPhone Mirroring", true);
        mirror.owner = Some(owner("s1", "Codex", 1));
        let phones = registry(&[&usb, &mirror]);
        assert_eq!(shown_ids(&phones), ["ios-mirror:default"]);
        usb.owner = Some(owner("s2", "Claude", 2));
        let phones = registry(&[&usb, &mirror]);
        assert_eq!(shown_ids(&phones).len(), 2);
    }

    #[test]
    fn mirroring_pairs_only_the_iphone_it_can_be() {
        let a = session("ios-usb:a", "Work iPhone", PhonePlatform::IosUsb, false);
        let b = session("ios-usb:b", "fanzzzd", PhonePlatform::IosUsb, false);
        let mirror = mirroring("iPhone Mirroring", true);
        // Two iPhones and no name: Agent Screen can't tell, both show.
        assert_eq!(shown_ids(&registry(&[&a, &b, &mirror])).len(), 3);
        // The window's title names one.
        let titled = mirroring("iPhone Mirroring (fanzzzd)", true);
        let phones = registry(&[&a, &b, &titled]);
        assert_eq!(shown_ids(&phones), ["ios-mirror:default", "ios-usb:a"]);
        // Two iPhones of the title's name: no pair, all three show.
        let c = session("ios-usb:c", "iPhone", PhonePlatform::IosUsb, false);
        let d = session("ios-usb:d", "iPhone", PhonePlatform::IosUsb, false);
        let named = mirroring("iPhone Mirroring (iPhone)", true);
        assert_eq!(shown_ids(&registry(&[&c, &d, &named])).len(), 3);
        // A title naming another phone pairs none.
        let other = mirroring("iPhone Mirroring (Someone Else)", true);
        assert_eq!(shown_ids(&registry(&[&b, &other])).len(), 2);
        // An iPad on USB is never the mirrored iPhone.
        let mut ipad = session("ios-usb:i", "iPad", PhonePlatform::IosUsb, false);
        ipad.info.os_version = Some("iPadOS 18.1".into());
        assert_eq!(shown_ids(&registry(&[&ipad, &mirror])).len(), 2);
        // Remote WDA iPhones never pair with local iPhone Mirroring or break USB pairing.
        let mut remote = session(
            "ios-usb:remote://10.223.179.181:8100",
            "iphone (EraMesh)",
            PhonePlatform::IosUsb,
            true,
        );
        remote.info.serial = "remote://10.223.179.181:8100".into();
        remote.info.route = PhoneRoute::IosWdaEndpoint;
        assert_eq!(remote.info.platform_label_en(), "iPhone (Remote)");
        assert_eq!(
            shown_ids(&registry(&[&b, &remote, &mirror])),
            ["ios-mirror:default", "ios-usb:remote://10.223.179.181:8100"]
        );
        // Android and simulators never pair.
        let sim = session("ios-sim:s", "iPhone 16", PhonePlatform::IosSimulator, true);
        assert_eq!(shown_ids(&registry(&[&sim, &mirror])).len(), 2);
    }

    #[test]
    fn choose_counts_one_phone_seen_two_ways_once() {
        let usb = session("ios-usb:u", "fanzzzd's iPhone", PhonePlatform::IosUsb, true);
        let mirror = mirroring("iPhone Mirroring", true);
        let all = [&usb, &mirror];
        let pick = |sel: &str| choose(&all, sel, |_| false).map(|p| p.info.id.clone());
        assert_eq!(pick("any").unwrap(), "ios-usb:u");
        assert_eq!(pick("iphone").unwrap(), "ios-usb:u");
        // The hidden entry stays reachable.
        assert_eq!(pick("iphone_mirroring").unwrap(), "ios-mirror:default");
        assert_eq!(pick("ios-mirror:default").unwrap(), "ios-mirror:default");
    }

    #[test]
    fn phone_handles_are_stable_and_apart_from_display_ids() {
        let mut phones = Phones::default();
        let a = phones.handle("android:one");
        let b = phones.handle("ios-sim:two");
        assert_ne!(a, b);
        assert_eq!(phones.handle("android:one"), a);
        assert!(is_phone_handle(a) && is_phone_handle(b));
        assert!(!is_phone_handle(1) && !is_phone_handle(69_732_928));
        assert_eq!(phones.by_handle(b).map(String::as_str), Some("ios-sim:two"));
        assert_eq!(phones.by_handle(a + 7), None);
        // A phone that went away and came back keeps its handle.
        phones.sync(vec![]);
        assert_eq!(phones.handle("ios-sim:two"), b);
    }

    fn owner(session: &str, client: &str, conn: u64) -> Owner {
        Owner {
            session_key: session.into(),
            client: client.into(),
            title: "Mobile test".into(),
            connection: conn,
        }
    }

    fn android_phone(serial: &str, physical: bool) -> PhoneInfo {
        PhoneInfo {
            id: android_id(serial),
            platform: PhonePlatform::Android,
            route: PhoneRoute::Adb,
            name: if physical {
                "Pixel 9"
            } else {
                "Android Emulator"
            }
            .into(),
            serial: serial.into(),
            os_version: Some("15".into()),
            screen_size: (1080, 2400),
            available: true,
            status_note: None,
            is_physical: physical,
        }
    }

    #[test]
    fn access_policy_respects_autonomy_kept_and_other_sessions() {
        // Ask mode always asks without explicit user instruction.
        assert_eq!(
            decide_access(Mode::Ask, false, None, false, true, true),
            AccessDecision::AskUser {
                kept_note: false,
                held_by: None
            }
        );
        // Explicit user instruction allows unclaimed phone even in Ask mode.
        assert_eq!(
            decide_access(Mode::Ask, false, None, true, true, false),
            AccessDecision::Allow
        );
        // Another session's phone ALWAYS asks, even in YOLO with user_instruction.
        assert_eq!(
            decide_access(Mode::Yolo, false, Some("Codex".into()), true, false, true),
            AccessDecision::AskUser {
                kept_note: false,
                held_by: Some("Codex".into())
            }
        );
        // Kept phone is never auto-claimed in Auto or YOLO without explicit instruction.
        assert_eq!(
            decide_access(Mode::Yolo, true, None, false, false, true),
            AccessDecision::AskUser {
                kept_note: true,
                held_by: None
            }
        );
        // Auto mode allows emulators immediately, physical phones only at rest.
        assert_eq!(
            decide_access(Mode::Auto, false, None, false, false, false),
            AccessDecision::Allow
        );
        assert_eq!(
            decide_access(Mode::Auto, false, None, false, true, false),
            AccessDecision::AskUser {
                kept_note: false,
                held_by: None
            }
        );
        assert_eq!(
            decide_access(Mode::Auto, false, None, false, true, true),
            AccessDecision::Allow
        );
        // YOLO allows physical phones immediately when unclaimed & not kept.
        assert_eq!(
            decide_access(Mode::Yolo, false, None, false, true, false),
            AccessDecision::Allow
        );
    }

    #[test]
    fn user_instruction_replaces_the_click_but_not_another_sessions_phone() {
        for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
            // A Kept phone, a physical phone while the user's hands are busy.
            assert_eq!(
                decide_access(mode, true, None, true, true, false),
                AccessDecision::Allow,
                "{mode:?}"
            );
            assert_eq!(
                decide_access(mode, false, Some("Codex".into()), true, true, true),
                AccessDecision::AskUser {
                    kept_note: false,
                    held_by: Some("Codex".into())
                },
                "{mode:?}"
            );
        }
        // Ask without words always shows the card, kept or not.
        assert_eq!(
            decide_access(Mode::Ask, true, None, false, false, true),
            AccessDecision::AskUser {
                kept_note: true,
                held_by: None
            }
        );
    }

    #[test]
    fn phones_registry_preserves_state_across_sync_and_handles_takeover() {
        let mut reg = Phones::default();
        let emu = android_phone("emulator-5640", false);
        let id = emu.id.clone();
        reg.sync(vec![emu.clone()]);
        assert_eq!(reg.ordered().len(), 1);

        reg.attach(&id, owner("s1", "Claude Code", 10), None)
            .unwrap();
        assert!(reg.begin_takeover(&id));
        assert!(reg.get(&id).unwrap().takeover);
        assert!(reg.request_control(&id, "ready to continue".into()));

        // Re-syncing keeps ownership & takeover intact.
        reg.sync(vec![emu]);
        let p = reg.get(&id).unwrap();
        assert!(p.takeover);
        assert_eq!(p.session_key(), Some("s1"));
        assert_eq!(p.control_request.as_deref(), Some("ready to continue"));

        // Hand back clears takeover and control request.
        assert!(reg.end_takeover(&id));
        assert!(!reg.get(&id).unwrap().takeover);
        assert!(reg.get(&id).unwrap().control_request.is_none());

        // Disconnecting the connection releases ownership.
        let released = reg.release_connection(10);
        assert_eq!(released, vec![id.clone()]);
        assert!(reg.get(&id).unwrap().owner.is_none());

        // User detach marks kept.
        reg.attach(&id, owner("s2", "Codex", 11), None).unwrap();
        assert!(reg.detach(&id, true));
        assert!(reg.kept.contains(&id));
    }

    #[test]
    fn phone_help_and_control_requests_reach_the_card_like_a_displays() {
        let mut reg = Phones::default();
        let a = android_phone("a", true);
        let b = android_phone("b", false);
        let (ia, ib) = (a.id.clone(), b.id.clone());
        reg.sync(vec![a, b]);
        assert_eq!(reg.card(None), None);
        // Help needs a live session.
        assert!(!reg.request_help(&ia, "Sign in".into(), vec![]));
        reg.attach(&ia, owner("s1", "Codex", 1), None).unwrap();
        reg.attach(&ib, owner("s2", "Claude Code", 2), None)
            .unwrap();
        assert!(reg.request_help(&ia, "Sign in".into(), vec![]));
        assert_eq!(reg.card(None), Some(PhoneCard::Help(ia.clone())));
        assert_eq!(reg.asking_count(), 1);
        // The Viewer showing that phone hides the card, as for a display.
        assert_eq!(reg.card(Some(&ia)), None);
        // Later puts it off; the count still holds it; a new ask brings it back.
        assert!(reg.put_off_help(&ia));
        assert_eq!(reg.card(None), None);
        assert_eq!(reg.asking_count(), 1);
        assert!(reg.request_help(&ia, "Sign in again".into(), vec![]));
        assert_eq!(reg.card(None), Some(PhoneCard::Help(ia.clone())));
        // A Takeover answers it on hand-back: the card steps aside.
        assert!(reg.begin_takeover(&ia));
        assert_eq!(reg.card(None), None);
        // A Control Request comes first, beside the Viewer too.
        assert!(reg.begin_takeover(&ib));
        assert!(reg.request_control(&ib, "Done?".into()));
        assert_eq!(reg.card(Some(&ib)), Some(PhoneCard::Control(ib.clone())));
        assert_eq!(reg.asking_count(), 2);
        // Keep Control drops the request and keeps the Takeover.
        assert!(reg.keep_control(&ib));
        assert!(reg.get(&ib).unwrap().takeover);
        assert_eq!(reg.card(None), None);
        // Hand-back clears the help it answered.
        assert!(reg.end_takeover(&ia));
        assert_eq!(reg.asking_count(), 0);
        // An access request outranks them all.
        reg.enqueue_request(
            ia.clone(),
            "Pixel 9".into(),
            PhonePlatform::Android,
            true,
            owner("s3", "Gemini", 3),
            None,
            false,
            None,
        );
        assert!(reg.request_help(&ib, "Look".into(), vec![]));
        assert!(matches!(reg.card(None), Some(PhoneCard::Access(_))));
    }

    #[test]
    fn coordinate_mapping_and_gestures_work_for_portrait_phones() {
        // Content rect inside Viewer: x=100, y=50, w=300, h=600
        let rect = [100.0, 50.0, 300.0, 600.0];
        let size = (1080, 2160);
        assert_eq!(map_viewer_point((50.0, 100.0), rect, size), None);
        let mid = map_viewer_point((250.0, 350.0), rect, size).unwrap();
        assert!((mid.0 - 540.0).abs() <= 1.0);
        assert!((mid.1 - 1080.0).abs() <= 1.0);

        assert_eq!(
            classify_gesture((500.0, 500.0), (504.0, 503.0), 120, size),
            ViewerGesture::Tap { x: 500.0, y: 500.0 }
        );
        assert_eq!(
            classify_gesture((500.0, 500.0), (502.0, 501.0), 700, size),
            ViewerGesture::LongPress {
                x: 500.0,
                y: 500.0,
                duration_ms: 700
            }
        );
        assert_eq!(
            classify_gesture((500.0, 1500.0), (500.0, 400.0), 260, size),
            ViewerGesture::Swipe {
                x1: 500.0,
                y1: 1500.0,
                x2: 500.0,
                y2: 400.0,
                duration_ms: 260
            }
        );
    }

    #[test]
    fn scroll_direction_maps_to_natural_finger_swipe() {
        let ((x1, y1), (x2, y2), _) = scroll_to_swipe(None, ScrollDirection::Down, 5, (1080, 2400));
        assert_eq!(x1, x2);
        assert!(y2 < y1, "scroll down moves finger up");

        let ((x1, y1), (x2, y2), _) = scroll_to_swipe(None, ScrollDirection::Up, 5, (1080, 2400));
        assert_eq!(x1, x2);
        assert!(y2 > y1, "scroll up moves finger down");
    }

    #[test]
    fn adb_candidate_prefers_env_then_system_then_bundled() {
        let all = [
            (
                AdbSource::Bundled,
                Some("/Applications/Agent Screen.app/Contents/MacOS/adb"),
            ),
            (AdbSource::System, Some("/opt/homebrew/bin/adb")),
            (AdbSource::Env, Some("/custom/adb")),
        ];
        assert_eq!(
            select_adb_candidate(&all),
            Some((AdbSource::Env, &"/custom/adb"))
        );

        let sys_and_bundled = [
            (AdbSource::Env, None),
            (AdbSource::Bundled, Some("/app/adb")),
            (AdbSource::System, Some("/opt/homebrew/bin/adb")),
        ];
        assert_eq!(
            select_adb_candidate(&sys_and_bundled),
            Some((AdbSource::System, &"/opt/homebrew/bin/adb"))
        );

        let bundled_only = [
            (AdbSource::Env, None),
            (AdbSource::System, None),
            (AdbSource::Bundled, Some("/app/adb")),
        ];
        assert_eq!(
            select_adb_candidate(&bundled_only),
            Some((AdbSource::Bundled, &"/app/adb"))
        );
    }

    #[test]
    fn android_setup_kind_distinguishes_unauthorized_and_offline() {
        assert_eq!(
            classify_android_setup(Some(
                "Unlock the Android device and accept the USB debugging prompt."
            )),
            AndroidSetupKind::Unauthorized
        );
        assert_eq!(
            classify_android_setup(Some(
                "Android device is offline; reconnect USB or restart adb."
            )),
            AndroidSetupKind::Offline
        );
        assert_eq!(classify_android_setup(None), AndroidSetupKind::Other);
    }

    #[test]
    fn adb_ascii_escaping_handles_spaces_rejects_percent_and_chunks_long_text() {
        assert_eq!(
            adb_escape_ascii("hello world!").as_deref(),
            Some("hello%sworld!")
        );
        assert_eq!(adb_escape_ascii("a&b$c").as_deref(), Some("a\\&b\\$c"));
        assert_eq!(adb_escape_ascii("100%sure"), None);
        assert_eq!(adb_escape_ascii("line1\nline2"), None);
        assert_eq!(adb_escape_ascii("你好"), None);

        // Regression (midscene #2056): long ASCII strings chunk cleanly.
        let long = "a".repeat(110);
        let chunks = adb_ascii_chunks(&long, 48).unwrap();
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].len(), 48);
        assert_eq!(chunks[1].len(), 48);
        assert_eq!(chunks[2].len(), 14);
        assert_eq!(adb_ascii_chunks("discount 50% off", 48), None);
    }

    #[test]
    fn simulator_title_matches_only_the_named_device() {
        assert!(simulator_title_matches(
            "iPhone 16",
            "iPhone 16 (Simulator)"
        ));
        assert!(simulator_title_matches("iPhone 16 – iOS 18.2", "iPhone 16"));
        assert!(simulator_title_matches("iPhone 16 - iOS 18.2", "iPhone 16"));
        assert!(!simulator_title_matches(
            "iPhone 16 Pro",
            "iPhone 16 (Simulator)"
        ));
        assert!(!simulator_title_matches(
            "iPhone 16 Pro – iOS 18.2",
            "iPhone 16"
        ));
        assert!(!simulator_title_matches("Simulator", "iPhone 16"));
        assert!(!simulator_title_matches("iPhone 16", " (Simulator)"));
    }

    #[test]
    fn simulator_title_matches_os_enforces_runtime_version_when_present() {
        assert!(simulator_title_matches_os(
            "iPhone 16",
            "iPhone 16 (Simulator)",
            Some("iOS 18.2")
        ));
        assert!(simulator_title_matches_os(
            "iPhone 16 – iOS 18.2",
            "iPhone 16",
            Some("iOS 18.2")
        ));
        assert!(simulator_title_matches_os(
            "iPhone 16 — ios 18.2",
            "iPhone 16",
            Some("iOS 18.2")
        ));
        assert!(simulator_title_matches_os(
            "iPhone 16 - iOS 18.2",
            "iPhone 16",
            Some("iOS 18.2")
        ));
        assert!(!simulator_title_matches_os(
            "iPhone 16 – iOS 17.5",
            "iPhone 16",
            Some("iOS 18.2")
        ));
        assert!(!simulator_title_matches_os(
            "iPhone 16 – ",
            "iPhone 16",
            Some("iOS 18.2")
        ));
        assert!(!simulator_title_matches_os(
            "iPhone 16 Pro – iOS 18.2",
            "iPhone 16",
            Some("iOS 18.2")
        ));
        // iPadOS / localized / build-annotated suffixes carrying the same OS version match.
        assert!(simulator_title_matches_os(
            "iPad Pro – iPadOS 18.2",
            "iPad Pro (Simulator)",
            Some("iOS 18.2")
        ));
        assert!(simulator_title_matches_os(
            "iPad Pro – iOS 18.2",
            "iPad Pro",
            Some("iPadOS 18.2")
        ));
        assert!(simulator_title_matches_os(
            "iPhone 16 – iOS 18.2 (22C150)",
            "iPhone 16",
            Some("iOS 18.2")
        ));
        assert!(simulator_title_matches_os(
            "iPhone 16 – (22C150) iOS 18.2",
            "iPhone 16",
            Some("iOS 18.2")
        ));
        assert!(simulator_title_matches_os(
            "iPhone 16 – Beta 2 (22C150) iOS 18.2",
            "iPhone 16",
            Some("iOS 18.2")
        ));
        assert!(simulator_title_matches_os(
            "iPhone 16 – 系统 18.2",
            "iPhone 16",
            Some("iOS 18.2")
        ));
        assert!(simulator_title_matches_os(
            "iPhone 16 – iOS18",
            "iPhone 16",
            Some("iOS 18.0")
        ));
        assert!(simulator_title_matches_os(
            "iPad Pro – iPadOS18",
            "iPad Pro",
            Some("iOS 18.0")
        ));
        assert!(simulator_title_matches_os(
            "iPhone 16 – Beta 2 (22C150) iOS18",
            "iPhone 16",
            Some("iOS 18.0")
        ));
        assert!(!simulator_title_matches_os(
            "iPhone 16 – Beta 2 (22C150) iOS18",
            "iPhone 16",
            Some("iOS 2")
        ));
        // A localized annotation carrying a trailing digit ("测试版2") must
        // NOT outrank an earlier valid major OS version ("iOS 18").
        assert!(simulator_title_matches_os(
            "iPhone 16 – iOS 18 测试版2",
            "iPhone 16",
            Some("iOS 18.0")
        ));
        assert!(!simulator_title_matches_os(
            "iPhone 16 – iOS 18 测试版2",
            "iPhone 16",
            Some("iOS 2")
        ));
        assert!(simulator_title_matches_os(
            "iPhone 16 – 系统18",
            "iPhone 16",
            Some("iOS 18.0")
        ));
        assert!(simulator_title_matches_os(
            "iPhone 16 – Beta 2 (22C150) 系统18",
            "iPhone 16",
            Some("iOS 18.0")
        ));
        assert!(!simulator_title_matches_os(
            "iPhone 16 – Beta 2 (22C150) 系统18",
            "iPhone 16",
            Some("iOS 2")
        ));
        assert!(!simulator_title_matches_os(
            "iPhone 16 – (22C150) iOS 17.5",
            "iPhone 16",
            Some("iOS 18.2")
        ));
        assert!(!simulator_title_matches_os(
            "iPhone 16 – C150",
            "iPhone 16",
            Some("iOS 150")
        ));
        // Mismatched patch version or incompatible Apple OS family is rejected.
        assert!(!simulator_title_matches_os(
            "iPhone 16 – iOS 18.2.1",
            "iPhone 16",
            Some("iOS 18.2")
        ));
        assert!(!simulator_title_matches_os(
            "iPhone 16 – watchOS 18.2",
            "iPhone 16",
            Some("iOS 18.2")
        ));
        assert!(!simulator_title_matches_os(
            "iPhone 16 – tvOS 18.2",
            "iPhone 16",
            Some("iOS 18.2")
        ));
        assert!(!simulator_title_matches_os(
            "iPhone 16 – visionOS 18.2",
            "iPhone 16",
            Some("iOS 18.2")
        ));
        assert!(!simulator_title_matches_os(
            "iPhone 16 – 22C150",
            "iPhone 16",
            Some("iOS 18.2")
        ));
    }

    #[test]
    fn lookup_simulator_window_for_device_checks_booted_peers_for_bare_and_duplicate_runtimes() {
        let booted_diff_os = vec![
            BootedSimulator {
                udid: "udid-18".into(),
                name: "iPhone 16".into(),
                os_version: Some("iOS 18.2".into()),
            },
            BootedSimulator {
                udid: "udid-17".into(),
                name: "iPhone 16".into(),
                os_version: Some("iOS 17.5".into()),
            },
        ];
        // Only a bare window is open while two same-name simulators are booted:
        // neither UDID may route to the lone bare window.
        let bare_only = [("iPhone 16", 10u32)];
        assert_eq!(
            lookup_simulator_window_for_device(
                &bare_only,
                "udid-18",
                "iPhone 16 (Simulator)",
                Some("iOS 18.2"),
                &booted_diff_os,
            ),
            SimulatorWindowLookup::Ambiguous(2)
        );
        assert_eq!(
            lookup_simulator_window_for_device(
                &bare_only,
                "udid-17",
                "iPhone 16 (Simulator)",
                Some("iOS 17.5"),
                &booted_diff_os,
            ),
            SimulatorWindowLookup::Ambiguous(2)
        );

        // An explicit OS suffix still uniquely identifies the matching booted UDID.
        let with_exact = [("iPhone 16", 10u32), ("iPhone 16 – iOS 18.2", 11u32)];
        assert_eq!(
            lookup_simulator_window_for_device(
                &with_exact,
                "udid-18",
                "iPhone 16",
                Some("iOS 18.2"),
                &booted_diff_os,
            ),
            SimulatorWindowLookup::Unique(&11)
        );
        // Meanwhile 17.5 has only the bare window available -> still Ambiguous!
        assert_eq!(
            lookup_simulator_window_for_device(
                &with_exact,
                "udid-17",
                "iPhone 16",
                Some("iOS 17.5"),
                &booted_diff_os,
            ),
            SimulatorWindowLookup::Ambiguous(2)
        );

        // When only ONE simulator of that name is booted, a bare title matches uniquely.
        let single_booted = vec![booted_diff_os[0].clone()];
        assert_eq!(
            lookup_simulator_window_for_device(
                &bare_only,
                "udid-18",
                "iPhone 16 (Simulator)",
                Some("iOS 18.2"),
                &single_booted,
            ),
            SimulatorWindowLookup::Unique(&10)
        );

        // Two booted simulators with the SAME name AND SAME runtime refuse even
        // a lone exact-OS window because we cannot tell which UDID owns it.
        let booted_same_os = vec![
            BootedSimulator {
                udid: "udid-a".into(),
                name: "iPhone 16".into(),
                os_version: Some("iOS 18.2".into()),
            },
            BootedSimulator {
                udid: "udid-b".into(),
                name: "iPhone 16".into(),
                os_version: Some("iOS 18.2".into()),
            },
        ];
        let exact_only = [("iPhone 16 – iOS 18.2", 20u32)];
        assert_eq!(
            lookup_simulator_window_for_device(
                &exact_only,
                "udid-a",
                "iPhone 16",
                Some("iOS 18.2"),
                &booted_same_os,
            ),
            SimulatorWindowLookup::Ambiguous(2)
        );

        // No matching windows still returns NotFound even with booted peers.
        let unrelated = [("iPhone 16 Pro – iOS 18.2", 30u32)];
        assert_eq!(
            lookup_simulator_window_for_device(
                &unrelated,
                "udid-a",
                "iPhone 16",
                Some("iOS 18.2"),
                &booted_same_os,
            ),
            SimulatorWindowLookup::NotFound
        );

        // If the requested UDID is NOT in the booted list (e.g. simulator just
        // shut down), never authorize a lone window that happens to match.
        let other_booted = vec![BootedSimulator {
            udid: "udid-other".into(),
            name: "iPhone 15".into(),
            os_version: Some("iOS 17.5".into()),
        }];
        assert_eq!(
            lookup_simulator_window_for_device(
                &bare_only,
                "udid-shutdown",
                "iPhone 16",
                Some("iOS 18.2"),
                &other_booted,
            ),
            SimulatorWindowLookup::NotFound
        );
        assert_eq!(
            lookup_simulator_window_for_device(
                &exact_only,
                "udid-shutdown",
                "iPhone 16",
                Some("iOS 18.2"),
                &other_booted,
            ),
            SimulatorWindowLookup::NotFound
        );

        // If the target UDID was renamed and another booted simulator took its
        // old cached name, matching uses the live UDID record and never routes
        // to the other device's window.
        let renamed_booted = vec![
            BootedSimulator {
                udid: "udid-target".into(),
                name: "iPhone Work".into(),
                os_version: Some("iOS 18.2".into()),
            },
            BootedSimulator {
                udid: "udid-impostor".into(),
                name: "iPhone 16".into(),
                os_version: Some("iOS 18.2".into()),
            },
        ];
        let impostor_only = [("iPhone 16 – iOS 18.2", 40u32)];
        assert_eq!(
            lookup_simulator_window_for_device(
                &impostor_only,
                "udid-target",
                "iPhone 16 (Simulator)",
                Some("iOS 18.2"),
                &renamed_booted,
            ),
            SimulatorWindowLookup::NotFound
        );
        let both_open = [
            ("iPhone 16 – iOS 18.2", 40u32),
            ("iPhone Work – iOS 18.2", 41u32),
        ];
        assert_eq!(
            lookup_simulator_window_for_device(
                &both_open,
                "udid-target",
                "iPhone 16 (Simulator)",
                Some("iOS 18.2"),
                &renamed_booted,
            ),
            SimulatorWindowLookup::Unique(&41)
        );
    }

    #[test]
    fn select_simulator_window_prefers_exact_os_and_refuses_ambiguous_matches() {
        let different_os = [
            ("iPhone 16 – iOS 17.5", 101u32),
            ("iPhone 16 – iOS 18.2", 102u32),
        ];
        assert_eq!(
            select_simulator_window(&different_os, "iPhone 16", Some("iOS 18.2")),
            Some(&102)
        );
        assert_eq!(
            select_simulator_window(&different_os, "iPhone 16", Some("iOS 17.5")),
            Some(&101)
        );
        assert_eq!(
            select_simulator_window(&different_os, "iPhone 16", Some("iOS 16.4")),
            None
        );
        // Without os_version, two matching suffixed windows are ambiguous.
        assert_eq!(
            lookup_simulator_window(&different_os, "iPhone 16", None),
            SimulatorWindowLookup::Ambiguous(2)
        );

        // Two bare windows with the same device name are refused as ambiguous.
        let duplicate_bare = [("iPhone 16", 201u32), ("iPhone 16", 202u32)];
        assert_eq!(
            lookup_simulator_window(&duplicate_bare, "iPhone 16", Some("iOS 18.2")),
            SimulatorWindowLookup::Ambiguous(2)
        );
        assert_eq!(
            select_simulator_window(&duplicate_bare, "iPhone 16", Some("iOS 18.2")),
            None
        );

        // Duplicate exact-OS windows are also refused as ambiguous.
        let duplicate_exact = [
            ("iPhone 16 – iOS 18.2", 301u32),
            ("iPhone 16 – iOS 18.2", 302u32),
        ];
        assert_eq!(
            lookup_simulator_window(&duplicate_exact, "iPhone 16", Some("iOS 18.2")),
            SimulatorWindowLookup::Ambiguous(2)
        );

        // Explicit OS match beats an unsuffixed bare window.
        let mixed = [("iPhone 16", 401u32), ("iPhone 16 – iOS 18.2", 402u32)];
        assert_eq!(
            select_simulator_window(&mixed, "iPhone 16", Some("iOS 18.2")),
            Some(&402)
        );

        // Prefix collision does not create false ambiguity.
        let with_pro = [("iPhone 16 Pro", 501u32), ("iPhone 16", 502u32)];
        assert_eq!(
            select_simulator_window(&with_pro, "iPhone 16", Some("iOS 18.2")),
            Some(&502)
        );
    }

    #[test]
    fn sh_single_quote_keeps_metacharacters_literal_and_rejects_control() {
        assert_eq!(
            sh_single_quote("https://a.test/?x=1&y=2").as_deref(),
            Some("'https://a.test/?x=1&y=2'")
        );
        assert_eq!(
            sh_single_quote("a'; reboot; '").as_deref(),
            Some(r#"'a'\''; reboot; '\'''"#)
        );
        assert_eq!(sh_single_quote("$(id)`id`").as_deref(), Some("'$(id)`id`'"));
        assert_eq!(sh_single_quote("a\0b"), None);
        assert_eq!(sh_single_quote("a\nb"), None);
        assert_eq!(sh_single_quote("a\u{1b}b"), None);
    }

    #[test]
    fn android_launch_target_accepts_packages_and_components_only() {
        assert_eq!(
            android_launch_target("com.android.settings"),
            Ok(AndroidLaunch::Package("com.android.settings".into()))
        );
        assert_eq!(
            android_launch_target("com.example.app/.MainActivity"),
            Ok(AndroidLaunch::Component(
                "com.example.app/.MainActivity".into()
            ))
        );
        assert_eq!(
            android_launch_target("com.example/com.example.ui.Main$Inner"),
            Ok(AndroidLaunch::Component(
                "com.example/com.example.ui.Main$Inner".into()
            ))
        );
        for bad in [
            "",
            "com.app; reboot",
            "com.app&&id",
            "com..app",
            "1com.app",
            "com.app/",
            "com.app/.Main Activity",
            "com.app/.Main/x",
            "com.a\npp",
            "$(id)",
        ] {
            assert!(
                android_launch_target(bad).is_err(),
                "{bad:?} must be refused"
            );
        }
    }

    #[test]
    fn wda_point_scale_is_orientation_invariant_and_handles_dynamic_island() {
        // Standard portrait iPhone Pro (3x).
        assert_eq!(
            wda_point_scale((1179, 2556), Some((393.0, 852.0)), None),
            3.0
        );
        // Regression (mobile-mcp #554): landscape screenshot paired with portrait /window/size.
        assert_eq!(
            wda_point_scale((2556, 1179), Some((393.0, 852.0)), None),
            3.0
        );
        // Regression (midscene #2683): Dynamic Island / status bar height delta in logical rect.
        assert_eq!(
            wda_point_scale((1179, 2556), Some((393.0, 846.0)), None),
            3.0
        );
        // Explicit /wda/screen scale takes precedence (e.g. 2x iPad).
        assert_eq!(
            wda_point_scale((2048, 2732), Some((393.0, 852.0)), Some(2.0)),
            2.0
        );
        // Out-of-range reported scale falls back to geometry, then default 3.0.
        assert_eq!(
            wda_point_scale((1640, 2360), Some((820.0, 1180.0)), Some(0.0)),
            2.0
        );
        assert_eq!(wda_point_scale((0, 0), None, None), 3.0);
    }

    #[test]
    fn key_parsing_and_platform_mappings() {
        use crate::phone_caps::{WdaKey, base_caps, wda_key};
        assert_eq!(PhoneKey::parse("HOME"), Some(PhoneKey::Home));
        assert_eq!(PhoneKey::parse("app_switcher"), Some(PhoneKey::Recents));
        assert_eq!(PhoneKey::parse("mute"), Some(PhoneKey::Mute));
        assert_eq!(PhoneKey::parse("silent"), Some(PhoneKey::Mute));
        assert_eq!(PhoneKey::Home.android_keycode(), Some(3));
        assert_eq!(PhoneKey::Back.android_keycode(), Some(4));
        assert_eq!(PhoneKey::Mute.android_keycode(), Some(164));
        assert_eq!(wda_key(PhoneKey::Home), Some(WdaKey::Button("home")));

        let android = base_caps(PhoneRoute::Adb).keys;
        assert!(android.contains(PhoneKey::Mute));
        assert!(android.contains(PhoneKey::VolumeUp));
        assert!(android.contains(PhoneKey::Power));

        let wda = base_caps(PhoneRoute::IosWda).keys;
        assert!(!wda.contains(PhoneKey::Mute));
        assert!(wda.contains(PhoneKey::VolumeUp));
        assert!(wda.contains(PhoneKey::VolumeDown));
        assert!(wda.contains(PhoneKey::Lock));
        assert!(wda.contains(PhoneKey::Escape));
        assert!(wda.contains(PhoneKey::Tab));
        assert!(wda.contains(PhoneKey::Back));

        let sim = base_caps(PhoneRoute::IosSimulator).keys;
        assert!(!sim.contains(PhoneKey::VolumeUp));
        assert!(sim.contains(PhoneKey::Lock));

        let mirror = base_caps(PhoneRoute::IphoneMirroring).keys;
        assert!(!mirror.contains(PhoneKey::VolumeUp));
        assert!(!mirror.contains(PhoneKey::Lock));
        assert!(mirror.contains(PhoneKey::Home));
    }

    #[test]
    fn was_owned_by_prefers_session_key_over_shared_connection() {
        let mut phones = Phones::default();
        let info = android_phone("p1", true);
        let id = info.id.clone();
        phones.sync(vec![info]);
        let owner_t = Owner {
            session_key: "session-t".into(),
            client: "Codex".into(),
            title: "T".into(),
            connection: 42,
        };
        phones.attach(&id, owner_t, None).unwrap();

        // Detached by `end_display` or user: distinct session `s` sharing the
        // SAME connection 42 must NOT match `was_owned_by`.
        assert!(phones.detach(&id, false));
        assert!(phones.was_owned_by(&id, "session-t", 42));
        assert!(phones.was_owned_by(&id, "session-t", 99));
        assert!(!phones.was_owned_by(&id, "session-s", 42));

        // Same after unplug (`sync` removing the phone).
        phones.sync(vec![]);
        assert!(phones.was_owned_by(&id, "session-t", 42));
        assert!(!phones.was_owned_by(&id, "session-s", 42));

        // Live authorization helper enforces the same session_key precedence.
        assert!(owner_matches("session-t", 42, "session-t", 42));
        assert!(owner_matches("session-t", 42, "session-t", 99));
        assert!(!owner_matches("session-t", 42, "session-s", 42));
        assert!(owner_matches("", 42, "", 42));
        assert!(!owner_matches("", 42, "", 99));
    }

    #[test]
    fn phone_attachment_id_bumps_across_same_session_detach_and_reattach() {
        let mut phones = Phones::default();
        let info = android_phone("p1", true);
        let id = info.id.clone();
        phones.sync(vec![info]);
        let owner_t = Owner {
            session_key: "session-t".into(),
            client: "Codex".into(),
            title: "T".into(),
            connection: 42,
        };
        let first = phones.attach(&id, owner_t.clone(), None).unwrap();
        assert!(first > 0);
        // Re-attaching the same already-attached session keeps its generation.
        let reused = phones.attach(&id, owner_t.clone(), None).unwrap();
        assert_eq!(reused, first);
        // Detaching clears attachment_id; re-attaching even the SAME session
        // gets a strictly newer generation so stale in-flight captures fail.
        assert!(phones.detach(&id, false));
        assert_eq!(phones.get(&id).unwrap().attachment_id, 0);
        let second = phones.attach(&id, owner_t, None).unwrap();
        assert!(second > first);
    }

    #[test]
    fn dismiss_hides_phone_across_sync_detaches_agent_and_restores_cleanly() {
        let mut phones = Phones::default();
        let p1 = android_phone("p1", true);
        let p2 = android_phone("p2", true);
        let id1 = p1.id.clone();
        let id2 = p2.id.clone();
        phones.sync(vec![p1.clone(), p2.clone()]);
        let owner = Owner {
            session_key: "s1".into(),
            client: "Codex".into(),
            title: "T".into(),
            connection: 1,
        };
        phones.attach(&id1, owner.clone(), None).unwrap();
        phones.enqueue_request(
            id1.clone(),
            p1.name.clone(),
            p1.platform,
            true,
            owner,
            None,
            false,
            None,
        );

        let affected = phones.dismiss(&id1);
        assert_eq!(affected, vec![id1.clone()]);
        assert!(phones.is_dismissed(&id1));
        assert!(phones.get(&id1).unwrap().owner.is_none());
        assert!(phones.requests.is_empty());
        assert_eq!(phones.shown().len(), 1);
        assert_eq!(phones.shown()[0].info.id, id2);
        assert_eq!(phones.ordered().len(), 1);
        assert_eq!(phones.dismissed_shown().len(), 1);
        assert_eq!(phones.dismissed_shown()[0].info.id, id1);

        // Discovery sync does not re-show a dismissed phone.
        phones.sync(vec![p1.clone(), p2.clone()]);
        assert_eq!(phones.shown().len(), 1);
        assert_eq!(phones.dismissed_shown().len(), 1);

        // Unplugging keeps the dismissal persisted and counts as offline.
        phones.sync(vec![p2.clone()]);
        assert_eq!(phones.dismissed_shown().len(), 0);
        assert_eq!(phones.dismissed_offline_count(), 1);

        // JSON round-trip preserves dismissed IDs.
        let json = phones.dismissed_to_json().to_string();
        let loaded = Phones::dismissed_from_json(&json);
        assert_eq!(loaded, phones.dismissed);

        // Replugging and restoring brings it back immediately.
        phones.sync(vec![p1, p2]);
        assert!(phones.restore(&id1));
        assert!(!phones.is_dismissed(&id1));
        assert_eq!(phones.shown().len(), 2);
        assert_eq!(phones.dismissed_shown().len(), 0);
    }

    #[test]
    fn dismiss_and_restore_cover_mirrored_and_usb_pair_together() {
        let mut phones = Phones::default();
        let usb = PhoneInfo {
            id: "ios-usb:udid-1".into(),
            platform: PhonePlatform::IosUsb,
            route: PhoneRoute::IosWda,
            name: "My iPhone".into(),
            serial: "udid-1".into(),
            os_version: Some("18.0".into()),
            screen_size: (1179, 2556),
            available: true,
            status_note: None,
            is_physical: true,
        };
        let mirroring = PhoneInfo {
            id: "ios-mirroring:1".into(),
            platform: PhonePlatform::IphoneMirroring,
            route: PhoneRoute::IphoneMirroring,
            name: "My iPhone".into(),
            serial: "1".into(),
            os_version: Some("18.0".into()),
            screen_size: (1179, 2556),
            available: true,
            status_note: None,
            is_physical: true,
        };
        phones.sync(vec![usb.clone(), mirroring.clone()]);
        assert_eq!(phones.shown().len(), 1);

        let affected = phones.dismiss(&usb.id);
        assert_eq!(affected.len(), 2);
        assert!(phones.is_dismissed(&usb.id));
        assert!(phones.is_dismissed(&mirroring.id));
        // Neither entry leaks back into Peek after dismissing one of the pair.
        assert!(phones.shown().is_empty());
        assert_eq!(phones.dismissed_shown().len(), 1);

        // Restoring either restores the pair together.
        assert!(phones.restore(&mirroring.id));
        assert!(!phones.is_dismissed(&usb.id));
        assert!(!phones.is_dismissed(&mirroring.id));
        assert_eq!(phones.shown().len(), 1);
    }

    #[test]
    fn dismiss_propagates_to_later_usb_twin_blocks_attach_and_restore_offline_keeps_connected() {
        let mut phones = Phones::default();
        let mirroring = PhoneInfo {
            id: "ios-mirroring:1".into(),
            platform: PhonePlatform::IphoneMirroring,
            route: PhoneRoute::IphoneMirroring,
            name: "My iPhone".into(),
            serial: "1".into(),
            os_version: Some("18.0".into()),
            screen_size: (1179, 2556),
            available: true,
            status_note: None,
            is_physical: true,
        };
        let usb = PhoneInfo {
            id: "ios-usb:udid-1".into(),
            platform: PhonePlatform::IosUsb,
            route: PhoneRoute::IosWda,
            name: "My iPhone".into(),
            serial: "udid-1".into(),
            os_version: Some("18.0".into()),
            screen_size: (1179, 2556),
            available: true,
            status_note: None,
            is_physical: true,
        };
        let offline_android = android_phone("offline-1", true);

        // Dismiss over Mirroring while USB is absent, plus dismiss an offline Android.
        phones.sync(vec![mirroring.clone(), offline_android.clone()]);
        phones.dismiss(&mirroring.id);
        phones.dismiss(&offline_android.id);
        // Android unplugs while Mirroring stays connected and USB plugs in.
        phones.sync(vec![mirroring.clone(), usb.clone()]);

        // USB twin is automatically dismissed and cannot be attached or shown.
        assert!(phones.is_dismissed(&usb.id));
        assert!(phones.ordered().is_empty());
        assert!(phones.shown().is_empty());
        let owner = Owner {
            session_key: "s1".into(),
            client: "Codex".into(),
            title: "T".into(),
            connection: 1,
        };
        assert_eq!(
            phones.attach(&usb.id, owner, None),
            Err("phone has been removed")
        );

        // Restoring offline removed devices clears only the offline Android,
        // preserving the connected dismissed iPhone pair.
        assert_eq!(phones.dismissed_offline_count(), 1);
        assert_eq!(phones.restore_offline(), 1);
        assert_eq!(phones.dismissed_offline_count(), 0);
        assert!(!phones.is_dismissed(&offline_android.id));
        assert!(phones.is_dismissed(&mirroring.id));
        assert!(phones.is_dismissed(&usb.id));
    }

    #[test]
    fn closed_mirroring_placeholder_dismissal_never_hides_unrelated_usb_iphone() {
        let mut phones = Phones::default();
        let placeholder = PhoneInfo {
            id: "iphone-mirroring:default".into(),
            platform: PhonePlatform::IphoneMirroring,
            route: PhoneRoute::IphoneMirroring,
            name: "iPhone Mirroring".into(),
            serial: "com.apple.ScreenContinuity".into(),
            os_version: None,
            screen_size: (390, 844),
            available: false,
            status_note: Some("Open iPhone Mirroring".into()),
            is_physical: true,
        };
        let usb = PhoneInfo {
            id: "ios-usb:udid-other".into(),
            platform: PhonePlatform::IosUsb,
            route: PhoneRoute::IosWda,
            name: "Work iPhone".into(),
            serial: "udid-other".into(),
            os_version: Some("18.0".into()),
            screen_size: (1179, 2556),
            available: true,
            status_note: None,
            is_physical: true,
        };
        phones.sync(vec![placeholder.clone()]);
        phones.dismiss(&placeholder.id);
        // Plugging in a USB iPhone while Mirroring stays closed OR reopens
        // unnamed ("iPhone Mirroring") must keep the USB iPhone visible.
        phones.sync(vec![placeholder.clone(), usb.clone()]);
        assert!(phones.is_dismissed(&placeholder.id));
        assert!(!phones.is_dismissed(&usb.id));
        assert_eq!(phones.shown().len(), 1);
        assert_eq!(phones.shown()[0].info.id, usb.id);

        let mut unnamed_open = placeholder.clone();
        unnamed_open.available = true;
        unnamed_open.status_note = None;
        phones.sync(vec![unnamed_open, usb.clone()]);
        assert!(phones.is_dismissed(&placeholder.id));
        assert!(!phones.is_dismissed(&usb.id));
        assert_eq!(phones.shown().len(), 1);
        assert_eq!(phones.shown()[0].info.id, usb.id);
    }

    #[test]
    fn restoring_usb_while_mirroring_closed_is_not_rehidden_when_mirroring_reopens() {
        let mut phones = Phones::default();
        let mirroring_open = PhoneInfo {
            id: "iphone-mirroring:default".into(),
            platform: PhonePlatform::IphoneMirroring,
            route: PhoneRoute::IphoneMirroring,
            name: "iPhone Mirroring (My iPhone)".into(),
            serial: "com.apple.ScreenContinuity".into(),
            os_version: None,
            screen_size: (390, 844),
            available: true,
            status_note: None,
            is_physical: true,
        };
        let mirroring_closed = PhoneInfo {
            name: "iPhone Mirroring".into(),
            available: false,
            status_note: Some("Open iPhone Mirroring".into()),
            ..mirroring_open.clone()
        };
        let usb = PhoneInfo {
            id: "ios-usb:udid-1".into(),
            platform: PhonePlatform::IosUsb,
            route: PhoneRoute::IosWda,
            name: "My iPhone".into(),
            serial: "udid-1".into(),
            os_version: Some("18.0".into()),
            screen_size: (1179, 2556),
            available: true,
            status_note: None,
            is_physical: true,
        };

        // Dismiss the active named pair, reload from JSON before restoring (so
        // persisted name maps are exercised end-to-end), close Mirroring, then
        // restore USB and restart again.
        phones.sync(vec![mirroring_open.clone(), usb.clone()]);
        phones.dismiss(&usb.id);
        assert!(phones.is_dismissed(&usb.id));
        assert!(phones.is_dismissed(&mirroring_open.id));

        let saved_dismissed = phones.dismissed_to_json().to_string();
        let mut reloaded_before_restore = Phones::default();
        reloaded_before_restore.load_dismissed_json(&saved_dismissed);
        reloaded_before_restore.sync(vec![mirroring_closed.clone(), usb.clone()]);
        assert!(reloaded_before_restore.restore(&usb.id));
        assert!(!reloaded_before_restore.is_dismissed(&usb.id));
        assert!(!reloaded_before_restore.is_dismissed(&mirroring_open.id));
        assert_eq!(reloaded_before_restore.shown().len(), 1);

        let saved_after_restore = reloaded_before_restore.dismissed_to_json().to_string();
        let mut restarted_after_restore = Phones::default();
        restarted_after_restore.load_dismissed_json(&saved_after_restore);
        restarted_after_restore.sync(vec![mirroring_open.clone(), usb.clone()]);
        assert!(!restarted_after_restore.is_dismissed(&usb.id));
        assert!(!restarted_after_restore.is_dismissed(&mirroring_open.id));
        assert_eq!(restarted_after_restore.shown().len(), 1);

        // Legacy array JSON (both IDs without saved names): even if USB is
        // backfilled first while Mirroring is closed and saved across a restart,
        // Mirroring keeps its pending legacy backfill marker so opening
        // Mirroring later backfills its name and closing + restoring USB clears
        // both transports cleanly.
        let mut legacy = Phones::default();
        legacy.load_dismissed_json(&serde_json::json!([mirroring_open.id, usb.id]).to_string());
        legacy.sync(vec![mirroring_closed.clone(), usb.clone()]);
        let legacy_partial = legacy.dismissed_to_json().to_string();
        let mut legacy_mid = Phones::default();
        legacy_mid.load_dismissed_json(&legacy_partial);
        legacy_mid.sync(vec![mirroring_open.clone(), usb.clone()]);
        legacy_mid.sync(vec![mirroring_closed.clone(), usb.clone()]);
        assert!(legacy_mid.restore(&usb.id));
        assert!(!legacy_mid.is_dismissed(&mirroring_open.id));
        let legacy_saved = legacy_mid.dismissed_to_json().to_string();
        let mut legacy_restarted = Phones::default();
        legacy_restarted.load_dismissed_json(&legacy_saved);
        legacy_restarted.sync(vec![mirroring_open.clone(), usb.clone()]);
        assert!(!legacy_restarted.is_dismissed(&usb.id));
        assert!(!legacy_restarted.is_dismissed(&mirroring_open.id));
        assert_eq!(legacy_restarted.shown().len(), 1);

        // Two USB iPhones sharing the same name with Mirroring closed: restoring
        // one USB iPhone must NOT clear a saved Mirroring dismissal (ambiguous).
        // Even if the second USB iPhone later disconnects and Mirroring reopens
        // (across a restart), the explicit USB restore must NOT be undone, and
        // Mirroring remains separately restorable in Add Device.
        let mut dup_usb = usb.clone();
        dup_usb.id = "ios-usb:udid-2".into();
        dup_usb.serial = "udid-2".into();
        let mut ambiguous = Phones::default();
        ambiguous.sync(vec![mirroring_open.clone()]);
        ambiguous.dismiss(&mirroring_open.id);
        ambiguous.sync(vec![mirroring_closed.clone(), usb.clone(), dup_usb.clone()]);
        ambiguous.dismiss(&usb.id);
        // While both usb and mirroring are dismissed and dup_usb is visible,
        // Add Device must list both usb and mirroring separately (never hide
        // mirroring by deduplicating only the dismissed subset).
        ambiguous.sync(vec![mirroring_open.clone(), usb.clone(), dup_usb.clone()]);
        let shown_dismissed_ids: Vec<&str> = ambiguous
            .dismissed_shown()
            .iter()
            .map(|p| p.info.id.as_str())
            .collect();
        assert!(shown_dismissed_ids.contains(&usb.id.as_str()));
        assert!(shown_dismissed_ids.contains(&mirroring_open.id.as_str()));
        ambiguous.sync(vec![mirroring_closed.clone(), usb.clone(), dup_usb.clone()]);
        assert!(ambiguous.restore(&usb.id));
        assert!(ambiguous.is_dismissed(&mirroring_open.id));
        let amb_saved = ambiguous.dismissed_to_json().to_string();
        let mut amb_restarted = Phones::default();
        amb_restarted.load_dismissed_json(&amb_saved);
        amb_restarted.sync(vec![mirroring_open.clone(), usb.clone()]);
        assert!(!amb_restarted.is_dismissed(&usb.id));
        assert!(amb_restarted.is_dismissed(&mirroring_open.id));
        assert_eq!(amb_restarted.shown().len(), 1);
        assert_eq!(amb_restarted.shown()[0].info.id, usb.id);
        assert_eq!(amb_restarted.dismissed_shown().len(), 1);
        assert_eq!(
            amb_restarted.dismissed_shown()[0].info.id,
            mirroring_open.id
        );

        // If Mirroring is dismissed AFTER usb was restored (while usb is
        // unplugged), reconnecting usb later DOES propagate the newer dismissal.
        let mut newer_dismiss = Phones::default();
        newer_dismiss.sync(vec![usb.clone()]);
        newer_dismiss.dismiss(&usb.id);
        assert!(newer_dismiss.restore(&usb.id));
        newer_dismiss.sync(vec![mirroring_open.clone()]);
        newer_dismiss.dismiss(&mirroring_open.id);
        newer_dismiss.sync(vec![mirroring_open.clone(), usb.clone()]);
        assert!(newer_dismiss.is_dismissed(&usb.id));

        // Reverse ambiguity: one offline dismissed USB phone plus two connected
        // same-name USB phones. Restoring Mirroring must NOT clear the offline
        // USB dismissal.
        let mut dup_usb_3 = usb.clone();
        dup_usb_3.id = "ios-usb:udid-3".into();
        dup_usb_3.serial = "udid-3".into();
        let mut rev_amb = Phones::default();
        rev_amb.sync(vec![usb.clone()]);
        rev_amb.dismiss(&usb.id);
        rev_amb.sync(vec![
            mirroring_open.clone(),
            dup_usb.clone(),
            dup_usb_3.clone(),
        ]);
        rev_amb.dismiss(&mirroring_open.id);
        assert!(rev_amb.restore(&mirroring_open.id));
        assert!(rev_amb.is_dismissed(&usb.id));
        assert!(!rev_amb.is_dismissed(&mirroring_open.id));
        // If the extra connected USB phones unplug and the offline dismissed
        // USB phone reconnects, the explicitly restored Mirroring stays visible.
        rev_amb.sync(vec![mirroring_open.clone(), usb.clone()]);
        assert!(!rev_amb.is_dismissed(&mirroring_open.id));
        assert!(rev_amb.is_dismissed(&usb.id));

        // Switching iPhone Mirroring between two distinct iPhones (same shared
        // Mirroring ID): restoring Mirroring while it shows iPhone A must NOT
        // suppress dismissal propagation when Mirroring later shows dismissed
        // USB iPhone B, and dismissing Mirroring for iPhone A must NOT hide B.
        let mirroring_a = PhoneInfo {
            name: "iPhone Mirroring (Phone A)".into(),
            ..mirroring_open.clone()
        };
        let mirroring_b = PhoneInfo {
            name: "iPhone Mirroring (Phone B)".into(),
            ..mirroring_open.clone()
        };
        let usb_b = PhoneInfo {
            id: "ios-usb:udid-b".into(),
            name: "Phone B".into(),
            serial: "udid-b".into(),
            ..usb.clone()
        };
        let mut switched = Phones::default();
        switched.sync(vec![usb_b.clone()]);
        switched.dismiss(&usb_b.id);
        switched.sync(vec![mirroring_a.clone()]);
        switched.dismiss(&mirroring_a.id);
        assert!(switched.restore(&mirroring_a.id));
        let switched_saved = switched.dismissed_to_json().to_string();
        let mut switched_reloaded = Phones::default();
        switched_reloaded.load_dismissed_json(&switched_saved);
        switched_reloaded.sync(vec![mirroring_b.clone(), usb_b.clone()]);
        assert!(switched_reloaded.is_dismissed(&usb_b.id));
        assert!(switched_reloaded.is_dismissed(&mirroring_b.id));
        assert!(switched_reloaded.shown().is_empty());

        // Dismissing Mirroring while it shows Phone A must not later dismiss
        // unrelated USB Phone B if Mirroring switches to Phone B.
        let mut cross_hide = Phones::default();
        cross_hide.sync(vec![mirroring_a.clone()]);
        cross_hide.dismiss(&mirroring_open.id);
        cross_hide.sync(vec![mirroring_b.clone(), usb_b.clone()]);
        assert!(!cross_hide.is_dismissed(&usb_b.id));
        assert_eq!(cross_hide.shown().len(), 1);
        assert_eq!(cross_hide.shown()[0].info.id, usb_b.id);

        // Restoring USB A while Mirroring currently displays Phone B (and USB B
        // is unplugged) must record a Mirroring restore only for Phone A, never
        // for Phone B — so reconnecting USB B (even across restart) still hides
        // Mirroring B.
        let usb_a = PhoneInfo {
            id: "ios-usb:udid-a".into(),
            name: "Phone A".into(),
            serial: "udid-a".into(),
            ..usb.clone()
        };
        let mut live_b_restore = Phones::default();
        live_b_restore.sync(vec![mirroring_a, usb_a.clone()]);
        live_b_restore.dismiss(&usb_a.id);
        live_b_restore.sync(vec![usb_b.clone()]);
        live_b_restore.dismiss(&usb_b.id);
        live_b_restore.sync(vec![mirroring_b.clone(), usb_a.clone()]);
        assert!(live_b_restore.restore(&usb_a.id));
        let saved_live_b = live_b_restore.dismissed_to_json().to_string();
        let mut restarted_live_b = Phones::default();
        restarted_live_b.load_dismissed_json(&saved_live_b);
        restarted_live_b.sync(vec![mirroring_b.clone(), usb_b.clone()]);
        assert!(restarted_live_b.is_dismissed(&usb_b.id));
        assert!(restarted_live_b.is_dismissed(&mirroring_b.id));
        assert!(restarted_live_b.shown().is_empty());

        // Dismissing an open Mirroring window with a generic placeholder title
        // ("iPhone Mirroring") must NOT backfill a name later and hide USB B
        // once Mirroring starts reporting Phone B's title.
        let mirroring_generic_open = PhoneInfo {
            name: "iPhone Mirroring".into(),
            available: true,
            status_note: None,
            ..mirroring_open.clone()
        };
        let mut generic_open = Phones::default();
        generic_open.sync(vec![mirroring_generic_open]);
        generic_open.dismiss(&mirroring_open.id);
        generic_open.sync(vec![mirroring_b, usb_b.clone()]);
        assert!(generic_open.is_dismissed(&mirroring_open.id));
        assert!(!generic_open.is_dismissed(&usb_b.id));
        assert_eq!(generic_open.shown().len(), 1);
        assert_eq!(generic_open.shown()[0].info.id, usb_b.id);

        // By contrast, a genuine persisted Mirroring dismissal (made while USB
        // was unplugged) MUST stay dismissed across restart when the first scan
        // sees both transports together.
        let mut dismissed_mirroring_only = Phones::default();
        dismissed_mirroring_only.sync(vec![mirroring_open.clone()]);
        dismissed_mirroring_only.dismiss(&mirroring_open.id);
        let saved_genuine = dismissed_mirroring_only.dismissed_to_json().to_string();
        let mut restarted_genuine = Phones::default();
        restarted_genuine.load_dismissed_json(&saved_genuine);
        restarted_genuine.sync(vec![mirroring_open.clone(), usb.clone()]);
        assert!(restarted_genuine.is_dismissed(&mirroring_open.id));
        assert!(restarted_genuine.is_dismissed(&usb.id));
        assert!(restarted_genuine.shown().is_empty());

        // Symmetric case with reload between dismiss and restore: dismissing
        // the active pair, reloading, unplugging USB, restoring Mirroring, and
        // restarting keeps both transports visible.
        let mut symmetric = Phones::default();
        symmetric.sync(vec![mirroring_open.clone(), usb.clone()]);
        symmetric.dismiss(&mirroring_open.id);
        let sym_dismissed = symmetric.dismissed_to_json().to_string();
        let mut sym_reloaded = Phones::default();
        sym_reloaded.load_dismissed_json(&sym_dismissed);
        sym_reloaded.sync(vec![mirroring_open.clone()]);
        assert!(sym_reloaded.restore(&mirroring_open.id));
        let saved_sym = sym_reloaded.dismissed_to_json().to_string();
        let mut restarted_sym = Phones::default();
        restarted_sym.load_dismissed_json(&saved_sym);
        restarted_sym.sync(vec![mirroring_open.clone(), usb.clone()]);
        assert!(!restarted_sym.is_dismissed(&mirroring_open.id));
        assert!(!restarted_sym.is_dismissed(&usb.id));
        assert_eq!(restarted_sym.shown().len(), 1);

        // A same-named USB iPad (`iPadOS`) must never be paired or hidden with
        // an iPhone Mirroring dismissal.
        let mut with_ipad = Phones::default();
        let ipad = PhoneInfo {
            id: "ios-usb:ipad-1".into(),
            platform: PhonePlatform::IosUsb,
            route: PhoneRoute::IosWda,
            name: "My iPhone".into(),
            serial: "ipad-1".into(),
            os_version: Some("iPadOS 18.0".into()),
            screen_size: (1668, 2388),
            available: true,
            status_note: None,
            is_physical: true,
        };
        with_ipad.sync(vec![mirroring_open.clone()]);
        with_ipad.dismiss(&mirroring_open.id);
        with_ipad.sync(vec![mirroring_open, ipad.clone()]);
        assert!(!with_ipad.is_dismissed(&ipad.id));
        assert_eq!(with_ipad.shown().len(), 1);
        assert_eq!(with_ipad.shown()[0].info.id, ipad.id);
    }

    #[test]
    fn phone_attachment_persists_and_clears_negotiation_intent() {
        let mut phones = Phones::default();
        let info = PhoneInfo {
            id: "android:emu-5554".into(),
            platform: PhonePlatform::Android,
            route: PhoneRoute::Adb,
            name: "Pixel".into(),
            serial: "emu-5554".into(),
            os_version: Some("15".into()),
            screen_size: (1080, 2400),
            available: true,
            status_note: None,
            is_physical: false,
        };
        phones.sync(vec![info.clone()]);
        let o1 = Owner {
            session_key: "s1".into(),
            client: "Codex".into(),
            title: "Run".into(),
            connection: 1,
        };
        phones.attach(&info.id, o1.clone(), None).unwrap();
        phones.set_intent(&info.id, Some("login check".into()), Some(15));
        let p = phones.get(&info.id).unwrap();
        assert_eq!(p.purpose.as_deref(), Some("login check"));
        assert_eq!(p.expect_secs, Some(15));
        let j = p.to_json();
        assert_eq!(j["route"], "adb");
        assert_eq!(j["attachedTo"]["purpose"], "login check");
        assert_eq!(j["attachedTo"]["expectSeconds"], 15);

        // Same-session reattach preserves prior intent if not overwritten.
        phones.attach(&info.id, o1, None).unwrap();
        let p = phones.get(&info.id).unwrap();
        assert_eq!(p.purpose.as_deref(), Some("login check"));
        assert_eq!(p.expect_secs, Some(15));

        // New session clears previous session's intent.
        let o2 = Owner {
            session_key: "s2".into(),
            client: "Claude".into(),
            title: "Next".into(),
            connection: 2,
        };
        phones.attach(&info.id, o2, None).unwrap();
        let p = phones.get(&info.id).unwrap();
        assert_eq!(p.purpose, None);
        assert_eq!(p.expect_secs, None);

        // Detach also clears intent.
        phones.set_intent(&info.id, Some("tap".into()), Some(5));
        phones.detach(&info.id, false);
        let p = phones.get(&info.id).unwrap();
        assert_eq!(p.purpose, None);
        assert_eq!(p.expect_secs, None);
    }

    #[test]
    fn adb_selection_prefers_env_then_system_then_bundled_then_dev() {
        let all = [
            (AdbSource::Bundled, Some("/app/Contents/MacOS/adb")),
            (AdbSource::System, Some("/opt/homebrew/bin/adb")),
            (AdbSource::DevTarget, Some("/repo/target/adb")),
            (AdbSource::Env, Some("/custom/adb")),
        ];
        assert_eq!(
            select_adb_candidate(&all),
            Some((AdbSource::Env, &"/custom/adb"))
        );

        let system_and_bundled = [
            (AdbSource::Env, None),
            (AdbSource::Bundled, Some("/app/Contents/MacOS/adb")),
            (AdbSource::System, Some("/opt/homebrew/bin/adb")),
        ];
        assert_eq!(
            select_adb_candidate(&system_and_bundled),
            Some((AdbSource::System, &"/opt/homebrew/bin/adb"))
        );

        let bundled_only = [
            (AdbSource::Env, None),
            (AdbSource::System, None),
            (AdbSource::Bundled, Some("/app/Contents/MacOS/adb")),
            (AdbSource::DevTarget, Some("/repo/target/adb")),
        ];
        assert_eq!(
            select_adb_candidate(&bundled_only),
            Some((AdbSource::Bundled, &"/app/Contents/MacOS/adb"))
        );
    }

    #[test]
    fn android_setup_classifies_unauthorized_offline_and_other() {
        assert_eq!(
            classify_android_setup(Some(
                "Unlock the Android device and accept the USB debugging prompt."
            )),
            AndroidSetupKind::Unauthorized
        );
        assert_eq!(
            classify_android_setup(Some(
                "Android device is offline; reconnect USB or restart adb."
            )),
            AndroidSetupKind::Offline
        );
        assert_eq!(classify_android_setup(None), AndroidSetupKind::Other);
    }

    #[test]
    fn sync_with_grace_holds_transient_misses_and_evicts_on_limit() {
        let mut phones = Phones::default();
        let info = PhoneInfo {
            id: android_id("SER1"),
            platform: PhonePlatform::Android,
            route: PhoneRoute::Adb,
            name: "Pixel".into(),
            serial: "SER1".into(),
            os_version: Some("15".into()),
            screen_size: (1080, 2400),
            available: true,
            status_note: None,
            is_physical: true,
        };
        assert!(phones.sync_with_grace(vec![info.clone()], 3).is_empty());
        assert!(
            phones
                .attach(&info.id, owner("sess-1", "Claude", 1), None)
                .is_ok()
        );
        assert!(phones.begin_takeover(&info.id));

        // Miss #1 and #2: preserved with available=false, owner & takeover intact.
        assert!(phones.sync_with_grace(vec![], 3).is_empty());
        let s1 = phones.get(&info.id).expect("kept on miss 1");
        assert!(!s1.info.available);
        assert!(s1.is_live());
        assert!(s1.takeover);

        assert!(phones.sync_with_grace(vec![], 3).is_empty());
        let s2 = phones.get(&info.id).expect("kept on miss 2");
        assert!(!s2.info.available);
        assert!(s2.is_live());

        // Recovery before miss #3 restores availability and resets miss counter.
        assert!(phones.sync_with_grace(vec![info.clone()], 3).is_empty());
        let recovered = phones.get(&info.id).expect("recovered");
        assert!(recovered.info.available);
        assert!(recovered.info.status_note.is_none());
        assert!(recovered.is_live());
        assert!(recovered.takeover);

        // Fresh 3 consecutive misses now evict on the 3rd miss.
        assert!(phones.sync_with_grace(vec![], 3).is_empty());
        assert!(phones.sync_with_grace(vec![], 3).is_empty());
        assert_eq!(phones.sync_with_grace(vec![], 3), vec![info.id.clone()]);
        assert!(phones.get(&info.id).is_none());
    }

    #[test]
    fn sync_with_grace_evicts_dismissed_phone_immediately_when_absent() {
        let mut phones = Phones::default();
        let info = PhoneInfo {
            id: ios_usb_id("UDID-1"),
            platform: PhonePlatform::IosUsb,
            route: PhoneRoute::IosWda,
            name: "iPhone".into(),
            serial: "UDID-1".into(),
            os_version: Some("18.2".into()),
            screen_size: (1179, 2556),
            available: true,
            status_note: None,
            is_physical: true,
        };
        phones.sync_with_grace(vec![info.clone()], 3);
        phones.dismiss(&info.id);
        assert_eq!(phones.sync_with_grace(vec![], 3), vec![info.id.clone()]);
        assert!(phones.get(&info.id).is_none());
    }

    #[test]
    fn adb_resolution_warning_flags_broken_bundle_and_env_override() {
        assert!(is_app_bundle_exe_path(
            "/Applications/Agent Screen.app/Contents/MacOS/AgentScreen"
        ));
        assert!(!is_app_bundle_exe_path(
            "/Users/dev/repo/target/debug/AgentScreen"
        ));

        assert_eq!(
            adb_resolution_warning(None, None, Some((AdbSource::Bundled, "/app/adb"))),
            None
        );

        let bundle_fallback = adb_resolution_warning(
            None,
            Some((
                "/Applications/Agent Screen.app/Contents/MacOS/adb",
                "not found",
            )),
            Some((AdbSource::System, "/opt/homebrew/bin/adb")),
        )
        .expect("missing bundled adb must warn");
        assert!(bundle_fallback.contains("bundled adb"));
        assert!(bundle_fallback.contains("not found"));
        assert!(bundle_fallback.contains("falling back to system adb"));
        assert!(bundle_fallback.contains("/opt/homebrew/bin/adb"));

        let env_and_none = adb_resolution_warning(Some(("/bad/adb", "not executable")), None, None)
            .expect("invalid ADB override must warn");
        assert!(env_and_none.contains("ADB override"));
        assert!(env_and_none.contains("no working adb binary found"));
    }

    #[test]
    fn adb_error_classifiers_detect_version_mismatch_transport_and_disconnect() {
        assert_eq!(
            adb_server_version_mismatch_line(
                "",
                "adb server version (40) doesn't match this client (41); killing...\n* daemon started successfully\n"
            )
            .as_deref(),
            Some("adb server version (40) doesn't match this client (41); killing...")
        );
        assert_eq!(
            adb_server_version_mismatch_line("List of devices attached\n", ""),
            None
        );

        for err in [
            "adb timed out after 8s",
            "error: device 'SER1' not found",
            "error: device offline",
            "error: device unauthorized.",
            "failed to start adb: Permission denied",
            "cannot connect to daemon at tcp:5037: Connection refused",
        ] {
            assert!(
                is_adb_transport_error(err),
                "expected transport error: {err}"
            );
        }
        for non_transport in [
            "android screencap did not return a valid PNG",
            "ERROR: could not get idle state.",
            "uiautomator: not found",
        ] {
            assert!(
                !is_adb_transport_error(non_transport),
                "unexpected transport classification: {non_transport}"
            );
        }

        assert!(is_adb_not_connected_error(
            "error: no such device '10.0.0.2:5555'"
        ));
        assert!(!is_adb_not_connected_error("adb timed out after 5s"));
    }
}
