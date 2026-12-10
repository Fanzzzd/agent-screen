//! The Input Queue coordinator now lives in the model crate; this re-export
//! keeps the app's callers unchanged until they name it directly.

pub use agent_screen_model::input_queue::*;
