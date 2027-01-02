use super::cached_tests::{on_page, shows_all};
use super::{
    ComGuard, UiaNode, ask_chromium, create_automation, hwnd_from_u64, read_window_uia_tree,
    runtime_id_of,
};

fn ids<'a>(node: &'a UiaNode, out: &mut Vec<&'a [i32]>) {
    if !node.runtime_id.is_empty() {
        out.push(&node.runtime_id);
    }
    for child in &node.children {
        ids(child, out);
    }
}

#[test]
fn a_page_has_every_element_by_its_id_in_one_call_and_no_gone_one() {
    let _com = ComGuard::init_mta().unwrap();
    let uia = create_automation().unwrap();
    on_page("Agent Screen finds an element", |hwnd| {
        let tree = read_window_uia_tree(hwnd).map_err(|e| e.to_string())?.root;
        if !shows_all(&tree) {
            return Err(format!("{tree:#?}"));
        }
        let hwnd = hwnd_from_u64(hwnd).unwrap();
        // SAFETY: looks up the window this test opened.
        let root = unsafe { uia.ElementFromHandle(hwnd) }.map_err(|e| e.to_string())?;
        let found =
            |id: &[i32]| ask_chromium(&uia, hwnd, &root, id).map(|elem| runtime_id_of(&elem));
        let mut known = Vec::new();
        ids(&tree, &mut known);
        let mut gone = known[known.len() - 1].to_vec();
        *gone.last_mut().unwrap() = i32::MAX;
        assert_eq!(found(&gone), None);
        known.retain(|id| found(id).as_deref() != Some(*id));
        // The page can still change between the read and the search.
        if known.is_empty() {
            Ok(())
        } else {
            Err(format!("not found: {known:?}"))
        }
    });
}
