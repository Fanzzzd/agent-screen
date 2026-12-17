#![no_main]

use agent_screen_mcp::pipe;
use agent_screen_mcp::protocol::ControlMethod;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = serde_json::from_slice::<serde_json::Value>(data);
    if let Ok(line) = std::str::from_utf8(data) {
        let _ = pipe::first_line(line);
        let _ = ControlMethod::parse(line);
        let _ = ControlMethod::log_label(line);
    }
});
