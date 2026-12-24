#![cfg_attr(
    all(windows, feature = "standalone", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use std::process::ExitCode;

// mimalloc handles a server's many small, short-lived allocations across threads faster than the system allocator...
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> ExitCode {
    #[cfg(feature = "standalone")]
    if let Some(code) = app::standalone::update_install::try_main() {
        return code;
    }
    #[cfg(feature = "standalone")]
    if let Some(code) = app::standalone::child::try_main() {
        return code;
    }
    #[cfg(feature = "standalone")]
    if let Some(code) = app::standalone::server_update::early_guard() {
        return code;
    }
    // Standalone builds are launcher-first: the supervisor owns the single
    // serving generation for every unmarked invocation (a second launch
    // queues Open and exits). Maintenance commands run only as supervised
    // children. Hosted builds keep the exact framework entry below.
    #[cfg(feature = "standalone")]
    return app::standalone::run();
    #[cfg(not(feature = "standalone"))]
    app::configure().run()
}
