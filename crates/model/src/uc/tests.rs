use super::*;
use crate::inventory::tests::{developer, display};

fn digest(n: u8) -> Plist {
    Plist::Data(vec![n; DIGEST])
}

fn uuid(id: DisplayId) -> String {
    format!("00000000-0000-0000-0000-{id:012X}")
}

fn link_entry(edge: i64, dev1: &str, disp1: &str, dev2: &str, disp2: &str) -> Plist {
    Plist::Array(vec![
        Plist::Int(786_000_000_000),
        Plist::Int(edge),
        Plist::Str(dev1.into()),
        Plist::Str(disp1.into()),
        Plist::Str(dev2.into()),
        Plist::Str(disp2.into()),
        Plist::Int(32767),
        Plist::Int(32767),
    ])
}

fn node(id: u8, kind: i64, parents: &[u8], entries: Vec<Plist>) -> Plist {
    let mut items = vec![digest(id), Plist::Int(786_000_000_000), Plist::Int(kind)];
    items.extend(parents.iter().map(|&p| digest(p)));
    items.push(Plist::Int(entries.len() as i64));
    items.extend(entries);
    Plist::Array(items)
}

fn stored(vers: i64, head: u8, id: u8, heap: Vec<Plist>) -> Stored {
    Stored {
        configuration: Some(Plist::Dict(vec![
            ("vers".into(), Plist::Int(vers)),
            ("head".into(), digest(head)),
            ("heap".into(), Plist::Array(heap)),
            ("refs".into(), Plist::Dict(vec![])),
        ])),
        configuration_id: Some(vec![id; DIGEST]),
    }
}

const PEER: &str = "PEER-DEVICE";
const HERE: &str = "HERE-DEVICE";

#[test]
fn decodes_a_one_parent_head_and_ignores_history() {
    let old = node(1, 1, &[0], vec![link_entry(3, "X", "Y", "Z", "W")]);
    let head = node(
        2,
        1,
        &[1],
        vec![link_entry(1, PEER, &uuid(1), HERE, &uuid(30))],
    );
    let links = decode(&stored(3, 2, 2, vec![old, head])).unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].edge, 1);
    assert_eq!(links[0].second.display, uuid(30));
}

#[test]
fn decodes_a_two_parent_merge_with_two_links_or_none() {
    let two = node(
        5,
        2,
        &[3, 4],
        vec![
            link_entry(1, PEER, &uuid(1), HERE, &uuid(30)),
            link_entry(0, HERE, &uuid(1), "OTHER", "ELSEWHERE"),
        ],
    );
    assert_eq!(decode(&stored(3, 5, 5, vec![two])).unwrap().len(), 2);
    let none = node(6, 1, &[5], vec![]);
    assert_eq!(decode(&stored(3, 6, 6, vec![none])), Ok(vec![]));
    assert_eq!(decode(&Stored::default()), Ok(vec![]));
}

#[test]
fn every_bad_shape_is_unreadable_and_never_panics() {
    let good = || node(2, 1, &[1], vec![link_entry(1, PEER, "A", HERE, "B")]);
    assert_eq!(
        decode(&stored(2, 2, 2, vec![good()])),
        Err(Unreadable::Version)
    );
    assert_eq!(
        decode(&stored(3, 2, 2, vec![node(9, 1, &[1], vec![])])),
        Err(Unreadable::HeadMissing)
    );
    assert_eq!(
        decode(&stored(3, 2, 7, vec![good()])),
        Err(Unreadable::Head)
    );
    assert_eq!(
        decode(&stored(3, 2, 2, vec![node(2, 9, &[1], vec![])])),
        Err(Unreadable::Kind)
    );
    assert_eq!(
        decode(&stored(3, 2, 2, vec![node(2, 1, &[], vec![])])),
        Err(Unreadable::Shape)
    );
    assert_eq!(
        decode(&stored(3, 2, 2, vec![node(2, 1, &[1, 3, 4], vec![])])),
        Err(Unreadable::Shape)
    );
    // A short entry.
    let mut short = good();
    if let Plist::Array(items) = &mut short
        && let Some(Plist::Array(entry)) = items.last_mut()
    {
        entry.pop();
    }
    assert_eq!(
        decode(&stored(3, 2, 2, vec![short])),
        Err(Unreadable::Entry)
    );
    // An entry with a number where a device belongs.
    let mut typed = good();
    if let Plist::Array(items) = &mut typed
        && let Some(Plist::Array(entry)) = items.last_mut()
    {
        entry[2] = Plist::Int(1);
    }
    assert_eq!(
        decode(&stored(3, 2, 2, vec![typed])),
        Err(Unreadable::Entry)
    );
    // The count disagrees with the entries.
    let mut counted = good();
    if let Plist::Array(items) = &mut counted {
        items[4] = Plist::Int(3);
    }
    assert_eq!(
        decode(&stored(3, 2, 2, vec![counted])),
        Err(Unreadable::Shape)
    );
    // A negative count.
    let mut negative = node(2, 1, &[1], vec![]);
    if let Plist::Array(items) = &mut negative {
        items[4] = Plist::Int(-1);
    }
    assert_eq!(
        decode(&stored(3, 2, 2, vec![negative])),
        Err(Unreadable::Shape)
    );
    // A node too short to hold anything.
    let tiny = Plist::Array(vec![digest(2)]);
    assert_eq!(decode(&stored(3, 2, 2, vec![tiny])), Err(Unreadable::Shape));
    // Heap that isn't a list, a config that isn't a dictionary, keys
    // missing one of the pair.
    let mut no_heap = stored(3, 2, 2, vec![]);
    if let Some(Plist::Dict(entries)) = &mut no_heap.configuration {
        entries.retain(|(k, _)| k != "heap");
    }
    assert_eq!(decode(&no_heap), Err(Unreadable::HeadMissing));
    let other = Stored {
        configuration: Some(Plist::Other),
        configuration_id: Some(vec![2; DIGEST]),
    };
    assert_eq!(decode(&other), Err(Unreadable::Version));
    let half = Stored {
        configuration: None,
        configuration_id: Some(vec![2; DIGEST]),
    };
    assert_eq!(decode(&half), Err(Unreadable::Keys));
    assert_eq!(
        decode(&Stored {
            configuration: stored(3, 2, 2, vec![good()]).configuration,
            configuration_id: None,
        }),
        Err(Unreadable::Keys)
    );
}

fn link(edge: i64, first: (&str, String), second: (&str, String)) -> Link {
    Link {
        edge,
        first: End {
            device: first.0.into(),
            display: first.1,
        },
        second: End {
            device: second.0.into(),
            display: second.1,
        },
    }
}

/// A peer's display UUID that isn't online here.
fn away() -> String {
    "11111111-2222-3333-4444-555555555555".into()
}

#[test]
fn a_link_on_the_built_in_display_is_on_user() {
    // Without a unique non-built-in display to identify this Mac, a lone
    // built-in UUID match could be a same-model peer's built-in while our
    // external display is offline, so `side` stays None and Auto never
    // reverses its inferred side.
    let inv = developer();
    let d = diagnose(Ok(vec![link(1, (PEER, away()), (HERE, uuid(1)))]), &inv);
    assert_eq!(
        d,
        [Diagnosis::OnUser {
            peer: 1,
            display: 1,
            side: None,
        }]
    );
    assert!(!d[0].needs_fix());
    assert_eq!(recommended_side(&d), None);
    let d = diagnose(Ok(vec![link(1, (HERE, uuid(1)), (PEER, away()))]), &inv);
    assert_eq!(
        d,
        [Diagnosis::OnUser {
            peer: 1,
            display: 1,
            side: None,
        }]
    );
    assert_eq!(recommended_side(&d), None);

    // Once this Mac has a unique (non-built-in) user display, the side
    // is proven and Auto parks away from it.
    let mut with_ext = developer();
    with_ext.displays.push(crate::inventory::Online {
        id: 2,
        uuid: uuid(2),
        name: "Studio Display".into(),
        bounds: crate::model::Rect::new(1728., 0., 2560., 1440.),
        class: Class::User,
        builtin: false,
        main: false,
        active: true,
        mirror_of: None,
    });
    let d = diagnose(
        Ok(vec![link(1, (PEER, away()), (HERE, uuid(2)))]),
        &with_ext,
    );
    assert_eq!(
        d,
        [Diagnosis::OnUser {
            peer: 1,
            display: 2,
            side: Some(Side::Right),
        }]
    );
    assert_eq!(recommended_side(&d), Some(Side::Left));
    let d = diagnose(
        Ok(vec![link(1, (HERE, uuid(2)), (PEER, away()))]),
        &with_ext,
    );
    assert_eq!(
        d,
        [Diagnosis::OnUser {
            peer: 1,
            display: 2,
            side: Some(Side::Left),
        }]
    );
    assert_eq!(recommended_side(&d), Some(Side::Right));
}

#[test]
fn an_unverified_edge_names_no_side() {
    let inv = developer();
    let d = diagnose(Ok(vec![link(3, (PEER, away()), (HERE, uuid(1)))]), &inv);
    assert_eq!(
        d,
        [Diagnosis::OnUser {
            peer: 1,
            display: 1,
            side: None
        }]
    );
}

#[test]
fn the_developers_closet_link_is_on_hidden_even_with_a_shared_built_in_uuid() {
    // The peer's built-in display has the same UUID as this Mac's.
    let inv = developer();
    let d = diagnose(Ok(vec![link(1, (PEER, uuid(1)), (HERE, uuid(30)))]), &inv);
    assert_eq!(
        d,
        [Diagnosis::OnHidden {
            peer: 1,
            display: 30,
            class: Class::Closet,
            side: Some(Side::Right)
        }]
    );
    assert!(d[0].needs_fix());
    assert_eq!(d[0].park_instead(), None);
    // The other Mac sits right of the closet: Auto parks on the left.
    assert_eq!(recommended_side(&d), Some(Side::Left));
}

#[test]
fn auto_parks_away_from_every_peer_with_a_known_side() {
    let on_user = |side| Diagnosis::OnUser {
        peer: 1,
        display: 1,
        side,
    };
    let on_hidden = |side| Diagnosis::OnHidden {
        peer: 2,
        display: 30,
        class: Class::Closet,
        side,
    };
    assert_eq!(
        recommended_side(&[on_user(Some(Side::Right))]),
        Some(Side::Left)
    );
    assert_eq!(
        recommended_side(&[on_hidden(Some(Side::Left))]),
        Some(Side::Right)
    );
    // Two links on one side agree; an unknown side doesn't count.
    assert_eq!(
        recommended_side(&[
            on_user(Some(Side::Right)),
            on_hidden(None),
            on_hidden(Some(Side::Right))
        ]),
        Some(Side::Left)
    );
    // Peers on both sides: no side is free.
    assert_eq!(
        recommended_side(&[on_user(Some(Side::Right)), on_hidden(Some(Side::Left))]),
        None
    );
    // No link, or none with a side.
    assert_eq!(recommended_side(&[]), None);
    assert_eq!(recommended_side(&[Diagnosis::NoLink]), None);
    assert_eq!(recommended_side(&[on_user(None)]), None);
    assert_eq!(
        recommended_side(&[Diagnosis::EdgeHeld {
            side: Side::Right,
            holder: 10,
            class: Class::Ours
        }]),
        None
    );
    assert_eq!(
        recommended_side(&[Diagnosis::EndpointOffline { peer: 1 }]),
        None
    );
}

#[test]
fn a_learned_device_settles_which_end_is_local() {
    let inv = developer();
    // The second link shows HERE alone resolving, so in the first the
    // closet end is ours and the side is known.
    let d = diagnose(
        Ok(vec![
            link(1, (PEER, uuid(1)), (HERE, uuid(30))),
            link(0, ("THIRD", away()), (HERE, uuid(10))),
        ]),
        &inv,
    );
    assert_eq!(
        d[0],
        Diagnosis::OnHidden {
            peer: 1,
            display: 30,
            class: Class::Closet,
            side: Some(Side::Right)
        }
    );
    assert_eq!(
        d[1],
        Diagnosis::OnHidden {
            peer: 2,
            display: 10,
            class: Class::Ours,
            side: None
        }
    );
}

#[test]
fn a_shared_built_in_display_teaches_no_device() {
    // A same-model peer's link from its built-in display to an iPad
    // resolves at one end only, yet says nothing about this Mac.
    let inv = developer();
    let d = diagnose(
        Ok(vec![
            link(1, (PEER, uuid(1)), (HERE, uuid(30))),
            link(1, (PEER, uuid(1)), ("IPAD", away())),
        ]),
        &inv,
    );
    // The closet tells the ends apart, so the side is known even so.
    assert_eq!(
        d[0],
        Diagnosis::OnHidden {
            peer: 1,
            display: 30,
            class: Class::Closet,
            side: Some(Side::Right)
        }
    );
}

#[test]
fn two_resolved_ends_neither_built_in_are_ambiguous() {
    let inv = developer();
    let d = diagnose(Ok(vec![link(1, (PEER, uuid(10)), (HERE, uuid(30)))]), &inv);
    assert_eq!(d, [Diagnosis::Ambiguous]);
    let d = diagnose(Ok(vec![link(1, (PEER, uuid(30)), (HERE, uuid(30)))]), &inv);
    assert_eq!(
        d,
        [Diagnosis::OnHidden {
            peer: 1,
            display: 30,
            class: Class::Closet,
            side: None
        }]
    );
}

#[test]
fn a_link_on_an_agent_display_is_on_hidden() {
    let inv = developer();
    for (id, class) in [(12, Class::Ours), (20, Class::OtherInstance)] {
        let d = diagnose(Ok(vec![link(1, (PEER, away()), (HERE, uuid(id)))]), &inv);
        assert_eq!(
            d,
            [Diagnosis::OnHidden {
                peer: 1,
                display: id,
                class,
                side: Some(Side::Right)
            }]
        );
    }
}

#[test]
fn a_link_to_no_display_here_is_endpoint_offline() {
    let inv = developer();
    let d = diagnose(Ok(vec![link(1, (PEER, away()), (HERE, away()))]), &inv);
    assert_eq!(d, [Diagnosis::EndpointOffline { peer: 1 }]);
    assert!(d[0].needs_fix());
}

#[test]
fn a_link_between_two_other_macs_is_skipped() {
    let inv = developer();
    let d = diagnose(
        Ok(vec![
            link(1, (PEER, away()), (HERE, uuid(1))),
            link(1, ("THIRD", away()), ("FOURTH", away())),
        ]),
        &inv,
    );
    assert_eq!(
        d,
        [Diagnosis::OnUser {
            peer: 1,
            display: 1,
            side: None,
        }]
    );
}

#[test]
fn two_peers_at_once_get_a_line_each() {
    let inv = developer();
    let d = diagnose(
        Ok(vec![
            link(1, (PEER, away()), (HERE, uuid(1))),
            link(1, (HERE, uuid(30)), ("SECOND-PEER", away())),
        ]),
        &inv,
    );
    assert_eq!(
        d,
        [
            Diagnosis::OnUser {
                peer: 1,
                display: 1,
                side: Some(Side::Right)
            },
            Diagnosis::OnHidden {
                peer: 2,
                display: 30,
                class: Class::Closet,
                side: Some(Side::Left)
            },
        ]
    );
}

#[test]
fn no_link_names_a_hidden_edge_holder_and_where_to_park() {
    let inv = developer();
    let d = diagnose(Ok(vec![]), &inv);
    assert_eq!(
        d,
        [Diagnosis::EdgeHeld {
            side: Side::Right,
            holder: 14,
            class: Class::Ours
        }]
    );
    assert_eq!(d[0].park_instead(), Some(Side::Left));
    assert!(d[0].needs_fix());
    let closet = Inventory::new(vec![
        display(1, Class::User, 0., 0., 1000., 800.),
        display(2, Class::Closet, 1000., 800., 1000., 800.),
    ]);
    let d = diagnose(Ok(vec![]), &closet);
    assert_eq!(d[0].park_instead(), None);
    assert!(d[0].needs_fix());
}

#[test]
fn no_link_with_both_edges_the_users_is_plain() {
    let inv = Inventory::new(vec![display(1, Class::User, 0., 0., 1000., 800.)]);
    assert_eq!(diagnose(Ok(vec![]), &inv), [Diagnosis::NoLink]);
}

#[test]
fn unreadable_and_ambiguous_show_no_fix() {
    let inv = developer();
    let d = diagnose(Err(Unreadable::Version), &inv);
    assert_eq!(d, [Diagnosis::Unreadable(Unreadable::Version)]);
    assert!(!d[0].needs_fix());
    let mut asleep = Inventory::new(vec![display(1, Class::User, 0., 0., 1000., 800.)]);
    asleep.displays[0].active = false;
    assert_eq!(
        diagnose(Ok(vec![]), &asleep),
        [Diagnosis::NoLink, Diagnosis::Ambiguous]
    );
}

#[test]
fn fix_targets_the_users_screen_at_the_known_side() {
    let mut inv = developer();
    // A second user display left of the built-in.
    inv.displays
        .push(display(2, Class::User, -1920., 0., 1920., 1080.));
    let held = Diagnosis::EdgeHeld {
        side: Side::Right,
        holder: 14,
        class: Class::Ours,
    };
    assert_eq!(
        held.fix_target(&inv).map(|(d, s)| (d.id(), s)),
        Some((1, Some(Side::Right)))
    );
    let left = Diagnosis::OnHidden {
        peer: 1,
        display: 30,
        class: Class::Closet,
        side: Some(Side::Left),
    };
    assert_eq!(
        left.fix_target(&inv).map(|(d, s)| (d.id(), s)),
        Some((2, Some(Side::Left)))
    );
    let unknown = Diagnosis::EndpointOffline { peer: 1 };
    assert_eq!(
        unknown.fix_target(&inv).map(|(d, s)| (d.id(), s)),
        Some((1, None))
    );
    assert_eq!(Diagnosis::NoLink.fix_target(&inv), None);
}

#[test]
fn diagnostics_lines_hold_no_uuid_and_no_name() {
    assert!(uuid_shaped(&uuid(1)));
    assert!(!uuid_shaped("peer#1 linked to closet display"));
    let inv = developer();
    let all = [
        Diagnosis::OnUser {
            peer: 1,
            display: 1,
            side: Some(Side::Right),
        },
        Diagnosis::OnHidden {
            peer: 2,
            display: 30,
            class: Class::Closet,
            side: None,
        },
        Diagnosis::EndpointOffline { peer: 1 },
        Diagnosis::EdgeHeld {
            side: Side::Right,
            holder: 14,
            class: Class::Ours,
        },
        Diagnosis::NoLink,
        Diagnosis::Unreadable(Unreadable::Shape),
        Diagnosis::Ambiguous,
    ];
    let lines = diagnostics_lines(&inv, &all);
    assert_eq!(
        lines[0],
        "displays: user 1, ours 5, other-instance 1, closet 1, mirror-secondary 1"
    );
    assert_eq!(
        lines[1],
        "uc: peer#1 linked to user display (main), right edge"
    );
    assert_eq!(lines[2], "uc: peer#2 linked to closet display");
    for line in &lines {
        assert!(!uuid_shaped(line), "{line}");
        assert!(!line.contains("Retina") && !line.contains("Projector"));
        assert!(!line.contains(PEER) && !line.contains(HERE));
    }
}
