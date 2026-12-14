#![no_main]

use agent_screen_mcp::install::jsonc;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = jsonc::parse(text);
        let _ = jsonc::read(text);
    }
});
