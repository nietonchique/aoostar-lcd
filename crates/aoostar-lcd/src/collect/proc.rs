//! Subprocess execution with a hard timeout, bounded stdout, and a background
//! reaper so wedged tools never stall collectors or accumulate processes.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::fd::AsFd;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};

/// Upper bound for captured stdout; every tool used here prints far less.
const MAX_OUTPUT: usize = 8 * 1024 * 1024;
const POLL_SLICE: Duration = Duration::from_millis(25);
const REAP_POLL: Duration = Duration::from_millis(50);

thread_local! {
    static SOURCE_ID: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Binds a collector source identifier on the current thread so [`run`] enforces
/// at most one unreaped subprocess per source.
pub fn with_source_id<R>(id: &str, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<String>);
    impl Drop for Guard {
        fn drop(&mut self) {
            SOURCE_ID.with(|cell| *cell.borrow_mut() = self.0.take());
        }
    }
    let prev = SOURCE_ID.with(|cell| cell.borrow_mut().replace(id.to_owned()));
    let _guard = Guard(prev);
    f()
}

fn current_source_key(program: &str) -> String {
    SOURCE_ID.with(|cell| cell.borrow().clone().unwrap_or_else(|| program.to_owned()))
}

struct Reaper {
    tx: SyncSender<(String, Child)>,
    in_flight: Arc<Mutex<HashSet<String>>>,
}

static REAPER: LazyLock<Reaper> = LazyLock::new(|| {
    let (tx, rx) = mpsc::sync_channel::<(String, Child)>(64);
    let in_flight = Arc::new(Mutex::new(HashSet::new()));
    let tracked = Arc::clone(&in_flight);
    let _ = thread::Builder::new()
        .name("aoostar-lcd-reaper".to_owned())
        .spawn(move || {
            let mut children: Vec<(String, Child)> = Vec::new();
            loop {
                if children.is_empty() {
                    match rx.recv() {
                        Ok(item) => children.push(item),
                        Err(_) => return,
                    }
                } else {
                    while let Ok(item) = rx.try_recv() {
                        children.push(item);
                    }
                }
                let mut idx = 0;
                while idx < children.len() {
                    let reaped = matches!(children[idx].1.try_wait(), Ok(Some(_)) | Err(_));
                    if reaped {
                        let (key, _) = children.swap_remove(idx);
                        tracked
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .remove(&key);
                    } else {
                        idx += 1;
                    }
                }
                if !children.is_empty() {
                    thread::sleep(REAP_POLL);
                }
            }
        });
    Reaper { tx, in_flight }
});

fn hand_to_reaper(key: &str, mut child: Child) {
    let _ = child.kill();
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let reaper = &*REAPER;
    reaper
        .in_flight
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key.to_owned());
    if reaper.tx.try_send((key.to_owned(), child)).is_err() {
        reaper
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
    }
}

#[derive(Debug)]
pub struct Captured {
    /// Exit status was zero. Some tools (smartctl) use non-zero bit masks while
    /// still printing usable output, so callers decide what to do with it.
    pub success: bool,
    pub stdout: String,
}

/// Runs `program` with `LC_ALL=C`, captures stdout non-blockingly up to
/// [`MAX_OUTPUT`], discards stderr, and kills/reaps the child if it exceeds
/// `timeout` or the output limit.
pub fn run<S: AsRef<OsStr>>(program: &str, args: &[S], timeout: Duration) -> io::Result<Captured> {
    run_bounded(program, args, timeout, MAX_OUTPUT)
}

fn run_bounded<S: AsRef<OsStr>>(
    program: &str,
    args: &[S],
    timeout: Duration,
    max_output: usize,
) -> io::Result<Captured> {
    let key = current_source_key(program);
    if REAPER
        .in_flight
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&key)
    {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("{program} previous invocation still exiting"),
        ));
    }

    let mut child = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;

    let Some(mut stdout) = child.stdout.take() else {
        hand_to_reaper(&key, child);
        return Err(io::Error::other("stdout pipe missing"));
    };

    if let Err(error) = set_nonblocking(&stdout) {
        drop(stdout);
        hand_to_reaper(&key, child);
        return Err(error);
    }

    let deadline = Instant::now() + timeout;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut eof = false;
    let mut exit_status = None;

    loop {
        if !eof {
            loop {
                match stdout.read(&mut chunk) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => {
                        if buffer.len().saturating_add(n) > max_output {
                            drop(stdout);
                            hand_to_reaper(&key, child);
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("{program} output exceeded limit"),
                            ));
                        }
                        buffer.extend_from_slice(&chunk[..n]);
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(err) => {
                        drop(stdout);
                        hand_to_reaper(&key, child);
                        return Err(err);
                    }
                }
            }
        }

        if exit_status.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => exit_status = Some(status),
                Ok(None) => {}
                Err(err) => {
                    drop(stdout);
                    hand_to_reaper(&key, child);
                    return Err(err);
                }
            }
        }

        if let Some(status) = exit_status
            && eof
        {
            return Ok(Captured {
                success: status.success(),
                stdout: String::from_utf8_lossy(&buffer).into_owned(),
            });
        }

        let now = Instant::now();
        if now >= deadline {
            drop(stdout);
            if exit_status.is_none() {
                hand_to_reaper(&key, child);
            }
            return Err(timed_out(program));
        }

        let remaining = deadline.saturating_duration_since(now).min(POLL_SLICE);
        if eof {
            thread::sleep(remaining);
        } else {
            let mut fds = [PollFd::new(&stdout, PollFlags::IN | PollFlags::HUP)];
            let ts = Timespec {
                tv_sec: remaining.as_secs() as i64,
                tv_nsec: i64::from(remaining.subsec_nanos()),
            };
            match poll(&mut fds, Some(&ts)) {
                Ok(_) => {}
                Err(err) if err == rustix::io::Errno::INTR => {}
                Err(err) => {
                    drop(stdout);
                    if exit_status.is_none() {
                        hand_to_reaper(&key, child);
                    }
                    return Err(io::Error::from(err));
                }
            }
        }
    }
}

fn set_nonblocking<F: AsFd>(fd: &F) -> io::Result<()> {
    let flags = fcntl_getfl(fd).map_err(io::Error::from)?;
    fcntl_setfl(fd, flags | OFlags::NONBLOCK).map_err(io::Error::from)?;
    Ok(())
}

fn timed_out(program: &str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, format!("{program} timed out"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_stdout_and_sets_c_locale() {
        let out = with_source_id("test-locale", || {
            run(
                "/bin/sh",
                &["-c", "printf '%s' \"$LC_ALL\""],
                Duration::from_secs(2),
            )
            .unwrap()
        });
        assert!(out.success);
        assert_eq!(out.stdout, "C");
    }

    #[test]
    fn times_out_without_blocking() {
        let start = Instant::now();
        let err = with_source_id("test-timeout", || {
            run("/bin/sh", &["-c", "sleep 10"], Duration::from_millis(120)).unwrap_err()
        });
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn grandchild_holding_stdout_still_respects_deadline() {
        let start = Instant::now();
        let err = with_source_id("test-grandchild", || {
            run(
                "/bin/sh",
                &["-c", "(sleep 10) & printf hi"],
                Duration::from_millis(150),
            )
            .unwrap_err()
        });
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn rejects_output_exceeding_limit() {
        let err = with_source_id("test-limit", || {
            run_bounded(
                "/bin/sh",
                &["-c", "head -c 2048 /dev/zero | tr '\\0' 'a'"],
                Duration::from_secs(2),
                1024,
            )
            .unwrap_err()
        });
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
