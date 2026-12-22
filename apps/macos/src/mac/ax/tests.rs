use super::ffi::{application, element_attribute, elements_attribute, string_attribute};
use super::focus::{
    AttachedSheet, FocusedElementOwner, resolve_focused_window_or_sheet,
    strict_enclosing_window_id_walk,
};
use super::menu_path::{MenuPlace, MenuReads, names_item, place_item};
use super::menus::{Cancel, cancel_walk, collect_new_window_entries, shortcut};
use super::text::{SelectAllTarget, classify_select_all_focus, select_all_target};
use super::window::collect_minimized_for;
use super::{Element, MenuEntry, pick_new_window};
use objc2_application_services::{AXError, AXUIElement};

type RoleSpec = Result<Option<&'static str>, AXError>;

fn sheet_chain_enclosing(ids: [Option<u32>; 3], roles: [RoleSpec; 3]) -> Option<u32> {
    strict_enclosing_window_id_walk(
        0usize,
        |&n| ids[n],
        |&n| roles[n].map(|r| r.map(str::to_owned)),
        |&n| Ok((n < 2).then_some(n + 1)),
    )
}

#[test]
fn a_slow_menu_is_never_cached_as_a_non_menu() {
    let ok = |_: &u8| Ok(());
    let item = |_: &u8| Ok(Some(String::from("AXMenuItem")));
    let parent = |_: &u8| Ok(Some(1));
    let hit = Ok(Some(0_u8));
    let timeout = AXError::CannotComplete;
    assert_eq!(
        cancel_walk(Err(timeout), item, parent, ok),
        Cancel::Unconfirmed
    );
    assert_eq!(
        cancel_walk(hit, |_| Err(timeout), parent, ok),
        Cancel::Unconfirmed
    );
    assert_eq!(
        cancel_walk(hit, item, |_| Err(timeout), ok),
        Cancel::Unconfirmed
    );
    assert_eq!(
        cancel_walk(hit, item, |_| Ok(None), ok),
        Cancel::Unconfirmed
    );
    assert_eq!(cancel_walk(hit, item, parent, ok), Cancel::Unconfirmed);
    let menu = |n: &u8| {
        Ok(Some(
            if *n == 0 { "AXMenuItem" } else { "AXMenu" }.to_owned(),
        ))
    };
    assert_eq!(
        cancel_walk(hit, menu, parent, |_| Err(timeout)),
        Cancel::Unconfirmed
    );
    assert_eq!(
        cancel_walk(hit, menu, parent, |_| Err(AXError::ActionUnsupported)),
        Cancel::Unconfirmed
    );
    assert_eq!(cancel_walk(hit, menu, parent, ok), Cancel::Requested);
}

#[test]
fn a_non_menu_window_at_the_menu_level_needs_no_cancellation() {
    let mut called = false;
    let result = cancel_walk(
        Ok(Some("AXButton")),
        |role| Ok(Some((*role).to_owned())),
        |_| Ok(Some("AXWindow")),
        |_| {
            called = true;
            Ok(())
        },
    );
    assert_eq!(result, Cancel::NotMenu);
    assert!(!called);
}

#[cfg(test)]
mod batch_tests {
    use super::*;

    fn collect_unbatched(menus: &[Element]) -> Vec<MenuEntry> {
        let mut entries = Vec::new();
        let entry = |item: &AXUIElement, parent: Option<String>, has_submenu: bool| MenuEntry {
            title: string_attribute(item, "AXTitle").unwrap_or_default(),
            shortcut: shortcut(item),
            parent,
            has_submenu,
        };
        for title in menus {
            for menu in elements_attribute(title, "AXChildren") {
                for item in elements_attribute(&menu, "AXChildren") {
                    let submenu = elements_attribute(&item, "AXChildren");
                    entries.push(entry(&item, None, !submenu.is_empty()));
                    let parent = string_attribute(&item, "AXTitle");
                    for sub in submenu {
                        for inner in elements_attribute(&sub, "AXChildren") {
                            entries.push(entry(&inner, parent.clone(), false));
                        }
                    }
                }
            }
        }
        entries
    }

    #[test]
    fn batched_new_window_menu_scan_matches_unbatched_exactly() {
        let Some(finder) = crate::mac::app::running_pid(std::path::Path::new(
            "/System/Library/CoreServices/Finder.app",
        )) else {
            return;
        };
        let Some(bar) = element_attribute(&application(finder), "AXMenuBar") else {
            return;
        };
        let menus = elements_attribute(&bar, "AXChildren");
        if menus.is_empty() {
            return;
        }
        let expected = collect_unbatched(&menus);
        let (actual, _) = collect_new_window_entries(&menus);
        assert_eq!(actual, expected);
        assert_eq!(pick_new_window(&actual), pick_new_window(&expected));
    }

    #[test]
    fn collect_minimized_for_skips_unrelated_and_duplicate_windows_and_stops_early() {
        let windows = [
            (Some(100), true),  // unrelated
            (Some(10), true),   // first match for 10
            (Some(10), false),  // duplicate for 10 (ignored)
            (None, true),       // unnumbered
            (Some(20), false),  // first match for 20 (all wanted found -> stops)
            (Some(200), false), // trailing unrelated (never even inspected for id)
        ];
        let wanted: std::collections::HashSet<u32> = [10, 20].into_iter().collect();
        let mut id_reads = Vec::new();
        let mut minimized_reads = Vec::new();
        let got = collect_minimized_for(
            &windows,
            &wanted,
            |(id, _)| {
                id_reads.push(*id);
                *id
            },
            |(id, minimized)| {
                minimized_reads.push(*id);
                *minimized
            },
        );
        assert_eq!(got.get(&10), Some(&true));
        assert_eq!(got.get(&20), Some(&false));
        assert_eq!(got.len(), 2);
        assert_eq!(minimized_reads, vec![Some(10), Some(20)]);
        assert_eq!(
            id_reads,
            vec![Some(100), Some(10), Some(10), None, Some(20)]
        );
    }

    #[test]
    fn focused_window_or_sheet_prefers_focused_element_sheet_over_host_window() {
        // Sheet owner beats host 10; unresolved never falls back to host 10;
        // when absent, an attached sheet beats host 10, else host 10 wins.
        for (owner, sheet, want) in [
            (
                FocusedElementOwner::Window(99),
                AttachedSheet::None,
                Some(99),
            ),
            (FocusedElementOwner::Unresolved, AttachedSheet::None, None),
            (
                FocusedElementOwner::Absent,
                AttachedSheet::Sheet(Some(99)),
                Some(99),
            ),
            (
                FocusedElementOwner::Absent,
                AttachedSheet::Sheet(None),
                None,
            ),
            (FocusedElementOwner::Absent, AttachedSheet::None, Some(10)),
        ] {
            assert_eq!(
                resolve_focused_window_or_sheet(owner, Some(10), sheet),
                want
            );
        }
    }
}

#[cfg(test)]
mod focus_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn select_all_preserves_focus_on_non_text_unknown_owner_errors_and_front_other_window() {
        // Text in target -> Focused; non-text, AX error, unreadable owner, or
        // frontmost other/absent -> Key (no hijack); background absent or other -> FirstText.
        for (focused, owner, front, is_text, want) in [
            (Ok(true), Some(20), false, true, SelectAllTarget::Focused),
            (Ok(true), Some(20), false, false, SelectAllTarget::Key),
            (Err(()), None, false, false, SelectAllTarget::Key),
            (Ok(true), None, false, false, SelectAllTarget::Key),
            (Ok(true), Some(10), true, true, SelectAllTarget::Key),
            (Ok(false), None, true, false, SelectAllTarget::Key),
            (Ok(false), None, false, false, SelectAllTarget::FirstText),
            (Ok(true), Some(10), false, true, SelectAllTarget::FirstText),
        ] {
            assert_eq!(
                select_all_target(classify_select_all_focus(
                    focused, owner, 20, front, is_text
                )),
                want
            );
        }
    }

    #[test]
    fn strict_enclosing_window_never_falls_back_past_sheet_or_ax_error() {
        // 0 (text field) -> 1 (AXSheet / error) -> 2 (AXWindow host, id 20).
        let (field, sheet, win) = (
            Ok(Some("AXTextField")),
            Ok(Some("AXSheet")),
            Ok(Some("AXWindow")),
        );
        for (ids, roles, want) in [
            ([None, Some(99), Some(20)], [field, sheet, win], Some(99)),
            ([None, None, Some(20)], [field, sheet, win], None),
            (
                [None, None, Some(20)],
                [field, Err(AXError::CannotComplete), win],
                None,
            ),
            ([None, None, Some(20)], [field, Ok(None), win], None),
        ] {
            assert_eq!(sheet_chain_enclosing(ids, roles), want);
        }

        // Parent walk AX error returns None instead of falling back to AXWindow.
        let got = strict_enclosing_window_id_walk(
            0usize,
            |_| None,
            |_| Ok(Some("AXGroup".into())),
            |_| Err(AXError::CannotComplete),
        );
        assert_eq!(got, None);

        // Deep hierarchy (> 16 levels, e.g. 24) still resolves its window.
        let got = strict_enclosing_window_id_walk(
            0usize,
            |&n| (n == 24).then_some(77),
            |&n| Ok(Some(if n == 24 { "AXWindow" } else { "AXGroup" }.into())),
            |&n| Ok((n < 24).then_some(n + 1)),
        );
        assert_eq!(got, Some(77));
    }

    fn early(resets: &Cell<u32>, bail: bool) -> Option<u32> {
        scopeguard::defer! { resets.set(resets.get() + 1); }
        if bail {
            return None;
        }
        Some(1)
    }

    #[test]
    fn timeout_guard_runs_on_every_return_path() {
        let resets = Cell::new(0);
        assert_eq!(early(&resets, true), None);
        assert_eq!(resets.get(), 1);
        assert_eq!(early(&resets, false), Some(1));
        assert_eq!(resets.get(), 2);
    }

    #[test]
    fn timeout_guard_runs_on_panic() {
        let resets = Cell::new(0);
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            scopeguard::defer! { resets.set(resets.get() + 1); }
            panic!("unwinds");
        }));
        assert!(caught.is_err());
        assert_eq!(resets.get(), 1);
    }
}

/// A slider whose step is far below `f64::EPSILON` still reads as moved
/// after one step, so stepping continues to the target.
#[test]
fn a_slider_step_below_epsilon_counts_as_moved() {
    let step = 2f64.powi(-54);
    let before = 2f64.powi(-52);
    assert!(super::actions::moved(before + step, before));
    assert!(!super::actions::moved(before, before));
}

#[test]
fn children_and_string_slots_distinguish_leaves_and_cfnull_from_ax_errors() {
    use objc2_application_services::{AXError, AXValue, AXValueType};
    use objc2_core_foundation::{CFArray, CFBoolean, CFString, kCFNull};
    use std::ffi::c_void;
    use std::ptr::NonNull;

    let ax_err = |err: AXError| {
        // SAFETY: `err` is a live local `AXError` matching `AXValueType::AXError`.
        unsafe { AXValue::new(AXValueType::AXError, NonNull::from(&err).cast::<c_void>()) }
            .expect("AXValue::new(AXError)")
    };
    // SAFETY: `kCFNull` is CoreFoundation's process-lifetime singleton.
    let cf_null = unsafe { kCFNull }.expect("kCFNull singleton");

    // Legitimate leaves (CFNull, AttributeUnsupported, NoValue) return Ok(empty).
    assert!(super::ffi::children_from_slot(cf_null).unwrap().is_empty());
    assert!(
        super::ffi::children_from_slot(&ax_err(AXError::AttributeUnsupported))
            .unwrap()
            .is_empty()
    );
    assert!(
        super::ffi::children_from_slot(&ax_err(AXError::NoValue))
            .unwrap()
            .is_empty()
    );

    // Real read failures return Err so TreeWalker / list_menu record PARTIAL_READ.
    assert_eq!(
        super::ffi::children_from_slot(&ax_err(AXError::CannotComplete)),
        Err(AXError::CannotComplete)
    );
    assert_eq!(
        super::ffi::children_from_slot(&ax_err(AXError::InvalidUIElement)),
        Err(AXError::InvalidUIElement)
    );

    // An empty CFArray is a valid leaf; a non-array CFType fails closed.
    let empty_array = CFArray::<CFString>::empty();
    assert!(
        super::ffi::children_from_slot(&empty_array)
            .unwrap()
            .is_empty()
    );
    let wrong_type = CFString::from_static_str("not-an-array");
    assert_eq!(
        super::ffi::children_from_slot(&wrong_type),
        Err(AXError::Failure)
    );

    // Menu `AXTitle` slot: real titles and separators (empty, CFNull, NoValue, AttributeUnsupported)
    // succeed while embedded AX errors and wrong types return Err for PARTIAL_READ.
    let title = CFString::from_static_str("Copy");
    let empty_title = CFString::from_static_str("");
    assert_eq!(
        super::ffi::string_from_slot(&title),
        Ok(Some("Copy".into()))
    );
    assert_eq!(
        super::ffi::string_from_slot(&empty_title),
        Ok(Some(String::new()))
    );
    assert_eq!(super::ffi::string_from_slot(cf_null), Ok(None));
    assert_eq!(
        super::ffi::string_from_slot(&ax_err(AXError::NoValue)),
        Ok(None)
    );
    assert_eq!(
        super::ffi::string_from_slot(&ax_err(AXError::AttributeUnsupported)),
        Ok(None)
    );
    assert_eq!(
        super::ffi::string_from_slot(&ax_err(AXError::CannotComplete)),
        Err(AXError::CannotComplete)
    );
    assert_eq!(
        super::ffi::string_from_slot(&ax_err(AXError::InvalidUIElement)),
        Err(AXError::InvalidUIElement)
    );
    let wrong_string = CFBoolean::new(true);
    assert_eq!(
        super::ffi::string_from_slot(wrong_string),
        Err(AXError::Failure)
    );
}

/// Menus as nodes that name their role, title, parent and children.
struct FakeMenus {
    nodes: Vec<(&'static str, &'static str, Option<usize>)>,
    bar: Option<usize>,
    extras: Option<usize>,
    /// Reads of this node fail with the error.
    broken: Option<(usize, AXError)>,
}

impl FakeMenus {
    fn read<T>(&self, node: usize, value: T) -> Result<T, AXError> {
        match self.broken {
            Some((n, error)) if n == node => Err(error),
            _ => Ok(value),
        }
    }
}

impl MenuReads for FakeMenus {
    type Node = usize;

    fn text(&self, node: &usize, name: &str) -> Result<Option<String>, AXError> {
        let (role, title, _) = self.nodes[*node];
        let text = if name == "AXRole" { role } else { title };
        self.read(*node, (!text.is_empty()).then(|| text.to_owned()))
    }

    fn parent(&self, node: &usize) -> Result<Option<usize>, AXError> {
        self.read(*node, self.nodes[*node].2)
    }

    fn children(&self, node: &usize) -> Result<Vec<usize>, AXError> {
        let of = |n: &usize| self.nodes[*n].2 == Some(*node);
        self.read(*node, (0..self.nodes.len()).filter(of).collect())
    }

    fn bar(&self, name: &str) -> Result<Option<usize>, AXError> {
        Ok(if name == "AXMenuBar" {
            self.bar
        } else {
            self.extras
        })
    }

    fn same(&self, a: &usize, b: &usize) -> bool {
        a == b
    }
}

const COPY_AS: usize = 7;
const SVG: usize = 9;

fn edit_menus() -> FakeMenus {
    FakeMenus {
        nodes: vec![
            ("AXMenuBar", "", None),
            ("AXMenuBarItem", "Apple", Some(0)),
            ("AXMenuBarItem", "Edit", Some(0)),
            ("AXMenu", "", Some(2)),
            ("AXMenuItem", "Copy", Some(3)),
            ("AXMenuItem", "", Some(3)),
            ("AXMenuItem", "Paste", Some(3)),
            ("AXMenuItem", "Copy As", Some(3)),
            ("AXMenu", "", Some(COPY_AS)),
            ("AXMenuItem", "SVG", Some(8)),
        ],
        bar: Some(0),
        extras: None,
        broken: None,
    }
}

#[test]
fn a_menu_bar_item_is_placed_by_its_menus_and_titles() {
    let Ok(MenuPlace::InBar(7, path)) = place_item(&edit_menus(), 7, SVG) else {
        panic!("not in the menu bar");
    };
    assert_eq!(path.titles(), ["Edit", "Copy As", "SVG"]);
    assert_eq!(path.steps()[1].index(), 3);
    assert!(!path.is_apple_menu());
}

#[test]
fn an_item_of_a_replaced_menu_bar_is_stale_and_not_elsewhere() {
    let mut menus = edit_menus();
    menus.bar = None;
    assert_eq!(place_item(&menus, 7, SVG), Ok(MenuPlace::Stale));
    for detached in [SVG, 3] {
        let mut menus = edit_menus();
        menus.nodes[detached].2 = None;
        let item = if detached == SVG { SVG } else { 6 };
        assert_eq!(place_item(&menus, 7, item), Ok(MenuPlace::Stale));
    }
    let mut menus = edit_menus();
    menus.nodes[6].1 = "";
    assert_eq!(place_item(&menus, 7, 6), Ok(MenuPlace::Stale));
}

#[test]
fn context_menus_status_items_and_other_elements_are_elsewhere() {
    let mut menus = edit_menus();
    menus.nodes[2].0 = "AXPopUpButton";
    assert_eq!(place_item(&menus, 7, SVG), Ok(MenuPlace::Elsewhere));
    menus.nodes[SVG].0 = "AXButton";
    assert_eq!(place_item(&menus, 7, SVG), Ok(MenuPlace::Elsewhere));
    let mut menus = edit_menus();
    menus.bar = None;
    menus.extras = Some(0);
    assert_eq!(place_item(&menus, 7, SVG), Ok(MenuPlace::Elsewhere));
}

#[test]
fn a_failed_read_never_reads_as_elsewhere() {
    for error in [AXError::CannotComplete, AXError::InvalidUIElement] {
        for node in [SVG, 8, COPY_AS, 3, 2, 0] {
            let mut menus = edit_menus();
            menus.broken = Some((node, error));
            assert_eq!(place_item(&menus, 7, SVG), Err(error), "node {node}");
        }
    }
    let unread = MenuPlace::unread;
    assert_eq!(unread(AXError::CannotComplete), MenuPlace::Unanswered);
    assert_eq!(unread(AXError::InvalidUIElement), MenuPlace::Stale);
}

#[test]
fn a_missing_role_never_reads_as_elsewhere() {
    for node in [SVG, 8, COPY_AS, 3, 2] {
        let mut menus = edit_menus();
        menus.nodes[node].0 = "";
        let place = place_item(&menus, 7, SVG);
        assert_eq!(place, Ok(MenuPlace::Unanswered), "node {node}");
    }
}

#[test]
fn only_the_apps_own_menu_under_the_point_shows_an_item() {
    let mut menus = edit_menus();
    let label = menus.nodes.len();
    menus.nodes.push(("AXStaticText", "", Some(SVG)));
    menus.nodes.push(("AXWindow", "SVG", None));
    let shows = |menus: &FakeMenus, seen, inside| names_item(menus, 7, "SVG", seen, || inside);
    let menu = 8;
    for (seen, inside, want) in [
        (Some((7, SVG)), None, true),
        (Some((7, label)), None, true),
        (Some((7, menu)), Some(SVG), true),
        (Some((7, menu)), Some(menu), false),
        (Some((7, menu)), None, false),
        (Some((7, 4)), Some(SVG), false),
        (None, Some(SVG), false),
        (Some((9, SVG)), Some(SVG), false),
        (Some((9, menu)), Some(SVG), false),
        (Some((7, label + 1)), Some(SVG), false),
        (Some((7, 0)), Some(SVG), false),
    ] {
        assert_eq!(shows(&menus, seen, inside), want, "{seen:?} {inside:?}");
    }
    menus.broken = Some((menu, AXError::CannotComplete));
    assert!(!shows(&menus, Some((7, menu)), Some(SVG)));
}
