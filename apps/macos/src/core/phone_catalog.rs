use super::Core;
use crate::phone::hub::Discovery;
use agent_screen_model::phone::{PhoneId, PhoneInfo, PhoneRoute};
use agent_screen_store::{Record, Scope, Sealed};
use gpui::Context;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
struct Added(BTreeMap<PhoneId, Choice>);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Choice {
    name: String,
    hardware: Option<String>,
    routes: BTreeSet<String>,
}

impl Record for Added {
    const KEY: &'static str = "added-phones";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }
    fn encode(&self) -> String {
        serde_json::json!(self).to_string()
    }
}

/// A phone a request offers, as it was when the agent asked: its card names
/// this device, and only this device gets the approval.
#[derive(Clone)]
pub(crate) struct Asked {
    pub(crate) info: PhoneInfo,
    identity: Option<String>,
}

/// Whether `now` can be the device at `id` that `before` was read from. A
/// device not read before is known by its USB serial, which Android also
/// reports as its hardware serial.
fn same_device(id: &str, before: Option<&String>, now: Option<&String>) -> bool {
    match (before, now) {
        (None, Some(now)) => id.strip_prefix("android:") == now.strip_prefix("hardware:"),
        _ => before == now,
    }
}

#[derive(Default)]
pub(crate) struct Catalog {
    added: Added,
    pub(crate) found: BTreeMap<PhoneId, PhoneInfo>,
    hardware: BTreeMap<PhoneId, String>,
    /// Phones whose identity the latest scan read.
    identified: BTreeSet<PhoneId>,
    mirror: Option<(PhoneId, PhoneId)>,
    pub(crate) lookups: BTreeMap<u64, Vec<Asked>>,
    pub(crate) network: bool,
    pub(crate) generation: u64,
    pub(crate) save_failed: bool,
}

impl Catalog {
    pub(super) fn load() -> Self {
        let mut catalog = Self::default();
        if let Sealed::Good(added) =
            crate::state::store().get_sealed::<Added>(crate::state::sealer())
        {
            let mut added = added;
            added.0.retain(|_, choice| {
                !choice
                    .hardware
                    .as_deref()
                    .is_some_and(|key| key.starts_with("hardware:connection:"))
            });
            catalog.hardware = added
                .0
                .iter()
                .flat_map(|(id, choice)| {
                    choice
                        .routes
                        .iter()
                        .chain([id])
                        .filter_map(|key| Some((key.clone(), choice.hardware.clone()?)))
                })
                .collect();
            catalog.added = added;
        }
        catalog
    }

    fn save(&mut self) {
        let mut saved = self.added.clone();
        saved
            .0
            .retain(|id, _| !id.starts_with("ios-mirror:") && !crate::phone::is_test_phone(id));
        let store = crate::state::store();
        self.save_failed = !store.put_sealed(&saved, crate::state::sealer());
        if self.save_failed {
            store.void_seal::<Added>(crate::state::sealer());
        }
    }

    pub(crate) fn allows(&self, id: &str) -> bool {
        self.selected(id) || crate::phone::is_test_phone(id)
    }

    pub(crate) fn selected(&self, id: &str) -> bool {
        self.added.0.contains_key(id)
    }

    pub(crate) fn tracking(&self) -> bool {
        !self.added.0.is_empty()
    }

    pub(crate) fn scan(&self, local: bool, network: bool) -> crate::phone::hub::Scan {
        // A request on screen names a phone the user has yet to add.
        let local = local || !self.lookups.is_empty();
        // A look for devices also checks the other ways to reach added ones.
        let known = self.added.0.values().filter(|_| local);
        let known = known.flat_map(|choice| choice.routes.iter().cloned());
        crate::phone::hub::Scan {
            selected: self
                .added
                .0
                .keys()
                .cloned()
                .chain(self.mirror.iter().map(|(mir, _)| mir.clone()))
                .chain(known)
                .collect(),
            local,
            network,
        }
    }

    pub(crate) fn added(&self) -> impl Iterator<Item = (&PhoneId, &str)> {
        self.added
            .0
            .iter()
            .map(|(id, choice)| (id, choice.name.as_str()))
    }

    pub(crate) fn name(&self, id: &str) -> Option<&str> {
        let added = self.added.0.get(id).map(|choice| &choice.name);
        let found = || self.found.get(id).map(|p| &p.name);
        added.or_else(found).map(String::as_str)
    }

    pub(crate) fn group<'a>(&'a self, id: &'a str) -> &'a str {
        if let Some((mir, usb)) = &self.mirror
            && mir == id
        {
            return usb;
        }
        self.hardware.get(id).map_or(id, String::as_str)
    }

    pub(crate) fn linked(&self) -> Option<(&str, &str)> {
        self.mirror
            .as_ref()
            .map(|(mir, usb)| (mir.as_str(), usb.as_str()))
    }

    pub(crate) fn related(&self, id: &str) -> Vec<PhoneId> {
        let group = self.group(id);
        self.found
            .keys()
            .chain(self.added.0.keys())
            .chain(self.hardware.keys())
            .filter(|other| self.group(other) == group)
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub(crate) fn active_for(&self, id: &str) -> Option<&PhoneId> {
        self.added
            .0
            .keys()
            .find(|key| self.group(key) == self.group(id))
    }

    pub(crate) fn candidates(&self) -> Vec<&PhoneInfo> {
        let mut groups = BTreeMap::new();
        for p in self.found.values() {
            if p.route == PhoneRoute::Synthetic || self.active_for(&p.id).is_some() {
                continue;
            }
            let slot = groups.entry(self.group(&p.id)).or_insert(p);
            if (
                !p.available,
                p.route == PhoneRoute::AdbEndpoint,
                p.serial.contains(':'),
            ) < (
                !slot.available,
                slot.route == PhoneRoute::AdbEndpoint,
                slot.serial.contains(':'),
            ) {
                *slot = p;
            }
        }
        groups.into_values().collect()
    }

    fn update(&mut self, scan: Discovery) -> Vec<PhoneId> {
        let mut revoked = Vec::new();
        self.found = scan
            .devices
            .into_iter()
            .map(|p| (p.id.clone(), p))
            .collect();
        self.hardware.retain(|id, _| {
            self.added.0.contains_key(id)
                || self.added.0.values().any(|entry| entry.routes.contains(id))
        });
        for p in self.found.values_mut() {
            if requires_serial(p) && !scan.hardware.contains_key(&p.id) {
                p.available = false;
                p.status_note.get_or_insert_with(|| {
                    "Cannot confirm Android identity. Enable USB debugging and reconnect."
                        .to_owned()
                });
                // Another device may answer at an added address.
                if let Some(choice) = self.added.0.get(&p.id) {
                    p.name.clone_from(&choice.name);
                    p.os_version = None;
                    p.screen_size = (0, 0);
                }
            }
        }
        self.identified = scan.hardware.keys().cloned().collect();
        for (id, serial) in scan.hardware {
            self.hardware.insert(id, format!("hardware:{serial}"));
        }
        if let Some((mir, _)) = &self.mirror
            && !self.found.contains_key(mir)
        {
            self.mirror = None;
        }
        for (id, choice) in &self.added.0 {
            if id.starts_with("ios-mirror:") && !self.found.contains_key(id)
                || !same_device(id, choice.hardware.as_ref(), self.hardware.get(id))
            {
                revoked.push(id.clone());
            }
        }
        let mut owned = BTreeSet::new();
        for (id, choice) in &mut self.added.0 {
            if revoked.contains(id) {
                continue;
            }
            if let Some(key) = self.hardware.get(id) {
                if !owned.insert(key.clone()) {
                    revoked.push(id.clone());
                    continue;
                }
                choice.hardware = Some(key.clone());
                choice.routes = self
                    .hardware
                    .iter()
                    .filter_map(|(route, hardware)| (hardware == key).then_some(route.clone()))
                    .collect();
            }
        }
        for id in &revoked {
            self.added.0.remove(id);
        }
        revoked
    }

    pub(crate) fn asked(&self, info: &PhoneInfo) -> Asked {
        Asked {
            info: info.clone(),
            identity: self.hardware.get(&info.id).cloned(),
        }
    }

    /// Whether the device the agent asked for still answers at its address.
    pub(crate) fn still(&self, asked: &Asked) -> bool {
        let now = self.hardware.get(&asked.info.id);
        same_device(&asked.info.id, asked.identity.as_ref(), now)
    }

    /// Whether the latest scan read which device answers as `id`. Only
    /// Android devices can take each other's place there.
    pub(crate) fn recognized(&self, id: &str) -> bool {
        let known = self.added.0.get(id).and_then(|c| c.hardware.as_ref());
        let android = self
            .found
            .get(id)
            .is_some_and(|p| matches!(p.route, PhoneRoute::Adb | PhoneRoute::AdbEndpoint));
        self.identified.contains(id) || (known.is_none() && !android)
    }

    /// Requests that offer a phone whose address another device now answers.
    fn replaced(&self) -> Vec<u64> {
        let other =
            |asked: &Asked| self.hardware.contains_key(&asked.info.id) && !self.still(asked);
        self.lookups
            .iter()
            .filter(|(_, asked)| asked.iter().any(other))
            .map(|(req, _)| *req)
            .collect()
    }

    pub(crate) fn can_select(&self, info: &PhoneInfo) -> bool {
        !requires_serial(info) || (info.available && self.hardware.contains_key(&info.id))
    }

    fn select(&mut self, id: &str) -> bool {
        let Some(info) = self.found.get(id) else {
            return false;
        };
        if self.active_for(id).is_some() || !self.can_select(info) {
            return false;
        }
        self.added.0.insert(
            id.to_owned(),
            Choice {
                name: info.name.clone(),
                hardware: self.hardware.get(id).cloned(),
                routes: self
                    .related(id)
                    .into_iter()
                    .filter(|k| k.starts_with("android:"))
                    .collect(),
            },
        );
        self.generation += 1;
        true
    }
}

fn requires_serial(info: &PhoneInfo) -> bool {
    matches!(info.route, PhoneRoute::Adb | PhoneRoute::AdbEndpoint)
        && (!info.is_physical
            || info.serial.contains(':')
            || info.serial.contains("_adb-tls-")
            || info.route == PhoneRoute::AdbEndpoint)
}

impl Core {
    fn revoke_route(&mut self, id: &str, cx: &mut Context<Self>) {
        self.catalog.generation += 1;
        self.catalog.added.0.remove(id);
        let pending: Vec<_> = self
            .phones
            .requests
            .iter()
            .filter(|req| {
                req.phone_id == id
                    || self
                        .catalog
                        .lookups
                        .get(&req.id)
                        .is_some_and(|asked| asked.iter().any(|a| a.info.id == id))
            })
            .map(|req| req.id)
            .collect();
        for req in pending {
            self.cancel_phone_access(req, cx);
        }
        self.disconnect_phone(id, true, cx);
        self.wake_phone_control(id, &serde_json::json!({"event":"disconnectedByUser"}));
        self.phone_streams.update(cx, |s, _| s.drop_phone(id));
        self.phones.devices.remove(id);
        self.phones.retire_handle(id);
        crate::phone::disconnected(id);
        cx.notify();
    }

    pub(crate) fn choose_route(
        &mut self,
        id: &str,
        replace: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self
            .catalog
            .found
            .get(id)
            .is_some_and(|p| self.catalog.can_select(p))
            || self.catalog.active_for(id).map(String::as_str) != replace
        {
            return false;
        }
        if let Some(old) = replace {
            if old == id {
                return false;
            }
            self.revoke_route(old, cx);
            self.phones.kept.insert(id.to_owned());
        }
        if !self.catalog.select(id) {
            return false;
        }
        self.catalog.save();
        self.sync_selected(3, cx);
        true
    }

    /// Add the phone an agent's request names, or return the connection the
    /// user already added for it while the request waited.
    pub(super) fn add_requested(&mut self, id: &str, cx: &mut Context<Self>) -> Option<PhoneId> {
        if let Some(active) = self.catalog.active_for(id) {
            return Some(active.clone());
        }
        self.choose_route(id, None, cx).then(|| id.to_owned())
    }

    pub(crate) fn remove_device(&mut self, id: &str, cx: &mut Context<Self>) -> Vec<String> {
        let related = self.catalog.related(id);
        for key in &related {
            self.revoke_route(key, cx);
        }
        if self
            .catalog
            .linked()
            .is_some_and(|(mir, _)| related.iter().any(|k| k == mir))
        {
            self.catalog.mirror = None;
        }
        self.catalog.save();
        related
    }

    pub(crate) fn link_mirror(&mut self, mir: &str, usb: Option<&str>, cx: &mut Context<Self>) {
        if !mir.starts_with("ios-mirror:") || !self.catalog.found.contains_key(mir) {
            return;
        }
        if let Some(id) = usb
            && (!id.starts_with("ios-usb:") || !self.catalog.found.contains_key(id))
        {
            return;
        }
        if self.catalog.selected(mir) {
            self.revoke_route(mir, cx);
        }
        self.catalog.mirror = usb.map(|id| (mir.to_owned(), id.to_owned()));
        self.catalog.generation += 1;
        cx.notify();
    }

    pub(crate) fn sync_phones_with_grace(
        &mut self,
        scan: Discovery,
        misses: u8,
        cx: &mut Context<Self>,
    ) -> Vec<PhoneId> {
        let before = self.catalog.added.clone();
        let mut gone = self.catalog.update(scan);
        for id in &gone {
            self.revoke_route(id, cx);
        }
        if before != self.catalog.added {
            self.catalog.save();
        }
        for req in self.catalog.replaced() {
            self.cancel_phone_access(req, cx);
        }
        gone.extend(self.sync_selected(misses, cx));
        gone
    }

    pub(super) fn selected_devices(&self) -> Vec<PhoneInfo> {
        self.catalog
            .found
            .values()
            .filter(|p| self.catalog.selected(&p.id) || p.route == PhoneRoute::Synthetic)
            .cloned()
            .collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::phone::{PhonePlatform, android_id};

    fn android(addr: &str) -> PhoneInfo {
        PhoneInfo {
            id: android_id(addr),
            serial: addr.to_owned(),
            platform: PhonePlatform::Android,
            route: PhoneRoute::Adb,
            name: "Pixel 9".into(),
            available: true,
            is_physical: true,
            os_version: None,
            status_note: None,
            screen_size: (720, 1280),
        }
    }
    fn scan(entries: &[(&str, &str)]) -> Discovery {
        Discovery {
            devices: entries.iter().map(|(addr, _)| android(addr)).collect(),
            hardware: entries
                .iter()
                .filter(|(_, key)| !key.is_empty())
                .map(|(addr, key)| (android_id(addr), (*key).to_owned()))
                .collect(),
        }
    }

    #[test]
    fn discovered_does_not_mean_added() {
        let mut catalog = Catalog::default();
        catalog.update(scan(&[("a", ""), ("b", "")]));
        assert_eq!(catalog.candidates().len(), 2);
        assert!(!catalog.tracking());
        assert!(!catalog.selected("android:a"));
        assert!(catalog.select("android:a"));
        assert!(!catalog.selected("android:b"));
        assert_eq!(catalog.candidates().len(), 1);
        assert!(catalog.tracking());
    }

    #[test]
    fn usb_and_two_addresses_share_one_choice_not_its_grant() {
        let mut catalog = Catalog::default();
        catalog.update(scan(&[
            ("usb", "physical"),
            ("192.168.1.4:5555", "physical"),
            ("100.71.1.4:5555", "physical"),
        ]));
        assert_eq!(catalog.candidates().len(), 1);
        assert_eq!(catalog.candidates()[0].id, "android:usb");
        assert!(catalog.select("android:usb"));
        assert!(!catalog.select("android:100.71.1.4:5555"));
        assert_eq!(catalog.related("android:usb").len(), 3);
        catalog.update(scan(&[("100.71.1.4:5555", "physical")]));
        assert!(catalog.selected("android:usb"));
        assert!(!catalog.selected("android:100.71.1.4:5555"));
        assert!(catalog.candidates().is_empty());
        assert_eq!(catalog.related("android:usb").len(), 3);
        assert_eq!(Added::decode(&catalog.added.encode()), Some(catalog.added));
    }

    #[test]
    fn scans_keep_looking_for_a_requested_phone_until_it_is_answered() {
        let mut catalog = Catalog::default();
        assert!(!catalog.scan(false, false).local);
        let asked = catalog.asked(&android("usb"));
        catalog.lookups.insert(7, vec![asked]);
        assert!(catalog.scan(false, false).local);
        catalog.lookups.remove(&7);
        assert!(!catalog.scan(false, false).local);
    }

    #[test]
    fn an_approval_needs_the_device_it_named_to_be_recognized() {
        let mut catalog = Catalog::default();
        catalog.update(scan(&[("usb", "first")]));
        let asked = catalog.asked(&android("usb"));
        assert!(catalog.still(&asked));
        catalog.update(scan(&[("usb", "")]));
        assert!(!catalog.still(&asked));
        catalog.update(scan(&[("usb", "second")]));
        assert!(!catalog.still(&asked));

        catalog.update(scan(&[("usb", "first")]));
        assert!(catalog.select("android:usb") && catalog.recognized("android:usb"));
        catalog.update(scan(&[("usb", "")]));
        assert!(!catalog.recognized("android:usb"));
    }

    #[test]
    fn an_android_phone_never_read_is_not_recognized() {
        let mut catalog = Catalog::default();
        catalog.update(scan(&[("usb", "")]));
        assert!(catalog.select("android:usb"));
        assert!(!catalog.recognized("android:usb"));
        assert!(catalog.recognized("ios-usb:phone"));
    }

    #[test]
    fn a_phone_read_only_after_the_request_must_match_its_usb_serial() {
        for unread in [scan(&[("usb", "")]), scan(&[])] {
            let mut catalog = Catalog::default();
            catalog.update(unread);
            let asked = catalog.asked(&android("usb"));
            catalog.lookups.insert(1, vec![asked.clone()]);
            assert!(catalog.still(&asked) && catalog.replaced().is_empty());
            catalog.update(scan(&[("usb", "usb")]));
            assert!(catalog.still(&asked) && catalog.replaced().is_empty());
            catalog.update(scan(&[("usb", "second")]));
            assert!(!catalog.still(&asked));
            assert_eq!(catalog.replaced(), [1]);
        }
    }

    #[test]
    fn a_phone_added_unread_is_dropped_when_another_answers() {
        for (serial, revoked) in [("usb", vec![]), ("second", vec!["android:usb".to_owned()])] {
            let mut catalog = Catalog::default();
            catalog.update(scan(&[("usb", "")]));
            assert!(catalog.select("android:usb"));
            assert_eq!(catalog.update(scan(&[("usb", serial)])), revoked);
            assert_eq!(catalog.selected("android:usb"), revoked.is_empty());
        }
    }

    #[test]
    fn an_unidentified_device_at_an_added_address_stays_unnamed() {
        let addr = "192.168.0.2:5555";
        let id = android_id(addr);
        let mut catalog = Catalog::default();
        catalog.update(scan(&[(addr, "first")]));
        assert!(catalog.select(&id));
        let mut other = scan(&[(addr, "")]);
        other.devices[0].name = "Private Tablet".into();
        other.devices[0].os_version = Some("Android 99".into());
        assert!(catalog.update(other).is_empty());
        let shown = &catalog.found[&id];
        assert_eq!((shown.name.as_str(), shown.available), ("Pixel 9", false));
        assert_eq!(shown.os_version, None);
    }

    #[test]
    fn another_device_at_the_address_voids_a_waiting_request() {
        let mut catalog = Catalog::default();
        catalog.update(scan(&[("usb", "first"), ("other", "kept")]));
        for (req, addr) in [(1, "usb"), (2, "other")] {
            let asked = catalog.asked(&android(addr));
            catalog.lookups.insert(req, vec![asked]);
        }
        catalog.update(scan(&[("other", "kept")]));
        assert!(catalog.replaced().is_empty());
        catalog.update(scan(&[("usb", "second"), ("other", "kept")]));
        assert_eq!(catalog.replaced(), [1]);
    }

    #[test]
    fn another_emulator_on_a_reused_port_gets_no_access() {
        let emulator = |avd: &str| {
            let mut found = scan(&[("emulator-5554", avd)]);
            found.devices[0].is_physical = false;
            found
        };
        let id = android_id("emulator-5554");
        let mut catalog = Catalog::default();
        catalog.update(emulator(""));
        assert!(!catalog.select(&id));
        catalog.update(emulator("avd:Pixel_9"));
        assert!(catalog.select(&id));
        assert!(catalog.update(emulator("avd:Pixel_9")).is_empty());
        assert_eq!(
            catalog.update(emulator("avd:Tablet")),
            std::slice::from_ref(&id)
        );
    }

    #[test]
    fn unverified_addresses_and_reused_ips_get_no_access() {
        let mut catalog = Catalog::default();
        let addr = "192.168.0.2:5555";
        let id = android_id(addr);
        catalog.update(scan(&[(addr, "")]));
        assert!(!catalog.select(&id));
        catalog.update(scan(&[(addr, "first")]));
        assert!(catalog.select(&id));
        assert_eq!(
            catalog.update(scan(&[(addr, "second")])),
            std::slice::from_ref(&id)
        );
        assert!(!catalog.selected(&id));
    }

    #[test]
    fn mirror_link_expires_with_window_without_switching_to_usb() {
        let mut catalog = Catalog::default();
        let mut usb = android("apple");
        usb.id = "ios-usb:apple".into();
        usb.platform = PhonePlatform::IosUsb;
        usb.route = PhoneRoute::IosCoreDevice;
        let mut mir = usb.clone();
        mir.id = "ios-mirror:window:1-2".into();
        mir.platform = PhonePlatform::IphoneMirroring;
        mir.route = PhoneRoute::IphoneMirroring;
        catalog.update(Discovery {
            devices: vec![usb.clone(), mir.clone()],
            ..Discovery::default()
        });
        assert_eq!(catalog.candidates().len(), 2);
        catalog.mirror = Some((mir.id.clone(), usb.id.clone()));
        assert_eq!(catalog.candidates().len(), 1);
        assert!(catalog.select(&mir.id));
        assert_eq!(
            catalog.update(Discovery {
                devices: vec![usb.clone()],
                ..Discovery::default()
            }),
            [mir.id]
        );
        assert!(!catalog.selected(&usb.id));
        assert!(catalog.linked().is_none());
    }
}
