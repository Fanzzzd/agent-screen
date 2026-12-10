//! The made-up Displays Windows `debugShow` opens, built through the same
//! inventory and Stored Link diagnosis the real read uses.

use crate::i18n::t;
use crate::mac::uc::Snapshot;
use agent_screen_model::inventory::{Class, Inventory, Online};
use agent_screen_model::model::{DisplayId, Rect};
use agent_screen_model::uc::{self, End, Link};

/// The made-up surfaces `debugShow` opens.
pub const PREVIEWS: [&str; 8] = [
    "displays-ok",
    "displays-multi",
    "displays-closet-link",
    "displays-agent-link",
    "displays-offline-link",
    "displays-edge-held",
    "displays-mirror",
    "displays-fix",
];

/// The made-up data each preview surface shows, through the same
/// inventory and diagnosis the real read uses. Synthetic UUIDs.
pub(super) fn made_up(surface: &str) -> Option<Snapshot> {
    fn online(id: DisplayId, class: Class, bounds: Rect, name: &str) -> Online {
        Online {
            id,
            uuid: format!("00000000-0000-0000-0000-{id:012X}"),
            name: name.into(),
            bounds,
            active: true,
            main: false,
            builtin: false,
            mirror_of: None,
            class,
        }
    }
    let uuid = |id: DisplayId| format!("00000000-0000-0000-0000-{id:012X}");
    let peer = "11111111-2222-3333-4444-555555555555".to_string();
    let end = |device: &str, display: String| End {
        device: device.into(),
        display,
    };
    let mut builtin = online(
        1,
        Class::User,
        Rect::new(0., 0., 1728., 1117.),
        t("Built-in Retina Display", "内建视网膜显示器"),
    );
    builtin.main = true;
    builtin.builtin = true;
    let mut displays = vec![builtin];
    let agents = |displays: &mut Vec<Online>, count: u32, x: f64| {
        for i in 0..count {
            displays.push(online(
                10 + i,
                Class::Ours,
                Rect::new(x + 1280. * i as f64, -800., 1280., 800.),
                "",
            ));
        }
    };
    let closet = online(30, Class::Closet, Rect::new(1728., 1117., 1920., 1080.), "");
    let links: Vec<Link> = match surface {
        "displays-ok" => {
            displays.push(online(
                2,
                Class::User,
                Rect::new(-2560., -323., 2560., 1440.),
                "Studio Display",
            ));
            agents(&mut displays, 3, 1728.);
            displays.push(closet);
            vec![Link {
                edge: uc::EDGE_FIRST_LEFT,
                first: end("PEER", peer),
                second: end("HERE", uuid(1)),
            }]
        }
        "displays-multi" => {
            // Three screens to arrange, the other Mac linked on the right
            // edge of the rightmost: Auto parks on the left.
            displays.push(online(
                2,
                Class::User,
                Rect::new(-2560., -323., 2560., 1440.),
                "Studio Display",
            ));
            displays.push(online(
                3,
                Class::User,
                Rect::new(1728., 0., 1920., 1080.),
                "DELL U2720Q",
            ));
            agents(&mut displays, 2, -3840.);
            vec![Link {
                edge: uc::EDGE_FIRST_LEFT,
                first: end("PEER", peer),
                second: end("HERE", uuid(3)),
            }]
        }
        "displays-closet-link" | "displays-fix" => {
            agents(&mut displays, 4, 1728.);
            displays.push(closet);
            // As on the developer's Mac: the peer's built-in display has
            // the same UUID as this one.
            vec![Link {
                edge: uc::EDGE_FIRST_LEFT,
                first: end("PEER", uuid(1)),
                second: end("HERE", uuid(30)),
            }]
        }
        "displays-agent-link" => {
            agents(&mut displays, 3, 1728.);
            displays.push(closet);
            vec![Link {
                edge: uc::EDGE_FIRST_LEFT,
                first: end("PEER", peer),
                second: end("HERE", uuid(12)),
            }]
        }
        "displays-offline-link" => {
            agents(&mut displays, 2, 1728.);
            vec![Link {
                edge: uc::EDGE_FIRST_LEFT,
                first: end("PEER", peer.clone()),
                second: end("HERE", "99999999-8888-7777-6666-555555555555".into()),
            }]
        }
        "displays-edge-held" => {
            agents(&mut displays, 3, 1728.);
            vec![]
        }
        "displays-mirror" => {
            let mut tv = online(
                3,
                Class::MirrorSecondary,
                Rect::new(0., 0., 1728., 1117.),
                "TV",
            );
            tv.mirror_of = Some(1);
            displays.push(tv);
            displays.push(online(
                2,
                Class::User,
                Rect::new(1728., 0., 1920., 1080.),
                "DELL U2720Q",
            ));
            vec![]
        }
        _ => return None,
    };
    let inventory = Inventory::new(displays);
    let diagnoses = uc::diagnose(Ok(links), &inventory);
    Some(Snapshot {
        inventory,
        diagnoses,
    })
}
