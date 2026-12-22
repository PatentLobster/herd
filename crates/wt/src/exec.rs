//! Run a child process with a time limit and capture its output.
//!
//! Each child gets its own process group, so that a timeout can kill the child together with
//! the helpers it started. The price: a Ctrl-C at the terminal reaches `wt` but not the child,
//! and the time limit lives in `wt`, so a child whose `wt` has died would run on with nothing
//! to end it. `forward_signals_to_children` closes that for the signals that can be caught:
//! on SIGINT, SIGTERM and SIGHUP the running children's groups get SIGTERM before `wt` dies.
//! Nothing can be done on SIGKILL; a child then runs until it ends by itself.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// Process groups of the children that are running now (0: free slot). Read from a signal
/// handler, so plain atomics and nothing else.
const SLOTS: usize = 16;
static CHILDREN: [AtomicI32; SLOTS] = [const { AtomicI32::new(0) }; SLOTS];

/// A child's entry in `CHILDREN`; the slot is freed when this is dropped.
struct Registered(Option<usize>);

fn register(pid: libc::pid_t) -> Registered {
    for (i, slot) in CHILDREN.iter().enumerate() {
        if slot
            .compare_exchange(0, pid, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return Registered(Some(i));
        }
    }
    Registered(None) // more children at once than slots: this one is not forwarded to
}

impl Drop for Registered {
    fn drop(&mut self) {
        if let Some(i) = self.0 {
            CHILDREN[i].store(0, Ordering::SeqCst);
        }
    }
}

extern "C" fn on_signal(sig: libc::c_int) {
    // Only async-signal-safe calls: atomic loads, kill, signal, raise.
    for slot in &CHILDREN {
        let pid = slot.load(Ordering::SeqCst);
        if pid > 0 {
            // SAFETY: signal delivery to a process group this module created.
            unsafe {
                libc::kill(-pid, libc::SIGTERM);
            }
        }
    }
    // SAFETY: back to the default action and deliver the signal again, so the process ends
    // the way it would have without this handler (same exit status for the caller).
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

/// End the running children when this process is interrupted or terminated: SIGINT, SIGTERM
/// and SIGHUP are passed on to every child group as SIGTERM, then take their default action.
/// The binary calls this once at start; a program that uses the library decides for itself.
pub fn forward_signals_to_children() {
    let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: installs a handler that only makes async-signal-safe calls.
        unsafe {
            libc::signal(sig, handler);
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct Output {
    /// Exit code. None when the process was killed, timed out or never started.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    /// Set when the program could not be started (for example: not installed).
    pub spawn_error: Option<String>,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }

    /// stdout as text, trimmed.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_string()
    }

    /// The most useful failure text: stderr, else stdout, else the reason it did not run.
    pub fn err_text(&self) -> String {
        if let Some(e) = &self.spawn_error {
            return e.clone();
        }
        if self.timed_out {
            return "timed out".to_string();
        }
        let e = String::from_utf8_lossy(&self.stderr).trim().to_string();
        if !e.is_empty() {
            return e;
        }
        self.text()
    }
}

/// Run `cmd` to completion or until `timeout`. stdin is closed. On a timeout the whole process
/// group of the child is killed, so helpers it started do not keep the pipes open.
pub fn run(cmd: &mut Command, timeout: Duration) -> Output {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Output {
                spawn_error: Some(e.to_string()),
                ..Output::default()
            }
        }
    };
    let pid = child.id() as libc::pid_t;
    let _registered = register(pid);
    let mut so = child.stdout.take();
    let mut se = child.stderr.take();
    let (tx, rx) = mpsc::channel::<()>();
    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = so.as_mut() {
            let _ = s.read_to_end(&mut buf);
        }
        let _ = tx.send(());
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = se.as_mut() {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    let timed_out = rx.recv_timeout(timeout).is_err();
    if timed_out {
        // SAFETY: plain signal delivery to the process group this function created.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
        let _ = child.kill();
    }
    let status = child.wait();
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Output {
        code: if timed_out {
            None
        } else {
            status.ok().and_then(|s| s.code())
        },
        stdout,
        stderr,
        timed_out,
        spawn_error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_output_and_exit_code() {
        let out = run(
            Command::new("sh").args(["-c", "echo hi; echo err >&2; exit 3"]),
            Duration::from_secs(10),
        );
        assert_eq!(out.code, Some(3));
        assert_eq!(out.text(), "hi");
        assert_eq!(out.err_text(), "err");
        assert!(!out.ok());
    }

    #[test]
    fn a_timeout_kills_the_child() {
        let started = std::time::Instant::now();
        let out = run(
            Command::new("sh").args(["-c", "sleep 30"]),
            Duration::from_millis(100),
        );
        assert!(out.timed_out);
        assert_eq!(out.code, None);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(out.err_text(), "timed out");
    }

    #[test]
    fn a_running_child_is_registered_and_the_slot_is_freed() {
        let out = run(
            Command::new("sh").args(["-c", "echo $$; sleep 0.2"]),
            Duration::from_secs(10),
        );
        let pid: i32 = out.text().parse().unwrap();
        assert!(pid > 0);
        // After the call the child's group is in no slot (other tests may hold other slots).
        assert!(CHILDREN.iter().all(|s| s.load(Ordering::SeqCst) != pid));
        // A made-up group id that no test's child can have.
        let reg = register(-7);
        assert!(CHILDREN.iter().any(|s| s.load(Ordering::SeqCst) == -7));
        drop(reg);
        assert!(CHILDREN.iter().all(|s| s.load(Ordering::SeqCst) != -7));
    }

    #[test]
    fn more_children_than_slots_still_run() {
        let held: Vec<Registered> = (0..SLOTS as i32 + 4).map(|i| register(-100 - i)).collect();
        assert!(held.iter().any(|r| r.0.is_none()), "the table is full");
        let out = run(
            Command::new("sh").args(["-c", "echo ok"]),
            Duration::from_secs(10),
        );
        assert_eq!(out.text(), "ok");
        drop(held);
        assert!(CHILDREN
            .iter()
            .all(|s| !(-200..=-100).contains(&s.load(Ordering::SeqCst))));
    }

    #[test]
    fn a_missing_program_is_reported() {
        let out = run(
            &mut Command::new("/nonexistent/program-for-wt-tests"),
            Duration::from_secs(1),
        );
        assert!(out.spawn_error.is_some());
        assert!(!out.ok());
    }
}
