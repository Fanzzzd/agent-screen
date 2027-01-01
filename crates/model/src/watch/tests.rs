use super::*;
use crate::tree::TruncationReasons;
use serde_json::json;

const BEFORE: &str = "\
[0] group \"Messages\"
  [1] statictext value=\"hello\" at (40,20) 300×20
  [2] statictext value=\"Sending…\" at (40,40) 300×20
[3] button \"Send\" disabled at (600,20) 80×24
[4] statictext value=\"Status: idle\" at (600,60) 200×20";

fn conditions(v: &Value) -> Conditions {
    Conditions::from_json(v).unwrap()
}

#[test]
fn no_condition_means_any_change() {
    let c = conditions(&Value::Null);
    assert_eq!(
        c,
        Conditions {
            changed: true,
            appears: None,
            disappears: None
        }
    );
    assert!(check(&c, BEFORE, BEFORE, false).is_empty());
    let moved = BEFORE.replace("at (40,20)", "at (40,22)");
    assert_eq!(check(&c, BEFORE, &moved, false), vec![Fired::Changed]);
}

#[test]
fn appears_or_disappears_alone_ignores_other_changes() {
    let c = conditions(&json!({ "appears": { "text": "Delivered" } }));
    assert!(!c.changed);
    let status = BEFORE.replace("Status: idle", "Status: sending");
    assert!(check(&c, BEFORE, &status, false).is_empty());
    let both = conditions(&json!({ "changed": true, "appears": { "text": "Delivered" } }));
    assert_eq!(check(&both, BEFORE, &status, false), vec![Fired::Changed]);
}

#[test]
fn conditions_are_checked_strictly() {
    let bad = |v: Value| Conditions::from_json(&v).unwrap_err();
    assert!(bad(json!({ "changed": false })).contains("nothing to wait for"));
    assert!(bad(json!({ "appears": {} })).contains("role, text or both"));
    assert!(bad(json!({ "appears": { "role": "  " } })).contains("role, text or both"));
    assert!(bad(json!({ "appears": { "value": "x" } })).contains("not value"));
    assert!(bad(json!({ "appear": { "text": "x" } })).contains("unknown condition"));
    assert!(bad(json!({ "appears": "Delivered" })).contains("object"));
    assert!(bad(json!({ "changed": "yes" })).contains("true or false"));
    let c = conditions(&json!({ "disappears": { "role": "AXProgressIndicator" } }));
    assert_eq!(
        c.disappears.unwrap().role.as_deref(),
        Some("progressindicator")
    );
}

#[test]
fn a_sent_message_fires_appeared_and_disappeared_with_its_elements() {
    let after = "\
[0] group \"Messages\"
  [1] statictext value=\"hello\" at (40,20) 300×20
  [5] statictext value=\"Delivered\" at (40,40) 300×20
[3] button \"Send\" at (600,20) 80×24
[4] statictext value=\"Status: sent\" at (600,60) 200×20";
    let c = conditions(&json!({
        "appears": { "role": "statictext", "text": "delivered" },
        "disappears": { "text": "sending" }
    }));
    assert_eq!(
        check(&c, BEFORE, after, false),
        vec![
            Fired::Appeared(vec![
                "[5] statictext value=\"Delivered\" at (40,40) 300×20".into()
            ]),
            Fired::Disappeared(vec![
                "[2] statictext value=\"Sending…\" at (40,40) 300×20".into()
            ]),
        ]
    );
    // The role must match too, as role or subrole.
    let button = conditions(&json!({ "appears": { "role": "button", "text": "Delivered" } }));
    assert!(check(&button, BEFORE, after, false).is_empty());
    let sub = "[7] button(switch) \"Wi-Fi\" at (1,1) 2×2";
    assert!(
        Match::from_json("appears", &json!({ "role": "switch" }))
            .unwrap()
            .unwrap()
            .matches(sub)
    );
}

#[test]
fn a_rebuilt_list_is_no_appearance_but_a_second_equal_row_is() {
    let c = conditions(&json!({ "appears": { "text": "Delivered" } }));
    let one = "[1] row\n  [2] statictext value=\"Delivered\" at (1,1) 2×2";
    let rebuilt = "[8] row\n  [9] statictext value=\"Delivered\" at (1,5) 2×2";
    assert!(check(&c, one, rebuilt, false).is_empty());
    let two = format!("{one}\n[3] row\n  [4] statictext value=\"Delivered\" at (1,9) 2×2");
    assert_eq!(
        check(&c, one, &two, false),
        vec![Fired::Appeared(vec![
            "[4] statictext value=\"Delivered\" at (1,9) 2×2".into()
        ])]
    );
}

#[test]
fn focus_enabled_state_and_position_are_not_appearances() {
    let c = conditions(&json!({ "appears": { "role": "button", "text": "Send" } }));
    let enabled = BEFORE.replace(
        "\"Send\" disabled at (600,20)",
        "\"Send\" focused at (610,20)",
    );
    assert!(check(&c, BEFORE, &enabled, false).is_empty());
}

#[test]
fn a_changed_tooltip_is_another_text_but_not_another_element() {
    let play = "[1] button help=\"Play\" focused at (1,1) 2×2";
    let pause = "[1] button help=\"Pause\" at (1,1) 2×2";
    for when in ["appears", "disappears"] {
        let c = conditions(&json!({ when: { "role": "button" } }));
        assert!(check(&c, play, pause, false).is_empty(), "{when}");
    }
    let c = conditions(&json!({ "appears": { "text": "pause" } }));
    assert_eq!(
        check(&c, play, pause, false),
        vec![Fired::Appeared(vec![pause.into()])]
    );
}

#[test]
fn text_matches_label_and_value_not_the_role_or_frame() {
    let m = Match::from_json("appears", &json!({ "text": "button" }))
        .unwrap()
        .unwrap();
    assert!(!m.matches("[3] button \"Send\" at (600,20) 80×24"));
    let m = Match::from_json("appears", &json!({ "text": "600" }))
        .unwrap()
        .unwrap();
    assert!(!m.matches("[3] button \"Send\" at (600,20) 80×24"));
    assert!(m.matches("[3] statictext value=\"600 items\" at (1,1) 2×2"));
    // Not an element line.
    assert!(!m.matches("Menu bar (press a title to list its items): 600"));
    assert_eq!(
        count(
            &m,
            "[1] statictext value=\"600\"\n[2] statictext value=\"601\""
        ),
        1
    );
}

#[test]
fn timeouts_default_clamp_and_refuse_negatives() {
    assert_eq!(timeout(None).unwrap(), Duration::from_secs(30));
    assert_eq!(timeout(Some(5.5)).unwrap(), Duration::from_millis(5500));
    assert_eq!(timeout(Some(0.0)).unwrap(), Duration::ZERO);
    assert_eq!(timeout(Some(900.0)).unwrap(), Duration::from_secs(120));
    assert!(timeout(Some(-1.0)).is_err());
    assert!(timeout(Some(f64::NAN)).is_err());
}

#[test]
fn reads_take_at_most_a_quarter_of_the_time_and_back_off_when_quiet() {
    assert_eq!(poll_gap(Duration::from_millis(40), 0), POLL);
    assert_eq!(
        poll_gap(Duration::from_millis(400), 0),
        Duration::from_millis(1200)
    );
    assert_eq!(poll_gap(Duration::from_secs(2), 0), Duration::from_secs(6));
    assert_eq!(
        poll_gap(Duration::from_millis(40), 5),
        Duration::from_millis(1000)
    );
    assert_eq!(poll_gap(Duration::from_millis(40), 100), MAX_QUIET_GAP);
    assert_eq!(
        poll_gap(Duration::from_secs(1), 100),
        Duration::from_secs(3)
    );
}

#[test]
fn nothing_disappears_past_the_element_budget() {
    let c = conditions(
        &json!({ "disappears": { "text": "sending" }, "appears": { "text": "Delivered" } }),
    );
    let pushed = BEFORE.replace(
        "  [2] statictext value=\"Sending…\" at (40,40) 300×20\n",
        "",
    );
    assert_eq!(check(&c, BEFORE, &pushed, false).len(), 1);
    assert!(check(&c, BEFORE, &pushed, true).is_empty());
    // Appearing still counts in a cut read against a complete baseline.
    let more = format!("{pushed}\n[9] statictext value=\"Delivered\"");
    assert_eq!(
        check(&c, BEFORE, &more, true),
        vec![Fired::Appeared(vec![
            "[9] statictext value=\"Delivered\"".into()
        ])]
    );
}

#[test]
fn a_cut_read_turns_disappears_off_for_that_read_only() {
    let c = conditions(&json!({ "disappears": { "text": "sending" } }));
    let read =
        |tree: &str, truncated| Read::new(tree, Completeness::from_legacy_truncated(truncated));
    let gone = BEFORE.replace(
        "  [2] statictext value=\"Sending…\" at (40,40) 300×20\n",
        "",
    );
    // A window that shrank below the budget: its cut baseline was
    // stored with the cut, the reads since aren't cut.
    let mut shrunk = Watch::new(c.clone(), Some(read(BEFORE, true)));
    assert!(
        shrunk.read(read(&gone, false)).is_empty(),
        "the baseline was cut"
    );
    assert!(shrunk.any_cut() && !shrunk.last().unwrap().is_truncated());
    // The next wait starts from that uncut read and fires.
    let mut next = Watch::new(c.clone(), Some(read(BEFORE, false)));
    assert_eq!(next.read(read(&gone, false)).len(), 1);
    // Within one wait: a cut read fires nothing, the next uncut one does.
    let mut one = Watch::new(c, None);
    assert!(
        one.read(read(BEFORE, false)).is_empty(),
        "the first read is the baseline"
    );
    assert!(one.read(read(&gone, true)).is_empty());
    assert_eq!(
        one.read(read(&gone, false)),
        vec![Fired::Disappeared(vec![
            "[2] statictext value=\"Sending…\" at (40,40) 300×20".into()
        ])]
    );
    assert!(one.any_cut());
    assert_eq!(one.quiet(), 1);
    assert!(one.changes().is_some() && !one.disappears_absent());
}

#[test]
fn truncated_read_never_fires_changed_on_omitted_nodes_or_emits_deletions() {
    let c = conditions(&Value::Null); // changed: true
    let partial = "[0] group \"Messages\"\n  [1] statictext value=\"hello\" at (40,20) 300×20";
    let mut watch = Watch::new(c, Some(TreeSnapshot::complete(BEFORE)));
    let trunc = TreeSnapshot::truncated(partial, TruncationReasons::NODE_CAP);
    assert!(
        watch.read(trunc).is_empty(),
        "omitted nodes must not fire Changed"
    );
    assert_eq!(watch.changes(), None);
    assert_eq!(
        watch.any_completeness(),
        Completeness::Truncated(TruncationReasons::NODE_CAP)
    );
    // An edit in the visited prefix still fires Changed without bogus `-` lines.
    let edited = format!("{partial}\n[9] statictext value=\"New\"");
    assert_eq!(
        watch.read(TreeSnapshot::truncated(
            edited,
            TruncationReasons::PARTIAL_READ
        )),
        vec![Fired::Changed]
    );
    assert_eq!(
        watch.changes().as_deref(),
        Some("+ [9] statictext value=\"New\"")
    );
    assert_eq!(
        watch.any_completeness(),
        Completeness::Truncated(TruncationReasons::NODE_CAP | TruncationReasons::PARTIAL_READ)
    );
}

#[test]
fn recovery_from_truncated_baseline_promotes_without_false_fires_and_enables_disappears() {
    let partial = "\
[0] group \"Messages\"
  [1] statictext value=\"hello\" at (40,20) 300×20
  [2] statictext value=\"Sending…\" at (40,40) 300×20";
    let recovered = format!("{BEFORE}\n  [9] statictext value=\"Delivered\" at (40,60) 300×20");

    // 1. Recovery read revealing previously unseen `[3]`, `[4]`, `[9]` must NOT falsely fire
    //    `appeared` or `changed`, and must promote the baseline to Complete.
    let c_appear_and_change = conditions(&json!({
        "changed": true,
        "appears": { "text": "Delivered" },
        "disappears": { "text": "sending" }
    }));
    let mut watch = Watch::new(
        c_appear_and_change,
        Some(TreeSnapshot::truncated(
            partial,
            TruncationReasons::NODE_CAP,
        )),
    );
    assert!(
        !watch.disappears_absent(),
        "truncated baseline must not claim disappears target was absent"
    );
    assert!(
        watch.read(TreeSnapshot::complete(&recovered)).is_empty(),
        "unseen nodes on recovery must not falsely fire Appeared or Changed"
    );
    assert_eq!(watch.changes(), None);

    // 2. Subsequent complete reads compare against the promoted complete baseline:
    //    `disappears` now works within the same wait!
    let gone = recovered.replace(
        "  [2] statictext value=\"Sending…\" at (40,40) 300×20\n",
        "",
    );
    assert_eq!(
        watch.read(TreeSnapshot::complete(&gone)),
        vec![
            Fired::Disappeared(vec![
                "[2] statictext value=\"Sending…\" at (40,40) 300×20".into()
            ]),
            Fired::Changed,
        ]
    );
    assert_eq!(
        watch.changes().as_deref(),
        Some("- [2] statictext value=\"Sending…\" at (40,40) 300×20")
    );

    // 3. A visited element mutating to match `appears` during recovery still fires `Appeared`.
    let c_appear = conditions(&json!({ "appears": { "text": "Delivered" } }));
    let mut visited_watch = Watch::new(
        c_appear,
        Some(TreeSnapshot::truncated(
            partial,
            TruncationReasons::PARTIAL_READ,
        )),
    );
    let mutated = partial.replace("Sending…", "Delivered");
    assert_eq!(
        visited_watch.read(TreeSnapshot::complete(&mutated)),
        vec![Fired::Appeared(vec![
            "[2] statictext value=\"Delivered\" at (40,40) 300×20".into()
        ])]
    );
}

#[test]
fn promotion_preserves_observable_edits_on_unrelated_timeout_without_fake_additions() {
    // Waiting for an unrelated condition while [1] changes A -> B during recovery.
    let c_unrelated = conditions(&json!({ "appears": { "text": "NeverAppears" } }));
    let mut watch = Watch::new(
        c_unrelated,
        Some(TreeSnapshot::truncated(
            "[1] button \"A\"",
            TruncationReasons::NODE_CAP,
        )),
    );
    // Complete recovery reveals unseen [2] and edits visited [1] A -> B; condition doesn't fire.
    let recovered = TreeSnapshot::complete("[1] button \"B\"\n[2] statictext \"UnseenBefore\"");
    assert!(watch.read(recovered.clone()).is_empty());
    // Wait times out on the same tree: observable edit [1] A -> B MUST still be reported,
    // while unseen recovery node [2] MUST NOT appear as a fake `+` addition.
    assert!(watch.read(recovered).is_empty());
    assert_eq!(watch.changes().as_deref(), Some("~ [1] button \"B\""));

    // Subsequent edit on the promoted node [2] (even via a truncated read) is also reported
    // alongside the earlier edit on [1], with zero fake `-` deletions.
    let later_partial = TreeSnapshot::truncated(
        "[1] button \"B\"\n[2] statictext \"Updated\"",
        TruncationReasons::PARTIAL_READ,
    );
    assert!(watch.read(later_partial).is_empty());
    assert_eq!(
        watch.changes().as_deref(),
        Some("~ [1] button \"B\"\n~ [2] statictext \"Updated\"")
    );
}

#[test]
fn intermediate_partial_reads_preserve_first_seen_lines_across_promotion_and_reversion() {
    // 1. Unrelated condition: partial [1] A -> partial [2] B -> complete [1] A, [2] C, [3] Unseen.
    //    Observable B -> C edit must be reported with zero fake `+` additions, and reverting
    //    C -> B produces no spurious diff.
    let c_unrelated = conditions(&json!({ "appears": { "text": "NeverAppears" } }));
    let mut watch = Watch::new(
        c_unrelated,
        Some(TreeSnapshot::truncated(
            "[1] button \"A\"",
            TruncationReasons::NODE_CAP,
        )),
    );
    assert!(
        watch
            .read(TreeSnapshot::truncated(
                "[2] statictext \"B\"",
                TruncationReasons::PARTIAL_READ,
            ))
            .is_empty()
    );
    assert!(
        watch
            .read(TreeSnapshot::complete(
                "[1] button \"A\"\n[2] statictext \"C\"\n[3] statictext \"Unseen\"",
            ))
            .is_empty()
    );
    assert_eq!(watch.changes().as_deref(), Some("~ [2] statictext \"C\""));

    // Reverting [2] C -> B leaves no net change from first-seen lines.
    assert!(
        watch
            .read(TreeSnapshot::complete(
                "[1] button \"A\"\n[2] statictext \"B\"\n[3] statictext \"Unseen\"",
            ))
            .is_empty()
    );
    assert_eq!(watch.changes(), None);

    // 2. `changed: true`: partial [1] A -> partial [2] B (unseen, no fire) -> complete [2] C
    //    must fire `Changed` on the observable B -> C edit without fake `+` additions.
    let c_changed = conditions(&Value::Null);
    let mut watch_changed = Watch::new(
        c_changed,
        Some(TreeSnapshot::truncated(
            "[1] button \"A\"",
            TruncationReasons::NODE_CAP,
        )),
    );
    assert!(
        watch_changed
            .read(TreeSnapshot::truncated(
                "[2] statictext \"B\"",
                TruncationReasons::TIME_BUDGET,
            ))
            .is_empty()
    );
    assert_eq!(
        watch_changed.read(TreeSnapshot::complete(
            "[1] button \"A\"\n[2] statictext \"C\"\n[3] statictext \"Unseen\"",
        )),
        vec![Fired::Changed]
    );
    assert_eq!(
        watch_changed.changes().as_deref(),
        Some("~ [2] statictext \"C\"")
    );
}

#[test]
fn text_matches_the_label_or_the_value_not_the_markup_between() {
    let m = |t: &str| {
        Match::from_json("appears", &json!({ "text": t }))
            .unwrap()
            .unwrap()
    };
    let both = "[1] textfield \"Search\" value=\"cats\" focused at (1,1) 2×2";
    assert!(m("search").matches(both) && m("cats").matches(both));
    assert!(!m("value").matches(both), "the value= markup is not text");
    assert!(
        !m("search\" value").matches(both),
        "one match spans one field"
    );
    assert!(m("value").matches("[2] statictext value=\"no value yet\""));
    assert!(m("ok").matches("[3] button \"OK\""));
    assert!(!m("ok").matches("[4] group"));
}

#[test]
fn long_summaries_say_how_much_is_left_out() {
    let text = (0..25)
        .map(|n| format!("~ [{n}] row"))
        .collect::<Vec<_>>()
        .join("\n");
    let cut = first_lines(&text, SUMMARY_LINES);
    assert_eq!(cut.lines().count(), 21);
    assert!(cut.ends_with("… and 5 more"), "{cut}");
    assert_eq!(first_lines("+ [1] a", 20), "+ [1] a");
    assert!(!shown_whole(Some(&text)), "lines were left out");
    assert!(shown_whole(Some("+ [1] a")) && shown_whole(None));
}
