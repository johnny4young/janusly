//! What a panicking process writes, read from a child process.

use std::process::{Command, Output};

use janusly_server::panics::{init_logger, install_hook, task_failure};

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
fn child_output(filter: &str, exporter: &str) -> String {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "panicking_child", "--ignored", "--nocapture"])
        .env("RUST_LOG", filter)
        .env("OTEL_EXPORTER", exporter)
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
    for exporter in ["none", "otlp"] {
        for filter in [
            "info",
            "error",
            "janusly_server=error",
            "error,janusly_server::mcp_client[call]=debug",
        ] {
            let text = child_output(filter, exporter);
            assert!(text.contains(r#""thread":"worker-7""#), "{filter}: {text}");
        }
        let text = child_output("info", exporter);
        assert!(text.contains(r#""error":"task panicked""#), "{text}");
    }
}

#[test]
fn a_panic_that_the_log_filter_hides_goes_to_stderr() {
    for exporter in ["none", "otlp"] {
        for filter in [
            "janusly_server::mcp_client=debug",
            "off",
            "janusly_server::mcp_client[call]=debug",
            "[call]=trace",
            "off,[call{tool=x}]=error",
        ] {
            let text = child_output(filter, exporter);
            assert!(!text.contains(r#""thread""#), "{filter}: {text}");
            assert!(text.contains("thread=worker-7)"), "{filter}: {text}");
        }
    }
}

/// A panic inside the hook aborts the process, whichever way the line goes.
#[cfg(unix)]
#[test]
fn a_contained_panic_survives_closed_output_streams() {
    for filter in ["off", "info"] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "child_without_output",
                "--ignored",
                "--nocapture",
            ])
            .env("RUST_LOG", filter)
            .output()
            .expect("run the child");
        assert_eq!(output.status.code(), Some(7), "{filter}: {}", output.status);
    }
}

#[cfg(unix)]
#[test]
#[ignore = "runs in the child process of the test above"]
fn child_without_output() {
    use std::os::fd::AsRawFd;
    init_logger();
    install_hook();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    for stream in [libc::STDOUT_FILENO, libc::STDERR_FILENO] {
        // SAFETY: both descriptors are open for the whole call.
        assert_eq!(unsafe { libc::dup2(writer.as_raw_fd(), stream) }, stream);
    }
    let contained = std::thread::spawn(|| panic!("{MARKER}")).join().is_err();
    std::process::exit(if contained { 7 } else { 8 });
}

#[test]
#[ignore = "runs in the child process of the test above"]
fn panicking_child() {
    init_logger();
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
