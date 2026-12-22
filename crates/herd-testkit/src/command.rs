//! Child processes with a cleared environment.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use herd_protocol::Home;

/// Variables a test may never hand to a child: they point at the owner's live herdr.
const FORBIDDEN: &[&str] = &["HERDR_SOCKET_PATH", "HERDR_SESSION"];

/// What a finished child did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    /// The exit code; `128 + signal` when killed by a signal, `-1` when unknown.
    pub code: i32,
    /// Standard output, lossily decoded.
    pub stdout: String,
    /// Standard error, lossily decoded.
    pub stderr: String,
    /// Wall-clock time from spawn to exit.
    pub elapsed: Duration,
}

/// A `std::process::Command` with `env_clear()`: the child gets `PATH` (the given dirs, then
/// `/usr/bin:/bin`), `HOME` (a fresh directory), `HERD_HOME`, and only the caller-context
/// variables the test names. Never `HERDR_SOCKET_PATH`, never anything inherited.
///
/// [`CleanCommand::run`] blocks: see the crate's runtime rule.
pub struct CleanCommand {
    bin: PathBuf,
    herd_home: PathBuf,
    path_dirs: Vec<PathBuf>,
    vars: Vec<(String, OsString)>,
    stdin: Option<Vec<u8>>,
    /// Keeps standard input open, with nothing written, for this long (`(sleep N) | cmd`).
    stdin_held: Option<Duration>,
    cwd: Option<PathBuf>,
    timeout: Duration,
}

impl CleanCommand {
    /// A command for `bin` with `HERD_HOME` set to the home's root.
    pub fn new(bin: &Path, home: &Home) -> Self {
        CleanCommand {
            bin: bin.to_path_buf(),
            herd_home: home.root(),
            path_dirs: Vec::new(),
            vars: Vec::new(),
            stdin: None,
            stdin_held: None,
            cwd: None,
            timeout: Duration::from_secs(60),
        }
    }

    /// Sets `HERDR_PANE_ID`, as herdr does in a pane.
    pub fn pane(self, pane: &str) -> Self {
        self.env("HERDR_PANE_ID", pane)
    }

    /// Sets `HERD_SESSION`, as herd does in a pane it starts.
    pub fn herd_session(self, id: &str) -> Self {
        self.env("HERD_SESSION", id)
    }

    /// Puts a directory before the others on `PATH`.
    pub fn path_prepend(mut self, dir: &Path) -> Self {
        self.path_dirs.insert(0, dir.to_path_buf());
        self
    }

    /// Feeds these bytes to standard input (otherwise stdin is empty).
    pub fn stdin(mut self, bytes: &[u8]) -> Self {
        self.stdin = Some(bytes.to_vec());
        self
    }

    /// Gives the child a standard input that stays open, with nothing written, for `d`, as
    /// `(sleep N) | cmd` does. A child that reads standard input waits that long.
    pub fn stdin_held_open(mut self, d: Duration) -> Self {
        self.stdin_held = Some(d);
        self
    }

    /// Sets another variable the test names (a harness's session id variable, for example).
    ///
    /// Panics for `HERDR_SOCKET_PATH` and `HERDR_SESSION`: no child may see the live herdr.
    pub fn env(mut self, key: &str, value: impl Into<OsString>) -> Self {
        assert!(
            !FORBIDDEN.contains(&key),
            "{key} points at the owner's live herdr and is never given to a child"
        );
        self.vars.retain(|(k, _)| k != key);
        self.vars.push((key.to_string(), value.into()));
        self
    }

    /// Runs the child in this directory (default: the home's root).
    pub fn cwd(mut self, dir: &Path) -> Self {
        self.cwd = Some(dir.to_path_buf());
        self
    }

    /// Kills the child after this long (default 60 s); the output then has the signal's
    /// code.
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = d;
        self
    }

    /// Runs the command with these arguments and waits for it.
    ///
    /// Blocks the calling thread: a test hosting a daemon or `FakeHerdr` in process calls it
    /// inside `tokio::task::spawn_blocking` on a multi-thread runtime.
    pub fn run(self, args: &[&str]) -> Output {
        let home_dir = crate::home::test_dir();
        let mut path: Vec<PathBuf> = self.path_dirs.clone();
        path.push(PathBuf::from("/usr/bin"));
        path.push(PathBuf::from("/bin"));
        let path = std::env::join_paths(path).expect("PATH dirs without ':'");

        let mut cmd = Command::new(&self.bin);
        cmd.args(args)
            .env_clear()
            .env("PATH", path)
            .env("HOME", home_dir.path())
            .env("HERD_HOME", &self.herd_home)
            .current_dir(self.cwd.as_deref().unwrap_or(&self.herd_home))
            .stdin(if self.stdin.is_some() || self.stdin_held.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in &self.vars {
            cmd.env(k, v);
        }

        let start = Instant::now();
        let mut child = cmd
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {}: {e}", self.bin.display()));
        if let Some(bytes) = self.stdin.clone() {
            let mut stdin = child.stdin.take().expect("piped stdin");
            std::thread::spawn(move || {
                let _ = stdin.write_all(&bytes);
            });
        } else if let Some(d) = self.stdin_held {
            let stdin = child.stdin.take().expect("piped stdin");
            std::thread::spawn(move || {
                std::thread::sleep(d);
                drop(stdin);
            });
        }
        let mut out_pipe = child.stdout.take().expect("piped stdout");
        let mut err_pipe = child.stderr.take().expect("piped stderr");
        let out_t = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = out_pipe.read_to_end(&mut b);
            b
        });
        let err_t = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = err_pipe.read_to_end(&mut b);
            b
        });
        let status = loop {
            if let Some(status) = child.try_wait().expect("wait for the child") {
                break status;
            }
            if start.elapsed() > self.timeout {
                let _ = child.kill();
                break child.wait().expect("wait for the killed child");
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        let elapsed = start.elapsed();
        let stdout = String::from_utf8_lossy(&out_t.join().unwrap_or_default()).into_owned();
        let stderr = String::from_utf8_lossy(&err_t.join().unwrap_or_default()).into_owned();
        let code = status.code().unwrap_or_else(|| {
            use std::os::unix::process::ExitStatusExt;
            status.signal().map_or(-1, |s| 128 + s)
        });
        Output {
            code,
            stdout,
            stderr,
            elapsed,
        }
    }
}
