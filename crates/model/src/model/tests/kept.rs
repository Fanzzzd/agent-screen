use super::*;

/// The same displays in the next run of the app, through the text that
/// carries them there. `gone` lost its handle on the way.
fn restarted(d: &Displays<()>, gone: Option<DisplayId>) -> Displays<()> {
    let text = serde_json::to_string(&d.kept()).unwrap();
    let mut next = Displays::default();
    next.restore(
        serde_json::from_str(&text).unwrap(),
        |id| (Some(id) != gone).then_some(()),
        1_000,
    );
    next
}

#[test]
fn a_session_finds_its_display_and_windows_after_a_restart() {
    let mut d = displays();
    d.get_mut(7).unwrap().started.insert(40);
    over(&mut d, 7, users(9), &Authority::User).unwrap();
    let record = d.get_mut(7).unwrap().records.get_mut(&9).unwrap();
    record.disposition = Some(Disposition::Keep);
    let before = d.kept();
    let mut next = restarted(&d, None);

    assert_eq!(next.kept(), {
        let mut same = before;
        same.displays[0].owner.as_mut().unwrap().connection = 0;
        same
    });
    assert_eq!(next.of_session("s"), [7]);
    assert_eq!(next.rebind_disconnected("s", 5, 2_000), [7]);
    let display = next.get(7).unwrap();
    assert_eq!(display.owner.as_ref().unwrap().connection, 5);
    assert!(!display.awaits_client && display.disconnected_at_ms.is_none());
}

#[test]
fn a_kept_display_waits_for_its_session_as_long_as_the_client_runs() {
    let mut next = restarted(&displays(), None);
    assert!(next.expire_disconnected(u64::MAX, 2_000).is_empty());
    assert_eq!(
        next.holder_status_at(7, 50_000).unwrap().liveness,
        crate::session::Liveness::Idle { idle_secs: 49 }
    );
    assert!(!next.stop_awaiting(50_000, |_| true));
    assert!(next.expire_disconnected(u64::MAX, 2_000).is_empty());
}

#[test]
fn a_client_that_left_during_the_restart_has_the_grace_period_to_come_back() {
    let mut gone = restarted(&displays(), None);
    assert!(gone.stop_awaiting(50_000, |_| false));
    assert!(!gone.stop_awaiting(50_001, |_| false));
    assert!(gone.expire_disconnected(51_999, 2_000).is_empty());
    assert_eq!(gone.expire_disconnected(52_000, 2_000), [7]);

    let mut back = restarted(&displays(), None);
    back.stop_awaiting(50_000, |_| false);
    assert_eq!(back.rebind_disconnected("s", 5, 51_000), [7]);
    assert!(back.expire_disconnected(u64::MAX, 2_000).is_empty());
}

#[test]
fn a_display_under_review_stays_under_review() {
    let mut d = displays();
    d.end(7, EndReason::Finished);
    let mut next = restarted(&d, None);
    assert_eq!(next.get(7).unwrap().ended, Some(EndReason::Finished));
    assert!(next.of_session("s").is_empty());
    assert!(next.rebind_disconnected("s", 5, 2_000).is_empty());
    assert!(next.for_session("s").is_none());
}

#[test]
fn the_user_keeps_the_display_they_took_over() {
    let mut d = displays();
    d.begin_takeover(7);
    assert!(restarted(&d, None).get(7).unwrap().takeover);
}

#[test]
fn two_displays_keep_their_titles_and_later_ones_get_other_lifetimes() {
    let mut d = displays();
    d.add(8, "Agent Screen 2".into(), DEFAULT_SIZE, owner(1), ());
    let labels: Vec<String> = d.list.iter().map(Display::label).collect();
    let mut next = restarted(&d, None);
    let kept: Vec<String> = next.list.iter().map(Display::label).collect();
    assert_eq!(kept, labels);
    let last = next.list.iter().map(|d| d.lifetime).max().unwrap();
    next.add(9, "Agent Screen 3".into(), DEFAULT_SIZE, None, ());
    assert!(next.get(9).unwrap().lifetime > last);
}

#[test]
fn a_display_that_went_away_is_left_out() {
    let mut d = displays();
    d.add(8, "Agent Screen 2".into(), DEFAULT_SIZE, None, ());
    let next = restarted(&d, Some(7));
    assert!(next.get(7).is_none() && next.for_session("s").is_none());
    assert!(!next.get(8).unwrap().awaits_client);
}
