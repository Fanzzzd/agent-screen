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
    items.push(Plist::Int(i64::try_from(entries.len()).unwrap()));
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

fn on_user(peer: usize, display: DisplayId, side: Option<Side>) -> Diagnosis {
    Diagnosis::OnUser {
        peer,
        display,
        side,
    }
}

fn on_hidden(peer: usize, display: DisplayId, class: Class, side: Option<Side>) -> Diagnosis {
    Diagnosis::OnHidden {
        peer,
        display,
        class,
        side,
    }
}

fn edge_held(side: Side, holder: DisplayId, class: Class) -> Diagnosis {
    Diagnosis::EdgeHeld {
        side,
        holder,
        class,
    }
}

fn diag(inv: &Inventory, links: Vec<Link>) -> Vec<Diagnosis> {
    diagnose(Ok(links), inv)
}

fn diag_dev(links: Vec<Link>) -> Vec<Diagnosis> {
    diag(&developer(), links)
}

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
    fn edit_node(mut n: Plist, edit: impl FnOnce(&mut Vec<Plist>)) -> Stored {
        if let Plist::Array(items) = &mut n {
            edit(items);
        }
        stored(3, 2, 2, vec![n])
    }

    let good = || node(2, 1, &[1], vec![link_entry(1, PEER, "A", HERE, "B")]);
    let s = |n| stored(3, 2, 2, vec![n]);
    let raw = |configuration, configuration_id| Stored {
        configuration,
        configuration_id,
    };
    let edit_entry = |edit: fn(&mut Vec<Plist>)| {
        edit_node(good(), |items| {
            if let Some(Plist::Array(entry)) = items.last_mut() {
                edit(entry);
            }
        })
    };
    let mut no_heap = stored(3, 2, 2, vec![]);
    if let Some(Plist::Dict(entries)) = &mut no_heap.configuration {
        entries.retain(|(k, _)| k != "heap");
    }
    let cases = [
        (stored(2, 2, 2, vec![good()]), Unreadable::Version),
        (s(node(9, 1, &[1], vec![])), Unreadable::HeadMissing),
        (stored(3, 2, 7, vec![good()]), Unreadable::Head),
        (s(node(2, 9, &[1], vec![])), Unreadable::Kind),
        (s(node(2, 1, &[], vec![])), Unreadable::Shape),
        (s(node(2, 1, &[1, 3, 4], vec![])), Unreadable::Shape),
        // Short entry, wrong-typed entry field, bad count, negative count, tiny node.
        (
            edit_entry(|e| {
                e.pop();
            }),
            Unreadable::Entry,
        ),
        (edit_entry(|e| e[2] = Plist::Int(1)), Unreadable::Entry),
        (
            edit_node(good(), |i| i[4] = Plist::Int(3)),
            Unreadable::Shape,
        ),
        (
            edit_node(node(2, 1, &[1], vec![]), |i| i[4] = Plist::Int(-1)),
            Unreadable::Shape,
        ),
        (s(Plist::Array(vec![digest(2)])), Unreadable::Shape),
        // Missing heap, non-dict config, or only one of the key pair.
        (no_heap, Unreadable::HeadMissing),
        (
            raw(Some(Plist::Other), Some(vec![2; DIGEST])),
            Unreadable::Version,
        ),
        (raw(None, Some(vec![2; DIGEST])), Unreadable::Keys),
        (raw(s(good()).configuration, None), Unreadable::Keys),
    ];
    for (input, expected) in cases {
        assert_eq!(decode(&input), Err(expected));
    }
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
    let d = diag(&inv, vec![link(1, (PEER, away()), (HERE, uuid(1)))]);
    assert_eq!(d, [on_user(1, 1, None)]);
    assert!(!d[0].needs_fix());
    assert_eq!(recommended_side(&d), None);
    let d = diag(&inv, vec![link(1, (HERE, uuid(1)), (PEER, away()))]);
    assert_eq!(d, [on_user(1, 1, None)]);
    assert_eq!(recommended_side(&d), None);

    // Once this Mac has a unique (non-built-in) user display, the side
    // is proven and Auto parks away from it.
    let mut with_ext = developer();
    let mut ext = display(2, Class::User, 1728., 0., 2560., 1440.);
    ext.name = "Studio Display".into();
    with_ext.displays.push(ext);
    let d = diag(&with_ext, vec![link(1, (PEER, away()), (HERE, uuid(2)))]);
    assert_eq!(d, [on_user(1, 2, Some(Side::Right))]);
    assert_eq!(recommended_side(&d), Some(Side::Left));
    let d = diag(&with_ext, vec![link(1, (HERE, uuid(2)), (PEER, away()))]);
    assert_eq!(d, [on_user(1, 2, Some(Side::Left))]);
    assert_eq!(recommended_side(&d), Some(Side::Right));
}

#[test]
fn an_unverified_edge_names_no_side() {
    let d = diag_dev(vec![link(3, (PEER, away()), (HERE, uuid(1)))]);
    assert_eq!(d, [on_user(1, 1, None)]);
}

#[test]
fn the_developers_closet_link_is_on_hidden_even_with_a_shared_built_in_uuid() {
    // The peer's built-in display has the same UUID as this Mac's.
    let d = diag_dev(vec![link(1, (PEER, uuid(1)), (HERE, uuid(30)))]);
    assert_eq!(d, [on_hidden(1, 30, Class::Closet, Some(Side::Right))]);
    assert!(d[0].needs_fix());
    assert_eq!(d[0].park_instead(), None);
    // The other Mac sits right of the closet: Auto parks on the left.
    assert_eq!(recommended_side(&d), Some(Side::Left));
}

#[test]
fn auto_parks_away_from_every_peer_with_a_known_side() {
    let user = |side| on_user(1, 1, side);
    let hidden = |side| on_hidden(2, 30, Class::Closet, side);
    assert_eq!(
        recommended_side(&[user(Some(Side::Right))]),
        Some(Side::Left)
    );
    assert_eq!(
        recommended_side(&[hidden(Some(Side::Left))]),
        Some(Side::Right)
    );
    // Two links on one side agree; an unknown side doesn't count.
    assert_eq!(
        recommended_side(&[
            user(Some(Side::Right)),
            hidden(None),
            hidden(Some(Side::Right))
        ]),
        Some(Side::Left)
    );
    // Peers on both sides: no side is free.
    assert_eq!(
        recommended_side(&[user(Some(Side::Right)), hidden(Some(Side::Left))]),
        None
    );
    // No link, or none with a side.
    assert_eq!(recommended_side(&[]), None);
    assert_eq!(recommended_side(&[Diagnosis::NoLink]), None);
    assert_eq!(recommended_side(&[user(None)]), None);
    assert_eq!(
        recommended_side(&[edge_held(Side::Right, 10, Class::Ours)]),
        None
    );
    assert_eq!(
        recommended_side(&[Diagnosis::EndpointOffline { peer: 1 }]),
        None
    );
}

#[test]
fn a_learned_device_settles_which_end_is_local() {
    // The second link shows HERE alone resolving, so in the first the
    // closet end is ours and the side is known.
    let d = diag_dev(vec![
        link(1, (PEER, uuid(1)), (HERE, uuid(30))),
        link(0, ("THIRD", away()), (HERE, uuid(10))),
    ]);
    assert_eq!(d[0], on_hidden(1, 30, Class::Closet, Some(Side::Right)));
    assert_eq!(d[1], on_hidden(2, 10, Class::Ours, None));
}

#[test]
fn a_shared_built_in_display_teaches_no_device() {
    // A same-model peer's link from its built-in display to an iPad
    // resolves at one end only, yet says nothing about this Mac.
    let d = diag_dev(vec![
        link(1, (PEER, uuid(1)), (HERE, uuid(30))),
        link(1, (PEER, uuid(1)), ("IPAD", away())),
    ]);
    // The closet tells the ends apart, so the side is known even so.
    assert_eq!(d[0], on_hidden(1, 30, Class::Closet, Some(Side::Right)));
}

#[test]
fn two_resolved_ends_neither_built_in_are_ambiguous() {
    let inv = developer();
    assert_eq!(
        diag(&inv, vec![link(1, (PEER, uuid(10)), (HERE, uuid(30)))]),
        [Diagnosis::Ambiguous]
    );
    assert_eq!(
        diag(&inv, vec![link(1, (PEER, uuid(30)), (HERE, uuid(30)))]),
        [on_hidden(1, 30, Class::Closet, None)]
    );
}

#[test]
fn a_link_on_an_agent_display_is_on_hidden() {
    let inv = developer();
    for (id, class) in [(12, Class::Ours), (20, Class::OtherInstance)] {
        let d = diag(&inv, vec![link(1, (PEER, away()), (HERE, uuid(id)))]);
        assert_eq!(d, [on_hidden(1, id, class, Some(Side::Right))]);
    }
}

#[test]
fn a_link_to_no_display_here_is_endpoint_offline() {
    let d = diag_dev(vec![link(1, (PEER, away()), (HERE, away()))]);
    assert_eq!(d, [Diagnosis::EndpointOffline { peer: 1 }]);
    assert!(d[0].needs_fix());
}

#[test]
fn a_link_between_two_other_macs_is_skipped() {
    let d = diag_dev(vec![
        link(1, (PEER, away()), (HERE, uuid(1))),
        link(1, ("THIRD", away()), ("FOURTH", away())),
    ]);
    assert_eq!(d, [on_user(1, 1, None)]);
}

#[test]
fn two_peers_at_once_get_a_line_each() {
    let d = diag_dev(vec![
        link(1, (PEER, away()), (HERE, uuid(1))),
        link(1, (HERE, uuid(30)), ("SECOND-PEER", away())),
    ]);
    assert_eq!(
        d,
        [
            on_user(1, 1, Some(Side::Right)),
            on_hidden(2, 30, Class::Closet, Some(Side::Left)),
        ]
    );
}

#[test]
fn no_link_names_a_hidden_edge_holder_and_where_to_park() {
    let d = diag_dev(vec![]);
    assert_eq!(d, [edge_held(Side::Right, 14, Class::Ours)]);
    assert_eq!(d[0].park_instead(), Some(Side::Left));
    assert!(d[0].needs_fix());
    let closet = Inventory::new(vec![
        display(1, Class::User, 0., 0., 1000., 800.),
        display(2, Class::Closet, 1000., 800., 1000., 800.),
    ]);
    let d = diag(&closet, vec![]);
    assert_eq!(d[0].park_instead(), None);
    assert!(d[0].needs_fix());
}

#[test]
fn no_link_with_both_edges_the_users_is_plain() {
    let inv = Inventory::new(vec![display(1, Class::User, 0., 0., 1000., 800.)]);
    assert_eq!(diag(&inv, vec![]), [Diagnosis::NoLink]);
}

#[test]
fn unreadable_and_ambiguous_show_no_fix() {
    let d = diagnose(Err(Unreadable::Version), &developer());
    assert_eq!(d, [Diagnosis::Unreadable(Unreadable::Version)]);
    assert!(!d[0].needs_fix());
    let mut asleep = Inventory::new(vec![display(1, Class::User, 0., 0., 1000., 800.)]);
    asleep.displays[0].active = false;
    assert_eq!(
        diag(&asleep, vec![]),
        [Diagnosis::NoLink, Diagnosis::Ambiguous]
    );
}

#[test]
fn fix_targets_the_users_screen_at_the_known_side() {
    let mut inv = developer();
    // A second user display left of the built-in.
    inv.displays
        .push(display(2, Class::User, -1920., 0., 1920., 1080.));
    let target = |d: &Diagnosis| d.fix_target(&inv).map(|(d, s)| (d.id(), s));
    assert_eq!(
        target(&edge_held(Side::Right, 14, Class::Ours)),
        Some((1, Some(Side::Right)))
    );
    assert_eq!(
        target(&on_hidden(1, 30, Class::Closet, Some(Side::Left))),
        Some((2, Some(Side::Left)))
    );
    assert_eq!(
        target(&Diagnosis::EndpointOffline { peer: 1 }),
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
        on_user(1, 1, Some(Side::Right)),
        on_hidden(2, 30, Class::Closet, None),
        Diagnosis::EndpointOffline { peer: 1 },
        edge_held(Side::Right, 14, Class::Ours),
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
