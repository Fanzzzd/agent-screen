use super::*;

#[test]
fn switching_sides_moves_every_display_when_none_is_busy() {
    let s = parked_right();
    let old = OldSide::new(&s, L, &[], &[]);
    assert!(old.frozen_ids().is_empty());
    assert!(old.thawed());
    assert!(!old.releases(20));
    let planned = plan(&as_fixed(&s, &old.frozen_ids()), L);
    let after = with_origins(&s, &planned);
    assert_eq!(planned.len(), 3);
    assert!(planned.iter().all(|&(_, (x, _))| x < 0.), "{planned:?}");
    assert!(outer_edge_is_users(&after, L));
    assert_plan_safe(&s);
}

#[test]
fn a_busy_display_freezes_the_whole_old_side() {
    // 21 holds a session. 20 attaches it to the user's screen; 22
    // attaches nothing. All three stay, and only a new display moves.
    let s = parked_right();
    let old = OldSide::new(&s, L, &[21], &[]);
    assert_eq!(old.frozen_ids(), vec![20, 21, 22]);
    assert!(!old.thawed() && !old.releases(20));
    assert!(plan(&as_fixed(&s, &old.frozen_ids()), L).is_empty());
    let mut s2 = s.clone();
    s2.push(ours(30, 1, 1280., 800.));
    let planned = plan(&as_fixed(&s2, &old.frozen_ids()), L);
    assert_eq!(planned, vec![(30, (-1280., -800.))]);
    let after = with_origins(&s2, &planned);
    assert!(connected(&after));
    for d in &s {
        assert_eq!(after.iter().find(|a| a.id == d.id).unwrap().rect, d.rect);
    }
    // A busy display at the corner freezes the spares beside it too.
    let old = OldSide::new(&s, L, &[20], &[]);
    assert!([20, 21, 22].iter().all(|&id| old.frozen(id)));
    // A display of ours not parked there is never frozen.
    assert!(!old.frozen(30));
}

#[test]
fn a_spare_with_a_stray_window_is_frozen_with_the_rest() {
    // 20 holds a stray window and attaches 21, which holds a session.
    // Tidy may not release 20 when it can't move the window back.
    let s = parked_right();
    let old = OldSide::new(&s, L, &[21], &[20]);
    assert!(old.frozen(20) && old.frozen(21) && old.frozen(22));
    assert!(!old.releases(20));
    // Only stray windows keep the old side: it goes all at once, by
    // release, so they come to the user's screen.
    let old = OldSide::new(&s, L, &[], &[21]);
    assert_eq!(old.frozen_ids(), vec![20, 21, 22]);
    assert!([20, 21, 22].iter().all(|&id| old.releases(id)));
    assert!(!old.releases(30) && !old.thawed());
}

#[test]
fn the_last_busy_display_ending_thaws_the_old_side() {
    let s = parked_right();
    let old = OldSide::new(&s, L, &[20, 21], &[]);
    // 21 ends while 20 still has a session: 21 stays, frozen.
    assert!(old.ending(21, false).frozen(21));
    // Both end: nothing busy is left, and everything crosses.
    let after = old.ending(21, false).ending(20, false);
    assert!(!after.frozen(21) && after.thawed());
    // 21 ends with a window left on it: frozen, then released with the
    // rest once no session is left.
    let windowed = OldSide::new(&s, L, &[21], &[]).ending(21, true);
    assert!(windowed.frozen(21) && windowed.releases(22));
    // A display on the new side ending changes nothing there.
    assert!(old.ending(30, true).frozen(20));
    assert!(!old.ending(30, true).releases(20));
}

#[test]
fn a_busy_display_in_the_users_way_is_not_on_the_old_side() {
    // Dragged against the user's right edge: unsafe on either side, so
    // the plan parks it as before.
    let s = vec![
        user(1, 0., 0., 2560., 1440.),
        at(20, 2560., 0., 1280., 800.),
    ];
    let old = OldSide::new(&s, L, &[20], &[]);
    assert!(old.frozen_ids().is_empty() && !old.thawed());
    assert_eq!(plan(&s, L), vec![(20, (-1280., -800.))]);
    // Already on the new side, busy or not: nothing is frozen.
    let s = vec![
        user(1, 0., 0., 2560., 1440.),
        at(20, -1280., -800., 1280., 800.),
    ];
    assert!(OldSide::new(&s, L, &[20], &[]).frozen_ids().is_empty());
    assert_eq!(plan(&s, L), vec![(20, (-1280., -800.))]);
}

#[test]
fn switching_back_mirrors_the_rule() {
    let mut s = mirrored(&parked_right());
    let old = OldSide::new(&s, R, &[21], &[]);
    assert_eq!(old.frozen_ids(), vec![20, 21, 22]);
    s.push(ours(30, 1, 1280., 800.));
    assert_eq!(
        plan(&as_fixed(&s, &old.frozen_ids()), R),
        vec![(30, (0., -800.))]
    );
    // On the side the user picked, nothing is ever frozen.
    let old = OldSide::new(&parked_right(), R, &[21], &[20]);
    assert!(old.frozen_ids().is_empty() && !old.thawed());
}

#[test]
fn a_new_display_restored_to_the_frozen_side_parks_on_the_current_side() {
    // 21 holds a session on the right. macOS restores the new display
    // 30 to the spot above 21, parked safely as the old side goes.
    let mut s = parked_right();
    s.push(at(30, 3840., -1600., 1280., 800.));
    let old = OldSide::new(&s, L, &[21], &[]);
    // Left to itself the old side would keep it: handed to an agent
    // there, or a spare that counts toward no pool.
    assert!(old.frozen(30));
    let arriving = old.arriving(&[30]);
    assert!(!arriving.frozen(30));
    assert_eq!(arriving.frozen_ids(), vec![20, 21, 22]);
    // The plan moves it, and only it, to the left.
    let planned = plan(&as_fixed(&s, &arriving.frozen_ids()), L);
    assert_eq!(planned, vec![(30, (-1280., -800.))]);
    let after = with_origins(&s, &planned);
    assert!(parked_safely(
        30,
        &as_fixed(&after, &arriving.frozen_ids()),
        L
    ));
    // Where macOS put it, it is not parked: the caller tries again or
    // releases it as unparked.
    assert!(!parked_safely(30, &as_fixed(&s, &arriving.frozen_ids()), L));
    // A new display alone there with nothing busy is not on a frozen
    // side either way.
    let s = vec![
        user(1, 0., 0., 2560., 1440.),
        at(30, 2560., -800., 1280., 800.),
    ];
    let old = OldSide::new(&s, L, &[], &[]).arriving(&[30]);
    assert!(!old.frozen(30) && !old.thawed());
    // Arriving on a side whose only busy display it would be: nothing
    // else there is frozen for its sake.
    let old = OldSide::new(&parked_right(), L, &[21], &[]).arriving(&[21]);
    assert!(old.frozen_ids().is_empty() && old.thawed());
}

#[test]
fn an_old_side_nobody_probed_since_the_change_stays_whole() {
    // The user changed the side while a probe was under way: its
    // window counts are from before, when nothing was on an old side.
    let s = parked_right();
    let old = OldSide::unprobed(&s, L, &[]);
    // A fresh probe might find a window on any of them: none is handed
    // out, released or moved, and the old side neither goes nor crosses.
    assert_eq!(old.frozen_ids(), vec![20, 21, 22]);
    assert!([20, 21, 22].iter().all(|&id| old.stays(id)));
    assert!(!old.releases(20) && !old.thawed());
    assert!(old.ending(21, false).frozen(21));
    assert!(old.busy_ids().is_empty());
    // The sessions it knows of are named all the same.
    assert_eq!(OldSide::unprobed(&s, L, &[21]).busy_ids(), vec![21]);
    // With nothing of ours on the old side there is nothing to keep.
    let s = vec![
        user(1, 0., 0., 2560., 1440.),
        at(20, -1280., -800., 1280., 800.),
    ];
    let old = OldSide::unprobed(&s, L, &[20]);
    assert!(old.frozen_ids().is_empty() && !old.stays(20) && !old.thawed());
}

#[test]
fn tidy_leaves_a_frozen_display_and_lets_the_whole_old_side_go() {
    let s = parked_right();
    // A session on 21: the spare 20, the ended 22 and a filler beside
    // them all stay.
    let old = OldSide::new(&s, L, &[21], &[]);
    assert!([20, 21, 22].iter().all(|&id| old.stays(id)));
    assert!(!old.stays(30));
    assert_eq!(old.busy_ids(), vec![21]);
    // Only a stray window on 20 keeps the side: all of it goes at once.
    let old = OldSide::new(&s, L, &[], &[20]);
    assert!(
        [20, 21, 22]
            .iter()
            .all(|&id| old.frozen(id) && !old.stays(id))
    );
    assert_eq!(old.busy_ids(), vec![20]);
    // Nothing busy: nothing stays, and the displays cross.
    let old = OldSide::new(&s, L, &[], &[]);
    assert!(!old.stays(20) && old.busy_ids().is_empty());
}
