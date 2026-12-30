//! The process of one stdio MCP server: its group, its pipes and its end.

use std::collections::HashMap;
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use uuid::Uuid;

const POLL_MS: i32 = 25;
/// Any pipe that polls as writable takes this many bytes without blocking.
const WRITE_CHUNK: usize = 512;
/// How long a killed server may take to disappear.
const REAP_LIMIT: Duration = Duration::from_secs(2);
/// How long a dead server's output may take to reach its end.
const DRAIN_LIMIT: Duration = Duration::from_millis(500);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A pipe end that `stop` ends: a write at once, a read after `DRAIN_LIMIT`, so
/// that it takes what the server wrote before its end. A process that inherited
/// the other end can keep it open for good, so an end of file may never come.
pub struct StoppablePipe<P> {
    pipe: P,
    stop: Arc<AtomicBool>,
    /// Set by the first read that sees `stop`.
    read_until: Option<Instant>,
}

impl<P: AsFd> StoppablePipe<P> {
    fn new(pipe: P, stop: Arc<AtomicBool>) -> Self {
        Self {
            pipe,
            stop,
            read_until: None,
        }
    }

    fn stopped(&mut self, events: libc::c_short) -> bool {
        if !self.stop.load(Ordering::Acquire) {
            return false;
        }
        let now = Instant::now();
        events != libc::POLLIN || now >= *self.read_until.get_or_insert(now + DRAIN_LIMIT)
    }

    fn wait(&mut self, events: libc::c_short) -> io::Result<()> {
        loop {
            if self.stopped(events) {
                return Err(io::Error::new(ErrorKind::TimedOut, "the server is gone"));
            }
            let mut fd = libc::pollfd {
                fd: self.pipe.as_fd().as_raw_fd(),
                events,
                revents: 0,
            };
            // SAFETY: `fd` is one valid pollfd and `self.pipe` keeps it open.
            let ready = unsafe { libc::poll(&mut fd, 1, POLL_MS) };
            if ready > 0 {
                return Ok(());
            }
            if ready < 0 {
                let err = io::Error::last_os_error();
                if err.kind() != ErrorKind::Interrupted {
                    return Err(err);
                }
            }
        }
    }
}

impl<P: Read + AsFd> Read for StoppablePipe<P> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.wait(libc::POLLIN)?;
        self.pipe.read(buf)
    }
}

impl<P: Write + AsFd> Write for StoppablePipe<P> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.wait(libc::POLLOUT)?;
        self.pipe.write(&buf[..buf.len().min(WRITE_CHUNK)])
    }

    fn flush(&mut self) -> io::Result<()> {
        self.pipe.flush()
    }
}

/// What a server wrote to stderr.
#[derive(Debug, Default, Clone)]
pub struct CapturedStderr {
    pub bytes: Vec<u8>,
    pub exceeded: bool,
    /// The end of the stream was reached.
    ended: bool,
    /// More may have followed: the end was not reached, or the server was
    /// killed and may have been in the middle of a line.
    pub cut_off: bool,
}

pub struct StdioLimits {
    pub lifetime: Duration,
    pub stderr_cap: usize,
}

pub struct StdioEnd {
    pub timed_out: bool,
    pub stderr: CapturedStderr,
}

/// The running server. Everything it starts dies with it, except a process that
/// leaves the group on purpose.
struct Group {
    /// `None` once reaped: from then on the id may belong to someone else.
    child: Mutex<Option<Child>>,
    stop: Arc<AtomicBool>,
}

impl Group {
    fn kill(&self) {
        if let Some(child) = lock(&self.child).as_mut() {
            kill_all(child);
        }
        // Whoever left the group may still hold the pipes.
        self.stop.store(true, Ordering::Release);
    }

    /// Kills whatever is left and reaps the server. Says whether the server
    /// had already ended by itself.
    fn reap(&self) -> bool {
        // No one signals the ids once the slot is empty.
        let Some(mut child) = lock(&self.child).take() else {
            return false;
        };
        kill_all(&mut child);
        let limit = Instant::now() + REAP_LIMIT;
        while Instant::now() < limit {
            match child.try_wait() {
                Ok(Some(status)) => return status.code().is_some(),
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => return false,
            }
        }
        // Stuck in the kernel. It must not hold the call, only be reaped.
        tracing::error!(
            pid = child.id(),
            "a stdio server did not end after it was killed"
        );
        std::thread::spawn(move || child.wait());
        false
    }
}

/// Signals the group and the server itself, which may have moved to another
/// group. Only for a server that was not reaped: until then both ids are its own.
fn kill_all(child: &mut Child) {
    // SAFETY: getpgrp only reads.
    let own_group = unsafe { libc::getpgrp() };
    if let Ok(group) = libc::pid_t::try_from(child.id())
        && group > 1
        && group != own_group
    {
        // SAFETY: the id is the group that the server was started to lead.
        let sent = unsafe { libc::kill(-group, libc::SIGKILL) };
        if sent != 0 {
            let err = io::Error::last_os_error();
            // macOS answers EPERM when only the ended server is left in it.
            let empty = err.raw_os_error() == Some(libc::ESRCH)
                || (cfg!(target_os = "macos") && err.raw_os_error() == Some(libc::EPERM));
            if !empty {
                tracing::warn!(group, error = %err, "could not kill the group of a stdio server");
            }
        }
    }
    if let Err(err) = child.kill()
        && err.raw_os_error() != Some(libc::ESRCH)
    {
        tracing::warn!(pid = child.id(), error = %err, "could not kill a stdio server");
    }
}

pub struct StdioServer {
    pub stdin: StoppablePipe<ChildStdin>,
    pub stdout: BufReader<StoppablePipe<ChildStdout>>,
    group: Arc<Group>,
    done: Arc<AtomicBool>,
    timed_out: Arc<AtomicBool>,
    captured: Arc<Mutex<CapturedStderr>>,
    stderr_stop: Arc<AtomicBool>,
    watchdog: JoinHandle<()>,
    reader: JoinHandle<()>,
    temp_dir: PathBuf,
}

impl StdioServer {
    /// The child sees `PATH` and `env`, never the environment of this process.
    pub fn spawn(
        command: &str,
        args: &[String],
        env: &HashMap<String, String>,
        limits: &StdioLimits,
    ) -> Result<Self, String> {
        let temp_dir = std::env::temp_dir().join(format!("janusly-mcp-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir).map_err(|e| format!("tempdir failed: {e}"))?;
        let spawned = Command::new(command)
            .args(args)
            .current_dir(&temp_dir)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&temp_dir);
                return Err(format!("failed to spawn stdio server: {e}"));
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let (Some(stdin), Some(stdout), Some(stderr)) = pipes else {
            unreachable!("every stream of the server is piped");
        };
        let group = Arc::new(Group {
            child: Mutex::new(Some(child)),
            stop: Arc::clone(&stop),
        });
        let done = Arc::new(AtomicBool::new(false));
        let timed_out = Arc::new(AtomicBool::new(false));
        let captured = Arc::new(Mutex::new(CapturedStderr::default()));

        let watchdog = {
            let (group, done, timed_out) = (group.clone(), done.clone(), timed_out.clone());
            let deadline = Instant::now() + limits.lifetime;
            std::thread::spawn(move || {
                while Instant::now() < deadline {
                    if done.load(Ordering::Acquire) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                if !done.load(Ordering::Acquire) {
                    timed_out.store(true, Ordering::Release);
                    group.kill();
                }
            })
        };
        let stderr_stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let (group, captured) = (group.clone(), captured.clone());
            let (stop, cap) = (stderr_stop.clone(), limits.stderr_cap);
            let pipe = StoppablePipe::new(stderr, stop);
            std::thread::spawn(move || read_stderr(pipe, cap, &captured, &group))
        };
        Ok(Self {
            stdin: StoppablePipe::new(stdin, Arc::clone(&stop)),
            stdout: BufReader::new(StoppablePipe::new(stdout, stop)),
            group,
            done,
            timed_out,
            captured,
            stderr_stop,
            watchdog,
            reader,
            temp_dir,
        })
    }

    /// Ends the server, everything in its group, and both helper threads.
    pub fn finish(self) -> StdioEnd {
        self.done.store(true, Ordering::Release);
        let ended_alone = self.group.reap();
        self.stderr_stop.store(true, Ordering::Release);
        let _ = self.reader.join();
        let _ = self.watchdog.join();
        let _ = std::fs::remove_dir_all(&self.temp_dir);
        let mut stderr = lock(&self.captured).clone();
        stderr.cut_off = !(stderr.ended && ended_alone);
        StdioEnd {
            timed_out: self.timed_out.load(Ordering::Acquire),
            stderr,
        }
    }
}

/// Keeps the first `cap` bytes; one more ends the server.
fn read_stderr(mut pipe: impl Read, cap: usize, captured: &Mutex<CapturedStderr>, group: &Group) {
    let mut chunk = [0u8; 8192];
    loop {
        let read = match pipe.read(&mut chunk) {
            Ok(0) => {
                lock(captured).ended = true;
                return;
            }
            Ok(read) => read,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        let mut captured = lock(captured);
        let room = cap.saturating_sub(captured.bytes.len()).min(read);
        captured.bytes.extend_from_slice(&chunk[..room]);
        if room < read {
            captured.exceeded = true;
            drop(captured);
            group.kill();
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::BufRead;

    use super::*;

    fn server(script: &str, lifetime_ms: u64) -> StdioServer {
        let limits = StdioLimits {
            lifetime: Duration::from_millis(lifetime_ms),
            stderr_cap: 4096,
        };
        let args = ["-c".to_owned(), script.to_owned()];
        StdioServer::spawn("sh", &args, &HashMap::new(), &limits).unwrap()
    }

    fn line(server: &mut StdioServer) -> String {
        let mut line = String::new();
        let _ = server.stdout.read_line(&mut line);
        line.trim().to_owned()
    }

    fn alive(pid: &str) -> bool {
        let pid = pid.parse().expect("a pid");
        // SAFETY: signal 0 only asks whether the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// An orphan stays a zombie until init reaps it.
    fn gone(pid: &str) -> bool {
        (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            !alive(pid)
        })
    }

    #[test]
    fn a_background_child_dies_with_its_server() {
        for (script, lifetime) in [
            ("sleep 60 & echo $!; read -r wait", 60_000),
            // The server itself is already gone.
            ("sleep 60 & echo $!", 60_000),
            // Past its lifetime, while the call still waits for an answer.
            ("sleep 60 & echo $!; read -r wait", 300),
        ] {
            let started = Instant::now();
            let mut server = server(script, lifetime);
            let child = line(&mut server);
            if lifetime == 300 {
                assert_eq!(line(&mut server), "");
            }
            let end = server.finish();
            assert_eq!(end.timed_out, lifetime == 300);
            assert!(gone(&child), "{script}");
            assert!(started.elapsed() < Duration::from_secs(10));
        }
    }

    #[test]
    fn a_process_that_left_the_group_cannot_hold_the_call() {
        // `perl` is the portable way to call setsid.
        let script = r#"perl -e 'use POSIX; exit if fork; POSIX::setsid(); $| = 1; print "$$\n"; sleep 60'; read -r wait"#;
        let started = Instant::now();
        let mut server = server(script, 400);
        let escaped = line(&mut server);
        // Nobody answers, and the escaped process keeps every pipe open.
        assert_eq!(line(&mut server), "");
        let end = server.finish();
        assert!(end.timed_out && end.stderr.cut_off);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(
            alive(&escaped),
            "the test needs a process outside the group"
        );
        // SAFETY: the test started this process.
        unsafe { libc::kill(escaped.parse().unwrap(), libc::SIGKILL) };
    }

    fn wait_for_kill(server: &StdioServer) {
        let limit = Instant::now() + Duration::from_secs(10);
        while !server.group.stop.load(Ordering::Acquire) {
            assert!(Instant::now() < limit, "the server was not killed");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn an_answer_outlives_the_kill_of_its_server() {
        for (then, lifetime) in [
            ("while :; do echo noise >&2; done", 60_000),
            ("read -r wait", 1_000),
        ] {
            // Without a final newline, only the end of the stream ends the line.
            let mut server = server(&format!("printf answer; {then}"), lifetime);
            wait_for_kill(&server);
            let refused = server.stdin.write(b"more").unwrap_err();
            assert_eq!(refused.kind(), ErrorKind::TimedOut);
            let mut answer = String::new();
            server.stdout.read_line(&mut answer).unwrap();
            assert_eq!(answer, "answer");
            let end = server.finish();
            assert_eq!(end.timed_out, lifetime == 1_000);
            assert_eq!(end.stderr.exceeded, lifetime != 1_000);
        }
    }

    #[test]
    fn a_process_that_left_the_group_cannot_hold_stdout_after_the_kill() {
        for then in ["sleep 60", r#"print "x" x 4096 while 1"#] {
            let script = format!(
                r#"perl -e 'use POSIX; exit if fork; POSIX::setsid(); $| = 1; print "$$\n"; {then}'; while :; do echo noise >&2; done"#
            );
            let mut server = server(&script, 60_000);
            let escaped = line(&mut server);
            wait_for_kill(&server);
            let started = Instant::now();
            let held = io::copy(&mut server.stdout, &mut io::sink()).unwrap_err();
            assert_eq!(held.kind(), ErrorKind::TimedOut);
            assert!(started.elapsed() < Duration::from_secs(5), "{then}");
            assert!(
                alive(&escaped),
                "the test needs a process outside the group"
            );
            server.finish();
            assert!(started.elapsed() < Duration::from_secs(10), "{then}");
            // SAFETY: the test started this process.
            unsafe { libc::kill(escaped.parse().unwrap(), libc::SIGKILL) };
        }
    }

    #[test]
    fn a_server_that_left_its_group_still_ends_with_the_call() {
        // The leader of a group cannot call setsid, so it joins its child's
        // group first. A new session then gives it the old group id back.
        for (then, own_group) in [("", false), ("POSIX::setsid() > 0 or die;", true)] {
            let script = format!(
                r#"exec perl -e 'use POSIX; $| = 1; my $k = fork; if (!$k) {{ setpgrp(0, 0); sleep 3; exit }} setpgrp($k, $k); setpgrp(0, $k) or die; {then} print "$$\n"; sleep 6'"#
            );
            let started = Instant::now();
            let mut server = server(&script, 700);
            let pid = line(&mut server);
            // SAFETY: getpgid only reads.
            let group = unsafe { libc::getpgid(pid.parse().unwrap()) };
            assert_eq!(group.to_string() == pid, own_group);
            assert_eq!(line(&mut server), "");
            assert!(server.finish().timed_out);
            assert!(started.elapsed() < Duration::from_secs(3), "{then}");
            assert!(gone(&pid));
        }
    }

    #[test]
    fn stderr_is_whole_only_when_the_server_ended_by_itself() {
        let mut whole = server("echo done >&2; echo ok", 60_000);
        assert_eq!(line(&mut whole), "ok");
        assert_eq!(line(&mut whole), "");
        std::thread::sleep(Duration::from_millis(200));
        let whole = whole.finish().stderr;
        assert_eq!(
            (whole.bytes.as_slice(), whole.cut_off),
            (&b"done\n"[..], false)
        );

        let mut killed = server("printf half >&2; echo ok; read -r wait", 60_000);
        assert_eq!(line(&mut killed), "ok");
        let killed = killed.finish().stderr;
        assert_eq!(
            (killed.bytes.as_slice(), killed.cut_off),
            (&b"half"[..], true)
        );

        let mut noisy = server("while :; do echo noise >&2; done", 60_000);
        assert_eq!(line(&mut noisy), "");
        let noisy = noisy.finish().stderr;
        assert!(noisy.exceeded && noisy.cut_off && noisy.bytes.len() == 4096);
    }
}
