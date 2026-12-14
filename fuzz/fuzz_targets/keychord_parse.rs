#![no_main]

use agent_screen_model::keychord::KeyChord;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = KeyChord::parse(text);
        let _ = KeyChord::parse_sequence(text);
    }
});
