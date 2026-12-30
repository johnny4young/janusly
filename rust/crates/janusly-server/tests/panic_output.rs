//! What a panicking process writes, read from a child process.

use std::process::{Command, Output};

use janusly_server::panics::{install_hook, task_failure};

const MARKER: &str = "panic-marker-7731";

fn written(output: &Output) -> String {
    let text = [&output.stdout[..], &output.stderr[..]].concat();
    String::from_utf8_lossy(&text).into_owned()
}

/// `std::env::args` panics on an argument that is not Unicode and names it.
#[cfg(unix)]
#[test]
fn the_executable_withholds_the_message_of_a_panic() {
    use std::os::unix::ffi::OsStringExt;
    let argument = [MARKER.as_bytes(), b"\xff"].concat();
    let output = Command::new(env!("CARGO_BIN_EXE_janusly"))
        .arg(std::ffi::OsString::from_vec(argument))
        .output()
        .expect("run janusly");
    let text = written(&output);
    assert_eq!(output.status.code(), Some(101), "{text}");
    assert!(!text.contains(MARKER), "{text}");
    assert!(
        text.contains("location=") && text.contains("thread=main"),
        "{text}"
    );
}

/// Runs `panicking_child`, which panics in a thread and in a task.
fn child_output(filter: &str) -> String {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "panicking_child", "--ignored", "--nocapture"])
        .env("RUST_LOG", filter)
        .output()
        .expect("run the child");
    let text = written(&output);
    assert!(output.status.success(), "{text}");
    assert!(!text.contains(MARKER), "{text}");
    assert_eq!(text.matches("panic_output.rs:").count(), 2, "{text}");
    assert_eq!(text.matches("its message is withheld").count(), 2, "{text}");
    text
}

#[test]
fn a_panicking_thread_or_task_logs_only_where_it_happened() {
    for filter in ["info", "error", "janusly_server=error"] {
        let text = child_output(filter);
        assert!(text.contains(r#""thread":"worker-7""#), "{text}");
    }
    assert!(child_output("info").contains(r#""error":"task panicked""#));
}

#[test]
fn a_panic_that_the_log_filter_hides_goes_to_stderr() {
    for filter in ["janusly_server::mcp_client=debug", "off"] {
        let text = child_output(filter);
        assert!(!text.contains(r#""thread""#), "{text}");
        assert!(text.contains("thread=worker-7)"), "{text}");
    }
}

#[test]
#[ignore = "runs in the child process of the test above"]
fn panicking_child() {
    let filter = tracing_subscriber::EnvFilter::from_default_env();
    let logger = tracing_subscriber::fmt().with_env_filter(filter);
    logger.json().init();
    install_hook();
    let thread = std::thread::Builder::new().name("worker-7".to_owned());
    let thread = thread.spawn(|| panic!("{MARKER}")).unwrap();
    assert!(thread.join().is_err());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let error = runtime
        .block_on(async { tokio::spawn(async { panic!("{MARKER}") }).await })
        .expect_err("the task panics");
    tracing::error!(error = task_failure(&error), "a loop stopped");
}
