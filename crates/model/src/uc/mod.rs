//! Universal Control's stored link: which display of this Mac another Mac
//! is linked to, and what that means for the user's pointer. The app reads
//! `Configuration` and `ConfigurationID` from `com.apple.universalcontrol`
//! (current user, current host) and hands them over as a plain value tree.
//! Only the head node is decoded, tolerantly; anything else is
//! `Unreadable`, and nothing here feeds placement. Read-only: Agent Screen
//! never writes this configuration.

use crate::arrangement::Side;
use crate::inventory::{Class, Holder, Inventory, Online, UserDisplay};
use crate::model::DisplayId;

/// A property list as plain values.
#[derive(Clone, Debug, PartialEq)]
pub enum Plist {
    Int(i64),
    Data(Vec<u8>),
    Str(String),
    Array(Vec<Plist>),
    Dict(Vec<(String, Plist)>),
    /// A bool, real, date or anything the decoder never needs.
    Other,
}

impl Plist {
    fn get(&self, key: &str) -> Option<&Plist> {
        match self {
            Plist::Dict(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn int(&self) -> Option<i64> {
        match self {
            Plist::Int(n) => Some(*n),
            _ => None,
        }
    }

    fn digest(&self) -> Option<&[u8]> {
        match self {
            Plist::Data(d) if d.len() == DIGEST => Some(d),
            _ => None,
        }
    }

    fn str(&self) -> Option<&str> {
        match self {
            Plist::Str(s) => Some(s),
            _ => None,
        }
    }
}

/// What the app read from the preferences.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stored {
    /// `Configuration`, its nested property list parsed. `Some(Plist::Other)`
    /// when the key held something that didn't parse.
    pub configuration: Option<Plist>,
    /// `ConfigurationID`, the head's digest.
    pub configuration_id: Option<Vec<u8>>,
}

const DIGEST: usize = 32;
const VERSION: i64 = 3;
/// Node kinds seen on disk: 1 for a change, 2 for a merge of two parents.
const KINDS: [i64; 2] = [1, 2];
const MAX_PARENTS: usize = 2;

/// Why a stored configuration didn't decode. Only for diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unreadable {
    /// One key present without the other, or not data.
    Keys,
    /// `vers` isn't 3.
    Version,
    /// `head` differs from `ConfigurationID`.
    Head,
    /// The head node isn't in `heap`.
    HeadMissing,
    /// The head node's shape isn't id, time, kind, parents, count, entries.
    Shape,
    Kind,
    /// An entry isn't 8 items of the expected types.
    Entry,
}

impl Unreadable {
    pub fn as_str(self) -> &'static str {
        match self {
            Unreadable::Keys => "keys",
            Unreadable::Version => "version",
            Unreadable::Head => "head",
            Unreadable::HeadMissing => "head-missing",
            Unreadable::Shape => "shape",
            Unreadable::Kind => "kind",
            Unreadable::Entry => "entry",
        }
    }
}

/// One end of a link: a Universal Control device and one of its displays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct End {
    pub device: String,
    pub display: String,
}

/// One stored link: `first`'s display meets `second`'s along `edge`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub edge: i64,
    pub first: End,
    pub second: End,
}

/// Edge value 1, the only one verified: the first display's left edge
/// meets the second display's right edge.
pub const EDGE_FIRST_LEFT: i64 = 1;

/// The head node's links. No stored configuration at all is no link.
pub fn decode(stored: &Stored) -> Result<Vec<Link>, Unreadable> {
    let (config, id) = match (&stored.configuration, &stored.configuration_id) {
        (None, None) => return Ok(Vec::new()),
        (Some(config), Some(id)) => (config, id),
        _ => return Err(Unreadable::Keys),
    };
    if config.get("vers").and_then(Plist::int) != Some(VERSION) {
        return Err(Unreadable::Version);
    }
    let head = config.get("head").and_then(Plist::digest);
    if head.is_none() || head != Some(id.as_slice()) {
        return Err(Unreadable::Head);
    }
    let Some(Plist::Array(heap)) = config.get("heap") else {
        return Err(Unreadable::HeadMissing);
    };
    let node = heap
        .iter()
        .find_map(|n| match n {
            Plist::Array(items) if items.first().and_then(Plist::digest) == head => Some(items),
            _ => None,
        })
        .ok_or(Unreadable::HeadMissing)?;
    head_links(node)
}

/// After id, time and kind: one or two parent digests, the count, then
/// that many 8-item entries, and nothing more.
fn head_links(node: &[Plist]) -> Result<Vec<Link>, Unreadable> {
    if node.len() < 5 || node[1].int().is_none() {
        return Err(Unreadable::Shape);
    }
    if !node[2].int().is_some_and(|k| KINDS.contains(&k)) {
        return Err(Unreadable::Kind);
    }
    let parents = node[3..]
        .iter()
        .take_while(|v| v.digest().is_some())
        .count();
    if !(1..=MAX_PARENTS).contains(&parents) {
        return Err(Unreadable::Shape);
    }
    let rest = &node[3 + parents..];
    let count = rest
        .first()
        .and_then(Plist::int)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(Unreadable::Shape)?;
    let entries = &rest[1..];
    if entries.len() != count {
        return Err(Unreadable::Shape);
    }
    entries.iter().map(entry).collect()
}

/// `[time, edge, device1, display1, device2, display2, offset1, offset2]`.
fn entry(value: &Plist) -> Result<Link, Unreadable> {
    let Plist::Array(items) = value else {
        return Err(Unreadable::Entry);
    };
    let [time, edge, d1, s1, d2, s2, o1, o2] = items.as_slice() else {
        return Err(Unreadable::Entry);
    };
    let end = |device: &Plist, display: &Plist| {
        Some(End {
            device: device.str()?.to_string(),
            display: display.str()?.to_string(),
        })
    };
    match (
        time.int(),
        edge.int(),
        end(d1, s1),
        end(d2, s2),
        o1.int(),
        o2.int(),
    ) {
        (Some(_), Some(edge), Some(first), Some(second), Some(_), Some(_)) => Ok(Link {
            edge,
            first,
            second,
        }),
        _ => Err(Unreadable::Entry),
    }
}

/// What the Displays window says about Universal Control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Diagnosis {
    /// A stored link ends on a user display. `side` is where the other Mac
    /// meets it, known only for a verified edge value.
    OnUser {
        peer: usize,
        display: DisplayId,
        side: Option<Side>,
    },
    /// A stored link ends on a hidden display: the closet or an Agent
    /// Display. The user's pointer can't reach the other Mac.
    OnHidden {
        peer: usize,
        display: DisplayId,
        class: Class,
        side: Option<Side>,
    },
    /// A stored link names no display that is online here.
    EndpointOffline { peer: usize },
    /// No stored link, and a hidden display holds this outer edge: a Mac on
    /// that side would attach to it.
    EdgeHeld {
        side: Side,
        holder: DisplayId,
        class: Class,
    },
    /// No stored link, and both outer edges are the user's.
    NoLink,
    /// For diagnostics only: the window shows no line.
    Unreadable(Unreadable),
    /// For diagnostics only: who holds an outer edge can't be told.
    Ambiguous,
}

impl Diagnosis {
    /// Whether the window offers How to Fix.
    pub fn needs_fix(&self) -> bool {
        matches!(
            self,
            Diagnosis::OnHidden { .. }
                | Diagnosis::EndpointOffline { .. }
                | Diagnosis::EdgeHeld { .. }
        )
    }

    /// The side Park on … would move this instance's displays to, when one
    /// of ours holds the edge with no stored link.
    pub fn park_instead(&self) -> Option<Side> {
        match self {
            Diagnosis::EdgeHeld {
                side,
                class: Class::Ours,
                ..
            } => Some(match side {
                Side::Left => Side::Right,
                Side::Right => Side::Left,
            }),
            _ => None,
        }
    }

    /// Where How to Fix asks the user to drag the other Mac in System
    /// Settings: the user display at the known side's extreme and that
    /// side, else the main display with no side.
    pub fn fix_target(&self, inventory: &Inventory) -> Option<(UserDisplay, Option<Side>)> {
        let side = match self {
            Diagnosis::OnHidden { side, .. } => *side,
            Diagnosis::EdgeHeld { side, .. } => Some(*side),
            Diagnosis::EndpointOffline { .. } => None,
            _ => return None,
        };
        let tiles = inventory.ui_tiles();
        let at = |t: &&crate::inventory::Tile| match side {
            Some(Side::Left) => -t.bounds.x,
            Some(Side::Right) => t.bounds.max_x(),
            None => 0.,
        };
        let tile = match side {
            Some(_) => tiles.iter().max_by(|a, b| at(a).total_cmp(&at(b))),
            None => tiles.iter().find(|t| t.main).or(tiles.first()),
        }?;
        Some((tile.display, side))
    }

    /// One English line for get_diagnostics: no UUID, no device or display
    /// name. Peers are numbered in the order the links name them.
    pub fn line(&self, inventory: &Inventory) -> String {
        let what = |id: DisplayId| describe(inventory.get(id));
        let edge = |side: &Option<Side>| match side {
            Some(s) => format!(", {} edge", s.as_str()),
            None => String::new(),
        };
        match self {
            Diagnosis::OnUser {
                peer,
                display,
                side,
            }
            | Diagnosis::OnHidden {
                peer,
                display,
                side,
                ..
            } => format!("uc: peer#{peer} linked to {}{}", what(*display), edge(side)),
            Diagnosis::EndpointOffline { peer } => {
                format!("uc: peer#{peer} link endpoint not online")
            }
            Diagnosis::EdgeHeld { side, holder, .. } => format!(
                "uc: no stored link; {} edge held by {}",
                side.as_str(),
                what(*holder)
            ),
            Diagnosis::NoLink => "uc: no stored link".into(),
            Diagnosis::Unreadable(why) => format!("uc: config unreadable ({})", why.as_str()),
            Diagnosis::Ambiguous => "uc: link end or edge holder ambiguous".into(),
        }
    }
}

fn describe(display: Option<&Online>) -> String {
    match display {
        None => "an offline display".into(),
        Some(d) => {
            let mut s = format!("{} display", d.class.as_str());
            if d.main {
                s.push_str(" (main)");
            } else if d.builtin {
                s.push_str(" (built-in)");
            }
            s
        }
    }
}

/// The inventory's counts as one English line for get_diagnostics.
pub fn inventory_line(inventory: &Inventory) -> String {
    let counts: Vec<String> = Class::ALL
        .iter()
        .map(|c| format!("{} {}", c.as_str(), inventory.count(*c)))
        .collect();
    format!("displays: {}", counts.join(", "))
}

/// Every diagnostics line: the inventory, then each diagnosis.
pub fn diagnostics_lines(inventory: &Inventory, diagnoses: &[Diagnosis]) -> Vec<String> {
    std::iter::once(inventory_line(inventory))
        .chain(diagnoses.iter().map(|d| d.line(inventory)))
        .collect()
}

/// Whether `s` holds a UUID: 8-4-4-4-12 hex digits anywhere. Diagnostics
/// lines must never.
pub fn uuid_shaped(s: &str) -> bool {
    let b = s.as_bytes();
    (0..b.len()).any(|start| {
        let mut i = start;
        [8, 4, 4, 4, 12].iter().enumerate().all(|(n, &len)| {
            let hex = b.len() >= i + len && b[i..i + len].iter().all(u8::is_ascii_hexdigit);
            i += len;
            let dash = n == 4 || b.get(i) == Some(&b'-');
            i += 1;
            hex && dash
        })
    })
}

/// What each stored link means for this Mac.
///
/// An end is local when its display's UUID is online here. Two Macs of one
/// model share their built-in display's UUID, so both ends of a link can
/// resolve. Then this Mac's device is learned from links in the same node
/// where exactly one end resolves on a display that isn't built in. When
/// that tells nothing and both ends resolve, the end that isn't on the
/// built-in display is local; two ends neither or both built in are
/// `Ambiguous`, never a guess.
pub fn diagnose(links: Result<Vec<Link>, Unreadable>, inventory: &Inventory) -> Vec<Diagnosis> {
    let links = match links {
        Ok(links) => links,
        Err(why) => return vec![Diagnosis::Unreadable(why)],
    };
    if links.is_empty() {
        return no_link(inventory);
    }
    let resolves = |end: &End| inventory.by_uuid(&end.display).is_some();
    // A built-in display's UUID may be another Mac's too, so a match on
    // one says nothing about which device is this Mac.
    let unique = |end: &End| inventory.by_uuid(&end.display).is_some_and(|d| !d.builtin);
    let mut learned: Vec<&str> = links
        .iter()
        .filter_map(|l| match (resolves(&l.first), resolves(&l.second)) {
            (true, false) if unique(&l.first) => Some(l.first.device.as_str()),
            (false, true) if unique(&l.second) => Some(l.second.device.as_str()),
            (true, true) if unique(&l.first) && !unique(&l.second) => Some(l.first.device.as_str()),
            (true, true) if !unique(&l.first) && unique(&l.second) => {
                Some(l.second.device.as_str())
            }
            _ => None,
        })
        .collect();
    learned.sort_unstable();
    learned.dedup();
    let local_device = match learned.as_slice() {
        [one] => Some(*one),
        _ => None,
    };
    // Devices with an end online here: one of them is this Mac.
    let present: Vec<&str> = links
        .iter()
        .flat_map(|l| [&l.first, &l.second])
        .filter(|end| resolves(end))
        .map(|end| end.device.as_str())
        .collect();
    let mut peers: Vec<&str> = Vec::new();
    let mut out = Vec::new();
    for link in &links {
        // Whether a shared built-in display against one that isn't told
        // the ends apart: the end that isn't built in is this Mac's.
        let mut told_apart = false;
        // Which end is this Mac's: true for `second`.
        let local_second = match local_device {
            Some(device) if link.second.device == device => Some(true),
            Some(device) if link.first.device == device => Some(false),
            // A link between two other Macs.
            Some(_) => continue,
            None => match (resolves(&link.first), resolves(&link.second)) {
                // Neither device has an end here while another does: a
                // link between two other Macs.
                (false, false)
                    if !present.is_empty()
                        && !present.contains(&link.first.device.as_str())
                        && !present.contains(&link.second.device.as_str()) =>
                {
                    continue;
                }
                (false, false) => None,
                (true, false) => Some(false),
                (false, true) => Some(true),
                (true, true) => {
                    // Both ends are online here. Only a shared built-in
                    // display against one that isn't tells them apart:
                    // the other end is this Mac's. Any other pair stays
                    // unclaimed.
                    let (Some(one), Some(two)) = (
                        inventory.by_uuid(&link.first.display),
                        inventory.by_uuid(&link.second.display),
                    ) else {
                        continue;
                    };
                    if one.id == two.id {
                        Some(false)
                    } else if one.builtin != two.builtin {
                        told_apart = true;
                        Some(one.builtin)
                    } else {
                        out.push(Diagnosis::Ambiguous);
                        continue;
                    }
                }
            },
        };
        let peer_device = match local_second {
            Some(true) => &link.first.device,
            Some(false) => &link.second.device,
            None => &link.first.device,
        };
        let peer = peers
            .iter()
            .position(|p| p == peer_device)
            .unwrap_or_else(|| {
                peers.push(peer_device);
                peers.len() - 1
            })
            + 1;
        let local = local_second.map(|second| if second { &link.second } else { &link.first });
        let Some(display) = local.and_then(|end| inventory.by_uuid(&end.display)) else {
            out.push(Diagnosis::EndpointOffline { peer });
            continue;
        };
        // Edge 1: the first display's left meets the second's right, so
        // the other Mac is right of a local second end, left of a local
        // first end. Without a learned local device, neither two resolved
        // ends (unless told apart) nor a lone built-in match can prove which
        // Mac owns the shared built-in UUID, so the side stays None.
        let both = resolves(&link.first)
            && resolves(&link.second)
            && local_device.is_none()
            && !told_apart;
        let unverified_builtin = local_device.is_none() && display.builtin && !told_apart;
        let toward = if local_second == Some(true) {
            Side::Right
        } else {
            Side::Left
        };
        let side = (link.edge == EDGE_FIRST_LEFT && !both && !unverified_builtin).then_some(toward);
        out.push(match display.class {
            Class::User | Class::MirrorSecondary => Diagnosis::OnUser {
                peer,
                display: display.id,
                side,
            },
            class => Diagnosis::OnHidden {
                peer,
                display: display.id,
                class,
                side,
            },
        });
    }
    if out.is_empty() {
        return no_link(inventory);
    }
    out
}

/// The side Agent Displays park on in Auto (ADR 0026): away from the
/// other Macs Universal Control has stored links to. Every stored link
/// with a known side counts, on a user display or a hidden one. None when
/// no link gives a side, or when other Macs sit on both sides: then no
/// side is free, and the side in effect stays.
pub fn recommended_side(diagnoses: &[Diagnosis]) -> Option<Side> {
    let mut sides = diagnoses.iter().filter_map(|d| match d {
        Diagnosis::OnUser { side, .. } | Diagnosis::OnHidden { side, .. } => *side,
        _ => None,
    });
    let first = sides.next()?;
    sides.all(|s| s == first).then_some(first.other())
}

/// No stored link here: who would catch a Mac on each side.
fn no_link(inventory: &Inventory) -> Vec<Diagnosis> {
    let mut out = Vec::new();
    let mut ambiguous = false;
    for side in Side::ALL {
        match inventory.edge_holder(side) {
            Holder::Ambiguous => ambiguous = true,
            Holder::Display { id, class } if class.hidden() => out.push(Diagnosis::EdgeHeld {
                side,
                holder: id,
                class,
            }),
            Holder::Display { .. } => {}
        }
    }
    if out.is_empty() {
        out.push(Diagnosis::NoLink);
    }
    if ambiguous {
        out.push(Diagnosis::Ambiguous);
    }
    out
}

#[cfg(test)]
mod tests;
