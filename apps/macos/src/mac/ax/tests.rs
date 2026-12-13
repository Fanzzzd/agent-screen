use super::ffi::{application, element_attribute, elements_attribute, string_attribute};
use super::focus::{
    AttachedSheet, FocusedElementOwner, ResetOnDrop, resolve_focused_window_or_sheet,
    strict_enclosing_window_id_walk, strict_owner_walk,
};
use super::menus::{Cancel, cancel_walk, collect_new_window_entries, shortcut};
use super::text::{SelectAllTarget, classify_select_all_focus, select_all_target};
use super::window::collect_minimized_for;
use super::{Element, MenuEntry, pick_new_window};
use objc2_application_services::{AXError, AXUIElement};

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
        // When AXFocusedWindow names host 10, but AXFocusedUIElement lives in
        // sheet 99, the sheet ID wins instead of being hidden by host 10.
        assert_eq!(
            resolve_focused_window_or_sheet(
                FocusedElementOwner::Window(99),
                Some(10),
                AttachedSheet::None
            ),
            Some(99)
        );
        // When AXFocusedUIElement sits in an unreadable sheet (or AX errored),
        // never fall back to host 10.
        assert_eq!(
            resolve_focused_window_or_sheet(
                FocusedElementOwner::Unresolved,
                Some(10),
                AttachedSheet::None
            ),
            None
        );
        // When no AXFocusedUIElement exists, an attached sheet on the focused
        // window still takes precedence over the host window.
        assert_eq!(
            resolve_focused_window_or_sheet(
                FocusedElementOwner::Absent,
                Some(10),
                AttachedSheet::Sheet(Some(99))
            ),
            Some(99)
        );
        assert_eq!(
            resolve_focused_window_or_sheet(
                FocusedElementOwner::Absent,
                Some(10),
                AttachedSheet::Sheet(None)
            ),
            None
        );
        // With no focused element and no attached sheet, return the focused window.
        assert_eq!(
            resolve_focused_window_or_sheet(
                FocusedElementOwner::Absent,
                Some(10),
                AttachedSheet::None
            ),
            Some(10)
        );
    }

    #[test]
    fn strict_owner_walk_stops_at_sheet_or_role_error_instead_of_returning_host_window() {
        // 0 (button) -> 1 (AXSheet, id 99) -> 2 (AXWindow host, id 10).
        let got = strict_owner_walk(
            0usize,
            |&n| match n {
                1 => Some(99),
                2 => Some(10),
                _ => None,
            },
            |&n| {
                Ok(Some(
                    match n {
                        1 => "AXSheet",
                        2 => "AXWindow",
                        _ => "AXButton",
                    }
                    .into(),
                ))
            },
            |&n| Ok((n < 2).then_some(n + 1)),
        );
        assert_eq!(got, Some(99));

        // Sheet without a CGWindowID returns None instead of climbing to host 10.
        let got = strict_owner_walk(
            0usize,
            |&n| (n == 2).then_some(10),
            |&n| {
                Ok(Some(
                    match n {
                        1 => "AXSheet",
                        2 => "AXWindow",
                        _ => "AXButton",
                    }
                    .into(),
                ))
            },
            |&n| Ok((n < 2).then_some(n + 1)),
        );
        assert_eq!(got, None);

        // Sheet whose CGWindowID AND AXRole reads fail while AXParent succeeds
        // must stop and return None instead of climbing to host 10.
        let got = strict_owner_walk(
            0usize,
            |&n| (n == 2).then_some(10),
            |&n| match n {
                1 => Err(AXError::CannotComplete),
                2 => Ok(Some("AXWindow".into())),
                _ => Ok(Some("AXButton".into())),
            },
            |&n| Ok((n < 2).then_some(n + 1)),
        );
        assert_eq!(got, None);

        // Missing AXRole (Ok(None)) also stops rather than climbing to host 10.
        let got = strict_owner_walk(
            0usize,
            |&n| (n == 2).then_some(10),
            |&n| match n {
                1 => Ok(None),
                2 => Ok(Some("AXWindow".into())),
                _ => Ok(Some("AXButton".into())),
            },
            |&n| Ok((n < 2).then_some(n + 1)),
        );
        assert_eq!(got, None);
    }
}

#[cfg(test)]
mod focus_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn select_all_preserves_focus_on_non_text_unknown_owner_errors_and_front_other_window() {
        // Text field in target window (or sheet whose strict parent walk matches target).
        assert_eq!(
            select_all_target(classify_select_all_focus(
                Ok(true),
                Some(20),
                20,
                false,
                true
            )),
            SelectAllTarget::Focused
        );
        // Non-text element (list, table, button, canvas) in target window -> Key.
        assert_eq!(
            select_all_target(classify_select_all_focus(
                Ok(true),
                Some(20),
                20,
                false,
                false
            )),
            SelectAllTarget::Key
        );
        // Failed AXFocusedUIElement read (timeout / CannotComplete) -> Key (no hijack).
        assert_eq!(
            select_all_target(classify_select_all_focus(Err(()), None, 20, false, false)),
            SelectAllTarget::Key
        );
        // Focused element exists, but its owning window is unreadable -> Key (no hijack).
        assert_eq!(
            select_all_target(classify_select_all_focus(Ok(true), None, 20, false, false)),
            SelectAllTarget::Key
        );
        // Another window or no focused element in a frontmost app -> Key (no hijack).
        assert_eq!(
            select_all_target(classify_select_all_focus(
                Ok(true),
                Some(10),
                20,
                true,
                true
            )),
            SelectAllTarget::Key
        );
        assert_eq!(
            select_all_target(classify_select_all_focus(Ok(false), None, 20, true, false)),
            SelectAllTarget::Key
        );
        // Background app with confirmed no focused element, or focused in another background window -> FirstText.
        assert_eq!(
            select_all_target(classify_select_all_focus(Ok(false), None, 20, false, false)),
            SelectAllTarget::FirstText
        );
        assert_eq!(
            select_all_target(classify_select_all_focus(
                Ok(true),
                Some(10),
                20,
                false,
                true
            )),
            SelectAllTarget::FirstText
        );
    }

    #[test]
    fn strict_enclosing_window_never_falls_back_past_sheet_or_ax_error() {
        // Element inside a sheet with its own CGWindowID returns the sheet ID, not host.
        // Nodes: 0 (text field) -> 1 (AXSheet, id 99) -> 2 (AXWindow host, id 20).
        let got = strict_enclosing_window_id_walk(
            0usize,
            |&n| match n {
                1 => Some(99),
                2 => Some(20),
                _ => None,
            },
            |&n| {
                Ok(Some(
                    match n {
                        1 => "AXSheet",
                        2 => "AXWindow",
                        _ => "AXTextField",
                    }
                    .into(),
                ))
            },
            |&n| Ok((n < 2).then_some(n + 1)),
        );
        assert_eq!(got, Some(99));

        // Element inside a sheet whose CGWindowID is unreadable stops at the sheet
        // and returns None instead of walking up to the host window (20).
        let got = strict_enclosing_window_id_walk(
            0usize,
            |&n| (n == 2).then_some(20),
            |&n| {
                Ok(Some(
                    match n {
                        1 => "AXSheet",
                        2 => "AXWindow",
                        _ => "AXTextField",
                    }
                    .into(),
                ))
            },
            |&n| Ok((n < 2).then_some(n + 1)),
        );
        assert_eq!(got, None);

        // Sheet whose AXRole read fails while AXParent succeeds stops instead
        // of climbing to the host window (20).
        let got = strict_enclosing_window_id_walk(
            0usize,
            |&n| (n == 2).then_some(20),
            |&n| match n {
                1 => Err(AXError::CannotComplete),
                2 => Ok(Some("AXWindow".into())),
                _ => Ok(Some("AXTextField".into())),
            },
            |&n| Ok((n < 2).then_some(n + 1)),
        );
        assert_eq!(got, None);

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
        let _reset = ResetOnDrop(|| resets.set(resets.get() + 1));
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
            let _reset = ResetOnDrop(|| resets.set(resets.get() + 1));
            panic!("unwinds");
        }));
        assert!(caught.is_err());
        assert_eq!(resets.get(), 1);
    }
}
