//! Panic reporting that never shows the payload, which can carry a secret.

use tokio::task::JoinError;

const MESSAGE: &str = "thread panicked; its message is withheld";

/// Replaces the standard hook, which prints the payload to stderr. A panic that
/// the logger would not show goes to stderr in the same bounded form.
pub fn install_hook() {
    std::panic::set_hook(Box::new(|info| {
        let location = info.location().map(ToString::to_string);
        let location = location.as_deref().unwrap_or("unknown");
        let current = std::thread::current();
        let thread = current.name().unwrap_or("unnamed");
        if tracing::enabled!(tracing::Level::ERROR) {
            tracing::error!(location, thread, "{MESSAGE}");
        } else {
            eprintln!("{MESSAGE} (location={location}, thread={thread})");
        }
    }));
}

/// Why a task ended early. `JoinError` itself prints the panic payload.
pub fn task_failure(error: &JoinError) -> &'static str {
    if error.is_panic() {
        "task panicked"
    } else {
        "task cancelled"
    }
}
