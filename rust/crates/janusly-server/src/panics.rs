//! Panic reporting that never shows the payload, which can carry a secret.

use std::cell::Cell;
use std::io::Write;

use tokio::task::JoinError;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

const MESSAGE: &str = "thread panicked; its message is withheld";

thread_local! {
    /// Whether the logger wrote a line on this thread since the last reset.
    static LOGGED: Cell<bool> = const { Cell::new(false) };
}

/// The output of the logger. It reports each write, because
/// `tracing::enabled!` can say yes to an event that the log filter drops.
struct LogOutput;

impl Write for LogOutput {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let written = std::io::stdout().write(bytes)?;
        let _ = LOGGED.try_with(|logged| logged.set(true));
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stdout().flush()
    }
}

/// Replaces the standard hook, which prints the payload to stderr. A panic that
/// the logger did not write goes to stderr in the same bounded form.
pub fn install_hook() {
    std::panic::set_hook(Box::new(|info| {
        let location = info.location().map(ToString::to_string);
        let location = location.as_deref().unwrap_or("unknown");
        let current = std::thread::current();
        let thread = current.name().unwrap_or("unnamed");
        let _ = LOGGED.try_with(|logged| logged.set(false));
        tracing::error!(location, thread, "{MESSAGE}");
        if !LOGGED.try_with(Cell::get).unwrap_or(false) {
            // `eprintln!` panics when stderr is gone, and a panic here aborts.
            let line = format!("{MESSAGE} (location={location}, thread={thread})\n");
            let _ = std::io::stderr().write_all(line.as_bytes());
        }
    }));
}

/// Starts the JSON logger. It stays silent when a write fails: its own report
/// goes through `eprintln!`, which would panic inside the hook.
pub fn init_logger() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let logs = tracing_subscriber::fmt::layer()
        .json()
        .with_target(false)
        .with_writer(|| LogOutput)
        .log_internal_errors(false)
        .with_filter(filter);
    tracing_subscriber::registry()
        .with(logs)
        .with(crate::telemetry::statement_spans())
        .init();
}

/// Why a task ended early. `JoinError` itself prints the panic payload.
pub fn task_failure(error: &JoinError) -> &'static str {
    if error.is_panic() {
        "task panicked"
    } else {
        "task cancelled"
    }
}
