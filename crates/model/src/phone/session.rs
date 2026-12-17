//! A connected phone's live control state, and the rules that pick a phone
//! for an agent and pair the iPhone Mirroring and USB entries of one iPhone.

use crate::model::Owner;
use crate::phone::PhoneId;
use crate::phone::PhoneInfo;
use crate::phone::PhonePlatform;
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeSet;
use serde_json::Value;
use serde_json::json;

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
    pub(super) attempts: super::attachment::Attempts,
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
            attempts: super::attachment::Attempts::default(),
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

    pub fn held_by(&self, session_key: &str, connection: u64) -> bool {
        self.owner.as_ref().is_some_and(|owner| {
            super::owner_matches(
                &owner.session_key,
                owner.connection,
                session_key,
                connection,
            )
        })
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

/// Pick the phone `use_display` with `phone` names: its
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
/// `WebDriverAgent` answers, else iPhone Mirroring while its window is open,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone::PhoneRoute;
    use crate::phone::test_support::mirroring;
    use crate::phone::test_support::registry;
    use crate::phone::test_support::session;
    use crate::phone::test_support::shown_ids;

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
}
