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
    assert_eq!(full.named, MAX_ELEMENTS + 2);
    assert_eq!(
        full_seen[MAX_ELEMENTS..],
        [2, 803],
        "what comes after the long list is read"
    );
    assert_eq!(
        full.cuts,
        [Cut {
            after: MAX_ELEMENTS - 1,
            depth: 2,
            children: 402
        }]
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
fn a_list_is_left_after_the_row_being_read() {
    // 0 holds the title 3, the list 1 and the toolbar 2; each row holds a button.
    let mut seen = Vec::new();
    let read = walk(0, None, |element, depth| {
        seen.push((*element, depth));
        Some(Branch {
            named: true,
            children: match *element {
                0 => vec![3, 1, 2],
                1 => (1000..1800).collect(),
                row @ 1000..1800 => vec![row + 1000],
                _ => Vec::new(),
            },
        })
    });
    // The budget ends on a row whose button is still to come.
    assert_eq!(seen[MAX_ELEMENTS - 1..], [(1198, 2), (2198, 3), (2, 1)]);
    let [cut] = &read.cuts[..] else {
        panic!("one list is left: {:?}", read.cuts);
    };
    assert_eq!((cut.after, cut.depth, cut.children), (400, 2, 601));
}

#[test]
fn a_read_past_its_budget_ends() {
    let read = |lists: usize| {
        walk(0, None, |element, _| {
            Some(Branch {
                named: true,
                children: match *element {
                    0 => (1..=lists).collect(),
                    n if n <= lists => (n * 1000..n * 1000 + 600).collect(),
                    _ => Vec::new(),
                },
            })
        })
    };
    let one = read(1);
    assert_eq!((one.named, one.cuts.len()), (MAX_ELEMENTS, 0));
    let two = read(2);
    assert_eq!(
        (two.named, two.cuts.len()),
        (MAX_ELEMENTS + MAX_AFTER_LIST, 1)
    );
    for read in [one, two] {
        assert_eq!(
            read.completeness(),
            Completeness::Truncated(TruncationReasons::NODE_CAP)
        );
    }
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
fn truncated_baseline_suppresses_unprovable_additions_while_keeping_provable_diffs() {
    let t1 = TreeSnapshot::truncated(
        "[0] toolbar\n  [1] button \"Reply\"\n  [2] button \"Forward\"",
        TruncationReasons::NODE_CAP,
    );
    // Truncated -> Truncated suppresses both unprovable `+` and unprovable `-`, keeping `~`.
    let t2_only_unprovable = TreeSnapshot::truncated(
        "[0] toolbar\n  [1] button \"Reply\"\n  [9] button \"UnseenBefore\"",
        TruncationReasons::TIME_BUDGET,
    );
    assert_eq!(t1.diff(&t2_only_unprovable), None);
    let t2_edited = TreeSnapshot::truncated(
        "[0] toolbar\n  [1] button \"Reply All\"\n  [9] button \"UnseenBefore\"",
        TruncationReasons::TIME_BUDGET,
    );
    assert_eq!(
        t1.diff(&t2_edited).as_deref(),
        Some("~ [1] button \"Reply All\"")
    );

    // Truncated -> Complete suppresses unprovable `+` recovery nodes while emitting provable `~` and `-`.
    let complete_after = TreeSnapshot::complete(
        "[0] toolbar\n  [1] button \"Reply All\"\n  [5] textfield \"Search\"",
    );
    let diff = t1.diff(&complete_after).unwrap();
    assert_eq!(diff, "~ [1] button \"Reply All\"\n- [2] button \"Forward\"");
    assert!(
        !diff.lines().any(|line| line.starts_with("+ ")),
        "recovery from truncated baseline must not emit unprovable `+` additions: {diff}"
    );
}

#[test]
fn baselines_merge_partial_edits_idempotently_while_retaining_unseen_complete_nodes() {
    let mut baselines = TreeBaselines::new();
    let scope = Scope::default();
    let c1 = TreeSnapshot::complete(TREE);
    let p1 = TreeSnapshot::truncated(
        "[0] toolbar\n  [1] button \"Reply All\" at (40,20) 30×30\n  [8] button \"Drafts\"",
        TruncationReasons::NODE_CAP,
    );
    let p1_reverted = TreeSnapshot::truncated(
        "[0] toolbar\n  [1] button \"Reply\" at (40,20) 30×30\n  [8] button \"Drafts\"",
        TruncationReasons::NODE_CAP,
    );

    // First complete read stores baseline.
    assert_eq!(baselines.record(1, 10, scope, c1.clone()), None);
    assert_eq!(baselines.get(1, 10, scope), Some(&c1));

    // Complete -> Truncated diffs observed edit + addition (zero `-`), and merges them into baseline.
    let before = baselines.record(1, 10, scope, p1.clone()).unwrap();
    assert_eq!(before, c1);
    assert_eq!(
        before.diff(&p1).as_deref(),
        Some("~ [1] button \"Reply All\" at (40,20) 30×30\n+ [8] button \"Drafts\"")
    );
    let stored = baselines.get(1, 10, scope).unwrap();
    assert!(stored.is_complete(), "merged baseline keeps completeness");
    assert!(
        stored.tree.contains("[4] row \"Sent\""),
        "unseen complete nodes must be retained"
    );
    assert!(stored.tree.contains("[1] button \"Reply All\""));
    assert!(stored.tree.contains("[8] button \"Drafts\""));

    // Repeating the identical partial read must be idempotent (no repeated diff firing).
    let before_repeat = baselines.peek(1, 10, scope).cloned().unwrap();
    baselines.record(1, 10, scope, p1.clone());
    assert_eq!(before_repeat.diff(&p1), None);

    // Reverting an edit in a subsequent partial read is detected cleanly.
    let before_revert = baselines.peek(1, 10, scope).cloned().unwrap();
    baselines.record(1, 10, scope, p1_reverted.clone());
    assert_eq!(
        before_revert.diff(&p1_reverted).as_deref(),
        Some("~ [1] button \"Reply\" at (40,20) 30×30")
    );

    // Recovering with a complete tree shows zero fake `+` churn for [2..6], and detects real edits/deletions.
    let c_recovered = TreeSnapshot::complete(format!(
        "{}\n  [8] button \"Drafts\"",
        TREE.replace("row \"Inbox\"", "row \"Inbox (1)\"")
            .replace("    [4] row \"Sent\" at (60,120) 200×20\n", "")
    ));
    let before_complete = baselines.peek(1, 10, scope).cloned().unwrap();
    baselines.record(1, 10, scope, c_recovered.clone());
    let diff = before_complete.diff(&c_recovered).unwrap();
    assert_eq!(
        diff,
        "~ [3] row \"Inbox (1)\" at (60,100) 200×20\n- [4] row \"Sent\" at (60,120) 200×20"
    );
    assert_eq!(baselines.get(1, 10, scope), Some(&c_recovered));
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
    let t2 = TreeSnapshot::truncated("[0] a2\n[2] c", TruncationReasons::TIME_BUDGET);
    let c3 = TreeSnapshot::complete("[0] a2\n[1] b\n[2] c");

    assert_eq!(baselines.record(1, 10, full, t1.clone()), None);
    // Truncated -> Truncated emits only provable edits (`~`), merges observed nodes, stays Truncated.
    let prev = baselines.record(1, 10, full, t2.clone()).unwrap();
    assert_eq!(prev, t1);
    assert_eq!(prev.diff(&t2).as_deref(), Some("~ [0] a2"));
    let merged = baselines.get(1, 10, full).unwrap();
    assert_eq!(
        merged.completeness,
        Completeness::Truncated(TruncationReasons::PARTIAL_READ | TruncationReasons::TIME_BUDGET)
    );
    assert!(merged.tree.contains("[1] b") && merged.tree.contains("[2] c"));

    // Truncated -> Complete promotes baseline to Complete with zero fake `+` churn.
    let prev = baselines.record(1, 10, full, c3.clone()).unwrap();
    assert_eq!(prev.diff(&c3), None);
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
fn the_byte_budget_keeps_recent_trees_and_drops_an_oversized_replacement() {
    let mut store = TreeBaselines::new();
    let scope = Scope::default();
    let tree = |size| TreeSnapshot::complete("x".repeat(size));
    let half = snapshot::MAX_TREE_BYTES / 2;
    store.record(1, 1, scope, tree(half));
    store.record(1, 2, scope, tree(half));
    assert!(store.get(1, 1, scope).is_some());
    store.record(1, 3, scope, tree(1));
    assert!(store.peek(1, 2, scope).is_none());
    assert!(store.record(1, 1, scope, tree(half * 2 + 1)).is_some());
    assert!(store.peek(1, 1, scope).is_none());
    assert!(store.peek(1, 3, scope).is_some());
}

#[test]
fn baselines_enforce_bounded_lru_eviction_by_display_window_and_scope() {
    let mut small = TreeBaselines::with_capacity(2);
    let full = Scope::default();
    let sub = Scope {
        root: Some(1),
        max_depth: None,
    };
    small.record(1, 10, full, TreeSnapshot::complete("[0] a"));
    small.record(1, 10, sub, TreeSnapshot::complete("[1] b"));
    // Reading (1, 10, full) via `get` refreshes true LRU recency so (1, 10, sub) becomes oldest.
    assert_eq!(
        small.get(1, 10, full),
        Some(&TreeSnapshot::complete("[0] a"))
    );
    // Adding a third distinct key evicts the older unread (1, 10, sub), not the recently-read (1, 10, full).
    small.record(1, 20, full, TreeSnapshot::complete("[0] c"));
    assert_eq!(small.len(), 2);
    assert!(small.peek(1, 10, sub).is_none());
    assert!(small.peek(1, 10, full).is_some());
    assert!(small.peek(1, 20, full).is_some());

    // Default capacity bounds growth to MAX_BASELINES.
    let mut default_store = TreeBaselines::new();
    for win in 0..(MAX_BASELINES + 10) {
        let wid = i64::try_from(win).unwrap();
        default_store.record(1, wid, full, TreeSnapshot::complete(format!("[0] w{wid}")));
    }
    assert_eq!(default_store.len(), MAX_BASELINES);
    assert!(default_store.peek(1, 0, full).is_none());
    assert!(default_store.peek(1, 9, full).is_none());
    assert!(default_store.peek(1, 10, full).is_some());
}

#[test]
fn merge_partial_never_duplicates_entries_when_partial_numbering_shifts_or_reorders() {
    let base = TreeSnapshot::complete(
        "[0] win\n  [1] button \"A\"\n  [2] button \"B\"\n  [3] button \"C\"",
    );
    let shifted = TreeSnapshot::truncated(
        "[0] win\n  [2] button \"B2\"\n  [1] button \"A2\"\n  [4] button \"New\"",
        TruncationReasons::NODE_CAP,
    );
    let merged = base.merge_partial(&shifted);
    let numbers: Vec<usize> = merged.tree.lines().filter_map(number).collect();
    assert_eq!(numbers, vec![0, 1, 2, 3, 4]);
    assert!(merged.tree.contains("[1] button \"A2\""));
    assert!(merged.tree.contains("[2] button \"B2\""));
    assert!(merged.tree.contains("[3] button \"C\""));
    assert!(merged.tree.contains("[4] button \"New\""));
    // Repeating the shifted partial read produces no diff.
    assert_eq!(merged.diff(&shifted), None);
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

#[test]
fn only_rows_the_agent_could_rebuild_become_a_baseline() {
    let key = (7, 8, Scope::default());
    let (a, b) = (
        TreeSnapshot::complete("[1] button A"),
        TreeSnapshot::complete("[1] button B"),
    );
    assert!(a.same_layout(&b));
    assert!(!a.same_layout(&TreeSnapshot::complete("  [1] button A")));
    let mut trees = TreeBaselines::new();
    assert_eq!(trees.update(key, a.clone(), Delivery::State), None);
    // A wait names the changes only, so its tree is no baseline for a compact answer.
    assert_eq!(trees.update(key, b.clone(), Delivery::WaitOnly), Some(a));
    assert_eq!(trees.update(key, b.clone(), Delivery::Changes), None);
    assert_eq!(
        trees.update(key, b.clone(), Delivery::State),
        Some(b.clone())
    );
    // A diff leaves out where a row moved to.
    let moved = TreeSnapshot::complete("  [1] button C");
    assert_eq!(trees.update(key, moved.clone(), Delivery::Changes), Some(b));
    assert_eq!(trees.update(key, moved, Delivery::State), None);

    // A cut read keeps the rows it missed, for waits only.
    let whole = TreeSnapshot::complete("[1] button A\n[2] button B");
    for hidden in [false, true] {
        for delivery in [Delivery::State, Delivery::Changes] {
            let mut trees = TreeBaselines::new();
            if hidden {
                trees.update(key, whole.clone(), Delivery::WaitOnly);
            } else {
                trees.update(key, whole.clone(), Delivery::State);
            }
            let cut = TreeSnapshot::truncated("[2] button B", TruncationReasons::NODE_CAP);
            trees.update(key, cut, delivery);
            assert_eq!(trees.get(7, 8, Scope::default()), Some(&whole));
            let usable = !hidden && matches!(delivery, Delivery::Changes);
            let before = trees.update(key, whole.clone(), Delivery::State);
            assert_eq!(before.is_some(), usable);
        }
    }
}
