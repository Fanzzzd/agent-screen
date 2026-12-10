//! Shared Tokio runtime for phone backends (`idevice`, remote mesh proxies,
//! and CoreDevice sessions; ADR 0037).

use std::sync::OnceLock;

/// Shared multi-threaded Tokio runtime used across phone backends.
pub(crate) fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("agent-screen-phone")
            .thread_stack_size(8 * 1024 * 1024)
            .enable_all()
            .build()
            .expect("phone tokio runtime")
    })
}
