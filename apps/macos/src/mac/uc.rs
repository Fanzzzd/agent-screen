//! What the Displays window reads: every online display, classified, and
//! Universal Control's stored link. The link comes from one
//! `CFPreferencesCopyMultiple` on `com.apple.universalcontrol` for the
//! current user and host. No write, no file read, no log query. CoreGraphics
//! and `CFPreferences` are safe off the main thread, so reads run there.

use super::{cg, colorsync, display};
use agent_screen_model::inventory::{self, Inventory, Online};
use agent_screen_model::uc::{self, Diagnosis, Plist, Stored};
use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::data::CFData;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::propertylist::{CFPropertyList, create_with_data};
use core_foundation::string::{CFString, CFStringRef};
use std::collections::HashMap;

const DOMAIN: &str = "com.apple.universalcontrol";
const CONFIGURATION: &str = "Configuration";
const CONFIGURATION_ID: &str = "ConfigurationID";
/// How deep and how big a tree the conversion follows: the head node is
/// four levels down, and the developer's heap is 52 nodes.
const MAX_DEPTH: usize = 8;
const MAX_ITEMS: usize = 100_000;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFPreferencesCurrentUser: CFStringRef;
    static kCFPreferencesCurrentHost: CFStringRef;
    fn CFPreferencesCopyMultiple(
        keys: core_foundation::array::CFArrayRef,
        application: CFStringRef,
        user: CFStringRef,
        host: CFStringRef,
    ) -> core_foundation::dictionary::CFDictionaryRef;
}

/// What the Displays window shows, read at one moment.
#[derive(Clone, Debug, Default)]
pub(crate) struct Snapshot {
    pub inventory: Inventory,
    pub diagnoses: Vec<Diagnosis>,
}

/// Read every online display and the stored link. `names` are the screens'
/// names by display id, which only the main thread can read.
pub(crate) fn snapshot(names: &HashMap<u32, String>) -> Snapshot {
    let inventory = read_inventory(names);
    let diagnoses = uc::diagnose(uc::decode(&read_stored()), &inventory);
    Snapshot {
        inventory,
        diagnoses,
    }
}

/// The lines `get_diagnostics` carries: English, no UUID, no name.
pub(crate) fn diagnostics() -> serde_json::Value {
    let s = snapshot(&HashMap::new());
    let mut lines = uc::diagnostics_lines(&s.inventory, &s.diagnoses);
    agent_screen_model::diagnostics::insert_lock_shield_line(&mut lines, cg::lock_shield_state());
    serde_json::json!(lines)
}

/// Every online display, the closet included, classified.
pub(crate) fn read_inventory(names: &HashMap<u32, String>) -> Inventory {
    let active = cg::active_displays();
    let main = cg::main_display();
    let fillers = display::filler_ids();
    let displays = cg::online()
        .into_iter()
        .map(|id| {
            let (vendor, model) = cg::vendor_model(id);
            let mirror_of = cg::mirrors(id);
            let ours = fillers.contains(&id) || display::is_ours(id);
            let class = inventory::classify(vendor, model, ours, mirror_of);
            let builtin = cg::is_builtin(id);
            Online {
                id,
                uuid: colorsync::uuid_of(id).unwrap_or_default(),
                name: names.get(&id).cloned().unwrap_or_default(),
                bounds: cg::display_bounds(id),
                // macOS lists the closet online, never active; only a
                // user display's sleep matters.
                active: class != inventory::Class::User || active.contains(&id),
                main: id == main,
                builtin,
                mirror_of,
                class,
            }
        })
        .collect();
    Inventory::new(displays)
}

/// `Configuration` and `ConfigurationID`, in one call.
pub(crate) fn read_stored() -> Stored {
    let keys = CFArray::from_CFTypes(&[
        CFString::new(CONFIGURATION),
        CFString::new(CONFIGURATION_ID),
    ]);
    let domain = CFString::new(DOMAIN);
    // SAFETY: `keys` and `domain` are live CF objects for the call, and the two
    // user/host constants are CFPreferences' own immortal string constants.
    let raw = unsafe {
        CFPreferencesCopyMultiple(
            keys.as_concrete_TypeRef(),
            domain.as_concrete_TypeRef(),
            kCFPreferencesCurrentUser,
            kCFPreferencesCurrentHost,
        )
    };
    if raw.is_null() {
        return Stored::default();
    }
    // SAFETY: `raw` is non-null (checked) and +1 owned (Copy function), as the
    // create rule needs.
    let dict: CFDictionary<CFString, CFType> = unsafe { CFDictionary::wrap_under_create_rule(raw) };
    let data = |key: &str| {
        dict.find(CFString::new(key))
            .and_then(|v| v.downcast::<CFData>())
    };
    let configuration = data(CONFIGURATION).map(|bytes| match create_with_data(bytes, 0) {
        Ok((list, _)) => {
            // SAFETY: `create_with_data` returns a +1 owned property list on
            // success, as the create rule needs.
            let list = unsafe { CFPropertyList::wrap_under_create_rule(list) };
            let mut budget = MAX_ITEMS;
            tree(&list, 0, &mut budget)
        }
        Err(_) => Plist::Other,
    });
    // Present but not data reads as a key that doesn't decode.
    let configuration = configuration.or_else(|| {
        dict.find(CFString::new(CONFIGURATION))
            .map(|_| Plist::Other)
    });
    Stored {
        configuration,
        // Present but not data reads as an ID that matches no node.
        configuration_id: data(CONFIGURATION_ID)
            .map(|d| d.bytes().to_vec())
            .or_else(|| {
                dict.find(CFString::new(CONFIGURATION_ID))
                    .map(|_| Vec::new())
            }),
    }
}

/// A property list as plain values, as far as `MAX_DEPTH` and `budget` go.
fn tree(value: &CFPropertyList, depth: usize, budget: &mut usize) -> Plist {
    if depth > MAX_DEPTH || *budget == 0 {
        return Plist::Other;
    }
    *budget -= 1;
    if let Some(n) = value.downcast::<CFNumber>() {
        return n.to_i64().map_or(Plist::Other, Plist::Int);
    }
    if let Some(d) = value.downcast::<CFData>() {
        return Plist::Data(d.bytes().to_vec());
    }
    if let Some(s) = value.downcast::<CFString>() {
        return Plist::Str(s.to_string());
    }
    if let Some(a) = value.downcast::<CFArray>() {
        return Plist::Array(
            a.get_all_values()
                .into_iter()
                .map(|v| {
                    // SAFETY: `v` is a live element of the array `a`, which
                    // outlives this call; the get rule retains it.
                    let item = unsafe { CFPropertyList::wrap_under_get_rule(v) };
                    tree(&item, depth + 1, budget)
                })
                .collect(),
        );
    }
    if let Some(d) = value.downcast::<CFDictionary>() {
        let (keys, values) = d.get_keys_and_values();
        return Plist::Dict(
            keys.into_iter()
                .zip(values)
                .filter_map(|(k, v)| {
                    // SAFETY: `k` is a live key of the dictionary `d`, which
                    // outlives this call; the get rule retains it.
                    let key = unsafe { CFPropertyList::wrap_under_get_rule(k) }
                        .downcast::<CFString>()?
                        .to_string();
                    // SAFETY: `v` is a live value of `d`, as for `k`.
                    let item = unsafe { CFPropertyList::wrap_under_get_rule(v) };
                    let value = tree(&item, depth + 1, budget);
                    Some((key, value))
                })
                .collect(),
        );
    }
    Plist::Other
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// Developer output of an ignored test, written to stdout.
    macro_rules! say {
        ($($arg:tt)*) => {{
            writeln!(std::io::stdout(), $($arg)*).ok();
        }};
    }

    /// S1, read-only: on the developer's Mac, with `AGENTSCREEN_UC_FIXTURE`
    /// set, read the real stored link through the app's own path and print
    /// counts only.
    #[test]
    #[ignore = "reads the developer's real Universal Control link and needs AGENTSCREEN_UC_FIXTURE"]
    fn developer_config_prints_counts_only() {
        if std::env::var_os("AGENTSCREEN_UC_FIXTURE").is_none() {
            return;
        }
        let stored = read_stored();
        let inventory = read_inventory(&HashMap::new());
        let links = uc::decode(&stored);
        say!(
            "stored: configuration {}, id {}",
            stored.configuration.is_some(),
            stored.configuration_id.is_some()
        );
        match &links {
            Ok(links) => {
                say!("head links: {}", links.len());
                for link in links {
                    let class = |uuid: &str| {
                        inventory
                            .by_uuid(uuid)
                            .map_or("not online", |d| d.class.as_str())
                    };
                    say!(
                        "edge {}: first end {}, second end {}",
                        link.edge,
                        class(&link.first.display),
                        class(&link.second.display)
                    );
                }
            }
            Err(why) => say!("unreadable: {}", why.as_str()),
        }
        for line in uc::diagnostics_lines(&inventory, &uc::diagnose(links, &inventory)) {
            say!("{line}");
        }
        if let Some(line) =
            agent_screen_model::diagnostics::lock_shield_diagnostic_line(cg::lock_shield_state())
        {
            say!("{line}");
        }
    }
}
