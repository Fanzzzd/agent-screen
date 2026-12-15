use super::*;
use crate::held::Place;

/// The plan's eight examples, byte for byte.
#[test]
fn the_plans_examples_serialize_byte_for_byte() {
    let mut d = sessions();
    // Holder, someone waits.
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    d.turns.call_start(7, Some(123), Call::Read, 0);
    assert_eq!(
        json(&d.turn_entries(7, None, 40_000)),
        r#""turns":[{"w":123,"app":"WeCom","st":"use","n":1,"peer":"Codex · Send report","s":40}]"#
    );
    // Waiter.
    assert_eq!(
        json(&d.turn_entries(8, None, 40_000)),
        r#""turns":[{"w":123,"app":"WeCom","st":"wait","peer":"Claude Code · Watch WeCom","pst":"use","s":40}]"#
    );
    d.turns.call_end(7, Some(123), Call::Read, 40_000);
    // Watcher marks it free; the window is taken.
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    assert_eq!(d.turn_next(123, 40_000), Next::To(8, Why::Free));
    mv(&mut d, 8, Why::Free, 40_000);
    assert_eq!(
        json(&d.turn_entries(7, None, 40_000)),
        r#""turns":[{"w":123,"app":"WeCom","st":"away","peer":"Codex · Send report","s":0,"ev":"went","why":"free"}]"#
    );
    // Taker, arrived; then later replies.
    assert_eq!(
        json(&d.turn_entries(8, None, 40_000)),
        r#""turns":[{"w":123,"app":"WeCom","st":"use","from":"Claude Code · Watch WeCom","ev":"got","why":"free"}]"#
    );
    assert_eq!(
        json(&d.turn_entries(8, None, 41_000)),
        r#""turns":[{"w":123,"app":"WeCom","st":"use","from":"Claude Code · Watch WeCom"}]"#
    );
    // Watcher, still away.
    assert_eq!(
        json(&d.turn_entries(7, None, 135_000)),
        r#""turns":[{"w":123,"app":"WeCom","st":"away","peer":"Codex · Send report","s":95}]"#
    );
    // The taker goes idle: back.
    assert_eq!(d.turn_next(123, 158_000), Next::Back(7, Why::Idle));
    mv(&mut d, 7, Why::Idle, 158_000);
    assert_eq!(
        json(&d.turn_entries(7, None, 158_000)),
        r#""turns":[{"w":123,"app":"WeCom","st":"free","peer":"Codex · Send report","s":118,"ev":"back"}]"#
    );
    assert_eq!(
        json(&d.turn_entries(8, None, 158_000)),
        r#""turns":[{"w":123,"app":"WeCom","st":"gone","peer":"Claude Code · Watch WeCom","ev":"left","why":"idle"}]"#
    );
    // Heard once: nothing more to either.
    assert!(d.turn_entries(7, None, 159_000).is_empty());
    assert!(d.turn_entries(8, None, 159_000).is_empty());
}

#[test]
fn notes_go_only_with_got_and_back() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    mv(&mut d, 8, Why::Free, 0);
    let taker = d.turn_entries(8, None, 0);
    assert_eq!(
        notes(&taker).unwrap(),
        "It changed while away: look before you act. Pass turn: done when you finish; it goes back to Claude Code · Watch WeCom."
    );
    assert_eq!(notes(&d.turn_entries(7, None, 0)), None);
    assert_eq!(notes(&d.turn_entries(8, None, 1)), None);
}

#[test]
fn only_names_one_window_but_changes_ride_on_any_reply() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Done);
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    assert!(d.turn_entries(7, Some(999), 0).is_empty());
    assert_eq!(d.turn_entries(7, Some(123), 0).len(), 1);
    mv(&mut d, 8, Why::Done, 0);
    let e = d.turn_entries(7, Some(999), 0);
    assert_eq!((e[0].st, e[0].ev), (St::Gone, Some(Ev::Left)));
}

#[test]
fn no_entry_for_a_window_nobody_else_wants() {
    let mut d = sessions();
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    assert!(d.turn_entries(7, None, 0).is_empty());
    assert!(d.turn_entries(8, None, 0).is_empty());
    d.turns.prune(0);
    assert!(d.turns.slot(123).is_some(), "a free window keeps its turn");
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Use);
    d.turns.prune(0);
    assert!(d.turns.slot(123).is_none());
}

#[test]
fn a_launch_reads_held_with_the_holders_state() {
    let mut d = sessions();
    d.sessions.note_call_start("holder", 5_000);
    let held = d.held_by(8, wecom(), Some(7)).unwrap();
    let entry = d.turn_entry(&held, 123, "WeCom", 50_000).unwrap();
    assert_eq!(
        json(&[entry]),
        r#""turns":[{"w":123,"app":"WeCom","st":"held","peer":"Claude Code · Watch WeCom","pst":"use","s":45}]"#
    );
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    let entry = d.turn_entry(&held, 123, "WeCom", 50_000).unwrap();
    assert_eq!(entry.pst, Some(Pst::Free));
}

#[test]
fn the_idle_line_is_thirty_seconds() {
    let idle = |secs| holder_state(&Liveness::Idle { idle_secs: secs }, false);
    assert_eq!(idle(29), (Pst::Use, 29));
    assert_eq!(idle(30), (Pst::Idle, 30));
    assert_eq!(
        holder_state(&Liveness::InFlight { busy_secs: 300 }, false),
        (Pst::Use, 300)
    );
}

#[test]
fn no_held_entry_for_a_review_display() {
    let mut d = sessions();
    assert!(d.held_by(7, wecom(), Some(7)).is_none());
    d.end(7, EndReason::Finished);
    let held = d.held_by(8, wecom(), Some(7)).unwrap();
    assert_eq!(held.place, Place::Review);
    assert_eq!(d.turn_entry(&held, 123, "WeCom", 0), None);
}

#[test]
fn peer_cuts_the_title_at_forty_characters_and_escapes_text() {
    let long = "Compare the quarterly numbers across all regional offices";
    assert_eq!(
        peer("Codex", long),
        "Codex · Compare the quarterly numbers across all"
    );
    assert_eq!(peer("Codex", "Book flights  "), "Codex · Book flights");
    let mut entry = Entry::bare(1, "Say \"hi\"", St::Held);
    entry.peer = Some(peer("Codex", "任务"));
    let parsed: Value = serde_json::from_str(&serde_json::to_string(&entry).unwrap()).unwrap();
    assert_eq!(parsed["app"], "Say \"hi\"");
    assert_eq!(parsed["peer"], "Codex · 任务");
    assert_eq!(value(&[entry])[0]["st"], "held");
}

#[test]
fn structured_intent_and_holder_promise_ride_on_turns_entries() {
    let mut d = sessions();
    let w = 42;
    d.turns.set_turn_with(
        7,
        w,
        30,
        "Outlook",
        Turn::Free,
        Promise {
            in_seconds: Some(90),
            at_step_end: false,
        },
        Some("batch:   save   mail   attachments and more than forty characters total"),
        1_000,
    );
    // Purpose is normalized and capped at 40 chars.
    let holder_purpose = d
        .turns
        .slot(w)
        .unwrap()
        .purpose
        .as_deref()
        .unwrap()
        .to_string();
    assert_eq!(holder_purpose.chars().count(), PURPOSE_MAX);
    assert!(holder_purpose.starts_with("batch: save mail attachments"));

    // Asker joins with intent (long task, 120 s).
    let intent = Intent::from_raw(Some("export quarterly report"), Some(120));
    d.turn_join_with_intent(w, 7, 30, "Outlook", 8, intent, 10_000);
    // Holder is still busy within its 90 s promise.
    d.turns.touch(7, w, 10_000);
    assert_eq!(d.turn_next(w, 10_000), Next::Stay);

    // Waiter sees holder's purpose and remaining eta (~81 s).
    let waiter_entries = d.turn_entries(8, Some(w), 10_000);
    assert_eq!(waiter_entries.len(), 1);
    assert_eq!(waiter_entries[0].pst, Some(Pst::Use));
    assert_eq!(waiter_entries[0].eta, Some(81));
    assert_eq!(
        waiter_entries[0].purpose.as_deref(),
        Some(holder_purpose.as_str())
    );
    let waiter_json = serde_json::to_string(&waiter_entries[0]).unwrap();
    assert!(waiter_json.contains(r#""eta":81"#), "{waiter_json}");
    assert!(waiter_json.contains(r#""purpose":"#), "{waiter_json}");

    // Holder sees waiter's structured `want: {peer, purpose, s}`.
    let holder_entries = d.turn_entries(7, Some(w), 10_000);
    assert_eq!(holder_entries.len(), 1);
    let want = holder_entries[0].want.as_ref().expect("want present");
    assert_eq!(want.purpose.as_deref(), Some("export quarterly report"));
    assert_eq!(want.s, Some(120));
    let holder_json = serde_json::to_string(&holder_entries[0]).unwrap();
    assert!(
        holder_json.contains(
            r#""want":{"peer":"Codex · Send report","purpose":"export quarterly report","s":120}"#
        ),
        "{holder_json}"
    );

    // Once the 90 s promise matures (at 91_000 ms), the window yields even
    // though the holder touched it 1 s earlier.
    d.turns.touch(7, w, 90_000);
    assert_eq!(d.turn_next(w, 91_000), Next::To(8, Why::Free));
}

/// A later read of the same window keeps the change an earlier read told,
/// once; a window only the later read has is added (#542).
#[test]
fn merging_a_later_read_keeps_the_news_once() {
    let mut d = sessions();
    d.turn_join(123, 7, 30, "WeCom", 8, 0);
    d.turns.set_turn(7, 123, 30, "WeCom", Turn::Free);
    mv(&mut d, 8, Why::Free, 40_000);
    let mut first = d.turn_entries(8, None, 40_000);
    let later = d.turn_entries(8, None, 41_000);
    assert!(later[0].ev.is_none());
    merge(&mut first, &later);
    assert_eq!(
        json(&first),
        r#""turns":[{"w":123,"app":"WeCom","st":"use","from":"Claude Code · Watch WeCom","ev":"got","why":"free"}]"#
    );
    let other = Entry::bare(456, "Notes", St::Use);
    merge(&mut first, std::slice::from_ref(&other));
    assert_eq!(first.len(), 2);
    assert_eq!(first[1], other);
}
