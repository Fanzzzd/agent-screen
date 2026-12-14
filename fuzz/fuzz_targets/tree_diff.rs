#![no_main]

use agent_screen_model::tree;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = tree::preview(text);
        let _ = tree::cut_depth(text, 2);
        let mid = text.floor_char_boundary(text.len() / 2);
        let (before, after) = text.split_at(mid);
        let _ = tree::changes(before, after);
    }
});
