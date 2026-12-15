use agent_screen_model::arrangement::{Role, Screen, Side, plan};
use agent_screen_model::keychord::KeyChord;
use agent_screen_model::model::Rect;
use agent_screen_model::numbers::Numbers;
use agent_screen_model::tree::{changes, cut_depth};
use agent_screen_model::typing::landed_in;
use std::fmt::Write as _;

fn main() {
    divan::main();
}

fn synthetic_tree(elements: usize, mutate_every: Option<usize>) -> String {
    let mut out = String::with_capacity(elements * 48);
    for i in 1..=elements {
        let indent = "  ".repeat(i % 5);
        let state = if mutate_every.is_some_and(|m| i % m == 0) {
            "updated"
        } else {
            "ready"
        };
        writeln!(
            out,
            "{indent}[{i}] button \"Item {i} ({state})\" at ({}, {})",
            i * 10,
            i * 12
        )
        .ok();
    }
    out
}

#[divan::bench]
fn tree_changes_200_elements(bencher: divan::Bencher<'_, '_>) {
    let before = synthetic_tree(200, None);
    let after = synthetic_tree(200, Some(17));
    bencher.bench_local(|| changes(divan::black_box(&before), divan::black_box(&after)));
}

#[divan::bench]
fn tree_cut_depth_200_elements(bencher: divan::Bencher<'_, '_>) {
    let tree = synthetic_tree(200, None);
    bencher.bench_local(|| cut_depth(divan::black_box(&tree), divan::black_box(2)));
}

#[divan::bench]
fn numbers_renumber_200_elements(bencher: divan::Bencher<'_, '_>) {
    let first: Vec<u64> = (1..=200).collect();
    let second: Vec<u64> = (5..=204).collect();
    bencher.bench_local(|| {
        let mut numbers = Numbers::default();
        let _ = numbers.renumber(divan::black_box(first.clone()));
        numbers.renumber(divan::black_box(second.clone()))
    });
}

#[divan::bench]
fn arrangement_plan_dual_user_four_agents(bencher: divan::Bencher<'_, '_>) {
    let screens = vec![
        Screen {
            id: 1,
            rect: Rect::new(0.0, 0.0, 2560.0, 1440.0),
            role: Role::User,
        },
        Screen {
            id: 2,
            rect: Rect::new(2560.0, 120.0, 1920.0, 1080.0),
            role: Role::User,
        },
        Screen {
            id: 10,
            rect: Rect::new(0.0, 0.0, 1280.0, 800.0),
            role: Role::Ours { order: 1 },
        },
        Screen {
            id: 11,
            rect: Rect::new(0.0, 0.0, 1440.0, 900.0),
            role: Role::Ours { order: 2 },
        },
        Screen {
            id: 12,
            rect: Rect::new(0.0, 0.0, 1280.0, 800.0),
            role: Role::Ours { order: 3 },
        },
        Screen {
            id: 13,
            rect: Rect::new(0.0, 0.0, 1600.0, 1000.0),
            role: Role::Ours { order: 4 },
        },
    ];
    bencher.bench_local(|| plan(divan::black_box(&screens), divan::black_box(Side::Right)));
}

#[divan::bench]
fn keychord_parse_common_chords(bencher: divan::Bencher<'_, '_>) {
    let chords = [
        "Return",
        "cmd+l",
        "cmd+shift+t",
        "ctrl+alt+Delete",
        "Escape",
        "shift+Tab",
    ];
    bencher.bench_local(|| {
        for chord in chords {
            drop(divan::black_box(KeyChord::parse(divan::black_box(chord))));
        }
    });
}

#[divan::bench]
fn typing_landed_in_long_field(bencher: divan::Bencher<'_, '_>) {
    let before = "Drafting quarterly status summary for display layout verification: ";
    let typed = "all checks passed";
    let now = format!("{before}{typed}");
    bencher.bench_local(|| {
        landed_in(
            divan::black_box(typed),
            divan::black_box(before),
            divan::black_box(&now),
        )
    });
}
