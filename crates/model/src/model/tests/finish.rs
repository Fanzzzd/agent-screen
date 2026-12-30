use super::*;
use crate::model::Finish;

fn window(id: u32) -> WindowTarget {
    WindowTarget {
        pid: 40,
        window_id: id,
    }
}

#[test]
fn a_finished_display_ends_unless_its_agent_goes_on() {
    let mut d = displays();
    d.note_call_start("s", Some(7), 10);
    let last = d.last_call(7).unwrap();
    assert!(d.finish(7, last, Disposition::Close, &[]));
    // A call elsewhere, and another session's, leave it finished.
    d.note_call_start("s", None, 20);
    d.note_call_start("t", Some(7), 20);
    assert_eq!(d.finish_due(7, last), Finish::Now);
    d.note_call_start("s", Some(7), 30);
    assert_eq!(d.finish_due(7, last), Finish::Off);
    // A call that came while the finish was under way counts too.
    assert!(!d.finish(7, last, Disposition::Close, &[]));
}

#[test]
fn a_finished_display_waits_for_a_running_call_and_for_the_user() {
    let mut d = displays();
    let last = d.last_call(7).unwrap();
    let running = d.get(7).unwrap().running.clone();
    assert_eq!(d.finish_due(7, last), Finish::Later);
    drop(running);
    d.get_mut(7).unwrap().takeover = true;
    assert_eq!(d.finish_due(7, last), Finish::Later);
    d.get_mut(7).unwrap().takeover = false;
    assert_eq!(d.finish_due(7, last), Finish::Now);
    d.end(7, EndReason::ClosedByUser);
    assert_eq!(d.finish_due(7, last), Finish::Off);
}

#[test]
fn finishing_marks_every_window_but_the_users() {
    let mut d = displays();
    let display = d.get_mut(7).unwrap();
    display.set_disposition(window(1), Disposition::Keep);
    display.set_disposition(window(2), Disposition::Keep);
    display.records.get_mut(&2).unwrap().origin = Origin::HandedOver;
    display.user_made.insert(3);
    display.returned.insert(4);
    let last = d.last_call(7).unwrap();
    let shown = [window(3), window(4), window(5)];
    assert!(d.finish(7, last, Disposition::Close, &shown));
    let marked: Vec<_> = d
        .get(7)
        .unwrap()
        .records
        .iter()
        .map(|(id, r)| (*id, r.disposition))
        .collect();
    assert_eq!(
        marked,
        [
            (1, Some(Disposition::Close)),
            (2, Some(Disposition::Keep)),
            (5, Some(Disposition::Close)),
        ]
    );
}
