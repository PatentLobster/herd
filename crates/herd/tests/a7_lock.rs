//! Story step 7, its own test binary: a herdd restart in a process that is making child
//! processes. The child here holds the moment between `fork` and `exec` open for seconds, and
//! every descriptor without close-on-fork would be held with it, so no other test shares this
//! process. macOS only: Linux has no close-on-fork flag.
#![cfg(target_vendor = "apple")]

mod common;

use std::time::Duration;

use common::*;
use herdd::Daemon;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a7_a_child_process_made_while_herdd_runs_never_holds_its_lock() {
    // A child process gets a copy of every descriptor from the moment it is made until its
    // `exec` closes the close-on-exec ones. Another thread of this process (another test, a
    // probe) makes one while herdd runs; if it still holds `run/herdd.lock` when herdd stops,
    // the next start in this process is refused `Locked { pid: None }` (and the store's own
    // lock, on the state directory, likewise). herdd and the store open their lock files
    // close-on-fork on macOS, so the child never gets them. The child here waits three
    // seconds before its `exec`, to hold that moment open across a whole restart.
    use std::os::unix::process::CommandExt;
    let mut r = Rig::ready().await;
    let child = std::thread::spawn(|| {
        let mut c = std::process::Command::new("/usr/bin/true");
        // SAFETY: the closure only sleeps (nanosleep is async-signal-safe).
        unsafe {
            c.pre_exec(|| {
                std::thread::sleep(Duration::from_secs(3));
                Ok(())
            });
        }
        c.status().map(|s| s.success())
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    r.shutdown().await;
    assert!(
        !child.is_finished(),
        "the child must still be before its exec"
    );
    match Daemon::start(r.config()).await {
        Ok(d) => {
            d.shutdown().await;
        }
        Err(e) => panic!("herdd did not start again while a child was being made: {e}"),
    }
    assert!(
        tokio::task::spawn_blocking(move || child.join().unwrap().unwrap())
            .await
            .unwrap()
    );
}
