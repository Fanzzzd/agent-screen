use super::*;
use serde_json::json;

const TREE: &str = "\
[0] toolbar
  [1] button \"Reply\" at (40,20) 30×30
  [2] group \"Folders\"
    [3] row \"Inbox\" at (60,100) 200×20
    [4] row \"Sent\" at (60,120) 200×20
[5] textfield \"Search\" at (600,20) 200×24
Menu bar (press a title to list its items):
[6] menubaritem \"File\"";

#[test]
fn a_multi_line_value_stays_on_its_element_line() {
    assert_eq!(
        preview("  first\n[3] button \"fake\"\r\tend "),
        Some("first [3] button \"fake\"  end".into())
    );
    assert_eq!(preview(" \n "), None);
    assert_eq!(
        preview(&"x".repeat(100)).unwrap().chars().count(),
        TEXT_CHARS
    );
}

#[test]
fn subtree_roots_must_still_belong_to_the_requested_window() {
    assert!(within(3_usize, &0, |n| n.checked_sub(1)));
    assert!(!within(3_usize, &9, |n| n.checked_sub(1)));
    assert!(!within(3, &0, |_| None));
    assert!(!within(3, &0, |_| Some(3)));
}

#[test]
fn every_discovered_root_can_validate_its_unnamed_ancestor_chain() {
    for leaf in [63, 64, MAX_VISITS - 1] {
        let mut discovered = false;
        let read = walk(0, Some(1), |element, _| {
            discovered |= *element == leaf;
            Some(Branch {
                named: *element == 0 || *element == leaf,
                children: if *element < leaf {
                    vec![element + 1]
                } else {
                    vec![]
                },
            })
        });
        assert!(discovered && !read.is_truncated());
        assert_eq!(read.completeness(), Completeness::Complete);
        assert!(
            within(leaf, &0, |n| n.checked_sub(1)),
            "root {leaf} was discovered but rejected"
        );
    }
    assert!(!within(MAX_VISITS, &0, |n| n.checked_sub(1)));
}

#[test]
fn traversal_depth_discovers_a_later_sibling_without_reading_the_long_list() {
    let branch = |element: &usize, _: usize| {
        Some(Branch {
            named: true,
            children: match element {
                0 => vec![1, 2],
                1 => (3..803).collect(),
                2 => vec![803],
                _ => Vec::new(),
            },
        })
    };
    let mut full_seen = Vec::new();
    let full = walk(0, None, |element, depth| {
        full_seen.push(*element);
        branch(element, depth)
    });
    assert!(full.is_truncated());
    assert_eq!(
        full.completeness(),
        Completeness::Truncated(TruncationReasons::NODE_CAP)
    );
    assert_eq!(full.named, MAX_ELEMENTS);
    assert!(
        !full_seen.contains(&2),
        "the default read spends its budget on the earlier rows"
    );
    let mut seen = Vec::new();
    let read = walk(0, Some(1), |element, depth| {
        seen.push((*element, depth));
        branch(element, depth)
    });
    assert_eq!(seen, [(0, 0), (1, 1), (2, 1)]);
    assert!(read.depth_limited);
    assert_eq!(
        read.cuts,
        [
            Cut {
                after: 1,
                depth: 2,
                children: 800
            },
            Cut {
                after: 2,
                depth: 2,
                children: 1
            },
        ]
    );
    assert_eq!(
        cut_line(&read.cuts[1]),
        "    … more inside: 1 child not read"
    );
    assert!(!read.is_truncated());
    let mut pane = Vec::new();
    let read = walk(2, None, |element, depth| {
        pane.push((*element, depth));
        branch(element, depth)
    });
    assert_eq!(pane, [(2, 0), (803, 1)]);
    assert!(!read.is_truncated());
}

#[test]
fn default_traversal_keeps_depth_first_order_and_flattens_containers() {
    let mut seen = Vec::new();
    let read = walk(0, None, |element, depth| {
        seen.push((*element, depth));
        Some(Branch {
            named: *element != 1,
            children: match element {
                0 => vec![1, 2],
                1 => vec![3, 4],
                3 => vec![5],
                _ => vec![],
            },
        })
    });
    assert_eq!(seen, [(0, 0), (1, 1), (3, 1), (5, 2), (4, 1), (2, 1)]);
    assert_eq!(read.named, 5);
    assert_eq!(read.visited, 6);
    assert!(!read.depth_limited && !read.is_truncated());
}

#[test]
fn traversal_records_distinct_truncation_reasons() {
    let depth_cut = walk(0usize, None, |element, _| {
        Some(Branch {
            named: true,
            children: if *element <= MAX_DEPTH + 2 {
                vec![element + 1]
            } else {
                vec![]
            },
        })
    });
    assert_eq!(
        depth_cut.completeness(),
        Completeness::Truncated(TruncationReasons::DEPTH_CAP)
    );

    let cycle = walk(0, None, |element, _| {
        Some(Branch {
            named: false,
            children: vec![*element],
        })
    });
    assert_eq!(
        cycle.completeness(),
        Completeness::Truncated(TruncationReasons::NODE_CAP)
    );
    assert_eq!(cycle.visited, MAX_VISITS);

    let mut steps = 0usize;
    let timed_out = walk_until(
        0usize,
        None,
        || {
            steps += 1;
            steps > 2
        },
        |element, _| {
            Some(Branch {
                named: true,
                children: vec![element + 1],
            })
        },
    );
    assert_eq!(
        timed_out.completeness(),
        Completeness::Truncated(TruncationReasons::TIME_BUDGET)
    );
    assert_eq!(timed_out.named, 2);
}

#[test]
fn changes_name_new_changed_and_gone_elements_by_number() {
    let after = "\
[0] toolbar
  [1] button \"Reply\" at (40,20) 30×30
  [2] group \"Folders\"
    [3] row \"Inbox\" selected at (60,100) 200×20
[5] textfield \"Search\" at (600,20) 200×24
[7] sheet \"Reply\"
Menu bar (press a title to list its items):
[6] menubaritem \"File\"";
    insta::assert_snapshot!(changes(TREE, after).unwrap(), @r###"
    ~ [3] row "Inbox" selected at (60,100) 200×20
    + [7] sheet "Reply"
    - [4] row "Sent" at (60,120) 200×20
    "###);
    assert_eq!(changes(TREE, TREE), None);
}

#[test]
fn complete_to_truncated_diff_never_emits_deletions_for_any_reason() {
    let before = TreeSnapshot::complete(TREE);
    let partial_unchanged = "\
[0] toolbar
  [1] button \"Reply\" at (40,20) 30×30
  [2] group \"Folders\"";
    let partial_changed = "\
[0] toolbar
  [1] button \"Reply All\" at (40,20) 30×30
  [2] group \"Folders\"
  [8] button \"Drafts\" at (60,80) 80×20";

    for reasons in [
        TruncationReasons::NODE_CAP,
        TruncationReasons::DEPTH_CAP,
        TruncationReasons::TIME_BUDGET,
        TruncationReasons::PARTIAL_READ,
        TruncationReasons::NODE_CAP | TruncationReasons::PARTIAL_READ,
        TruncationReasons::empty(),
    ] {
        let after_same = TreeSnapshot::truncated(partial_unchanged, reasons);
        assert_eq!(
            before.diff(&after_same),
            None,
            "absent nodes past truncation boundary must never emit deletions ({reasons:?})"
        );

        let after_edit = TreeSnapshot::truncated(partial_changed, reasons);
        let diff = before.diff(&after_edit).unwrap();
        assert!(diff.contains("~ [1] button \"Reply All\" at (40,20) 30×30"));
        assert!(diff.contains("+ [8] button \"Drafts\" at (60,80) 80×20"));
        assert!(
            !diff.lines().any(|line| line.starts_with("- ")),
            "truncated diff emitted bogus deletion: {diff}"
        );
    }
}

#[test]
fn truncated_to_truncated_never_emits_deletions_and_truncated_to_complete_does() {
    let t1 = TreeSnapshot::truncated(
        "[0] toolbar\n  [1] button \"Reply\"\n  [2] button \"Forward\"",
        TruncationReasons::NODE_CAP,
    );
    let t2 = TreeSnapshot::truncated(
        "[0] toolbar\n  [1] button \"Reply\"",
        TruncationReasons::TIME_BUDGET,
    );
    assert_eq!(t1.diff(&t2), None);

    let complete_after =
        TreeSnapshot::complete("[0] toolbar\n  [1] button \"Reply\"\n  [5] textfield \"Search\"");
    let diff = t1.diff(&complete_after).unwrap();
    assert_eq!(diff, "+ [5] textfield \"Search\"\n- [2] button \"Forward\"");
}

#[test]
fn baselines_preserve_complete_snapshot_across_truncated_reads() {
    let mut baselines = TreeBaselines::new();
    let scope = Scope::default();
    let c1 = TreeSnapshot::complete(TREE);
    let t2 = TreeSnapshot::truncated(
        "[0] toolbar\n  [1] button \"Reply\" at (40,20) 30×30",
        TruncationReasons::NODE_CAP,
    );
    let c3 = TreeSnapshot::complete(TREE.replace("row \"Inbox\"", "row \"Inbox (1)\""));

    // First complete read stores baseline.
    assert_eq!(baselines.record(1, 10, scope, c1.clone()), None);
    assert_eq!(baselines.get(1, 10, scope), Some(&c1));

    // Complete -> Truncated returns c1 for diffing, emits no fake deletions, and keeps c1 stored.
    let before = baselines.record(1, 10, scope, t2.clone()).unwrap();
    assert_eq!(before, c1);
    assert_eq!(before.diff(&t2), None);
    assert_eq!(
        baselines.get(1, 10, scope),
        Some(&c1),
        "truncated read must not overwrite complete baseline"
    );

    // Subsequent Complete -> Complete diffs cleanly against c1 without fake `+` churn for [2..6].
    let before = baselines.record(1, 10, scope, c3.clone()).unwrap();
    assert_eq!(before, c1);
    assert_eq!(
        before.diff(&c3).as_deref(),
        Some("~ [3] row \"Inbox (1)\" at (60,100) 200×20")
    );
    assert_eq!(baselines.get(1, 10, scope), Some(&c3));
}

#[test]
fn baselines_handle_truncated_to_truncated_promotion_and_invalidation() {
    let mut baselines = TreeBaselines::new();
    let full = Scope::default();
    let sub = Scope {
        root: Some(2),
        max_depth: Some(1),
    };
    let t1 = TreeSnapshot::truncated("[0] a\n[1] b", TruncationReasons::PARTIAL_READ);
    let t2 = TreeSnapshot::truncated("[0] a\n[2] c", TruncationReasons::TIME_BUDGET);
    let c3 = TreeSnapshot::complete("[0] a\n[1] b\n[2] c");

    assert_eq!(baselines.record(1, 10, full, t1.clone()), None);
    // Truncated -> Truncated advances baseline and emits only `+`.
    let prev = baselines.record(1, 10, full, t2.clone()).unwrap();
    assert_eq!(prev, t1);
    assert_eq!(prev.diff(&t2).as_deref(), Some("+ [2] c"));
    assert_eq!(baselines.get(1, 10, full), Some(&t2));

    // Truncated -> Complete promotes baseline to Complete.
    let prev = baselines.record(1, 10, full, c3.clone()).unwrap();
    assert_eq!(prev, t2);
    assert_eq!(prev.diff(&c3).as_deref(), Some("+ [1] b"));
    assert_eq!(baselines.get(1, 10, full), Some(&c3));

    // Scopes, windows, and displays invalidate cleanly.
    baselines.record(1, 10, sub, c3.clone());
    baselines.record(1, 20, full, c3.clone());
    baselines.record(2, 10, full, c3);

    baselines.invalidate_window(1, 10);
    assert!(baselines.get(1, 10, full).is_none());
    assert!(baselines.get(1, 10, sub).is_none());
    assert!(baselines.get(1, 20, full).is_some());
    assert!(baselines.get(2, 10, full).is_some());

    baselines.invalidate_display(1);
    assert!(baselines.get(1, 20, full).is_none());
    assert!(baselines.get(2, 10, full).is_some());
}

#[test]
fn completeness_wire_decoding_is_backwards_compatible_and_fails_closed() {
    assert_eq!(
        Completeness::from_wire_json(None, None),
        Completeness::Complete
    );
    assert_eq!(
        Completeness::from_wire_json(Some(false), Some(&json!([]))),
        Completeness::Complete
    );
    // Legacy daemon sending only `"truncated": true`.
    assert_eq!(
        Completeness::from_wire_json(Some(true), None),
        Completeness::Truncated(TruncationReasons::empty())
    );
    // Modern daemon sending explicit reasons.
    assert_eq!(
        Completeness::from_wire_json(Some(true), Some(&json!(["node_cap", "partial_read"]))),
        Completeness::Truncated(TruncationReasons::NODE_CAP | TruncationReasons::PARTIAL_READ)
    );
    // Unknown future reason tag still fails closed as Truncated even if `truncated` was omitted.
    assert_eq!(
        Completeness::from_wire_json(None, Some(&json!(["future_budget"]))),
        Completeness::Truncated(TruncationReasons::empty())
    );
    assert_eq!(
        (TruncationReasons::NODE_CAP | TruncationReasons::DEPTH_CAP).to_tags(),
        vec!["node_cap", "depth_cap"]
    );
    assert_eq!(
        (TruncationReasons::TIME_BUDGET | TruncationReasons::PARTIAL_READ).describe(),
        "time budget, partial read error"
    );
}
