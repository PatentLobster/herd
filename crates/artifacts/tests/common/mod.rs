//! Test world: everything lives in one fresh temporary folder: a store root, a state folder, a
//! config file and a fake home. The binary is started with a cleared environment and
//! `ARTIFACTS_SANDBOX` set to that folder, so a test that forgot to override a path fails at
//! once (exit 8) instead of reaching a real store. Servers bind port 0. Nothing here reads a
//! real store, a real harness folder or a herdr socket.
#![allow(dead_code)]

use artifacts::serve::handler::Handler;
use artifacts::serve::http::{Request, Response};
use artifacts::serve::Options;
use artifacts::{Config, Env, LoadOptions, Store};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub const BIN: &str = env!("CARGO_BIN_EXE_artifacts");

/// The port the handler tests pretend to listen on. No socket is involved.
pub const FAKE_PORT: u16 = 4000;

pub struct World {
    _tmp: tempfile::TempDir,
    /// The temporary folder, resolved.
    pub base: PathBuf,
    pub root: PathBuf,
    pub state: PathBuf,
    pub home: PathBuf,
    pub config_file: PathBuf,
    /// A port number that was free a moment ago; written into the config so nothing ever
    /// looks at a default port.
    pub port: u16,
    pub extra_env: Vec<(String, String)>,
}

#[derive(Debug)]
pub struct Run {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Run {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {:?}\nstderr: {}", self.stdout, self.stderr))
    }

    pub fn ok(&self) -> &Run {
        assert_eq!(self.code, 0, "expected exit 0\nstdout: {}\nstderr: {}", self.stdout, self.stderr);
        self
    }

    /// Assert the exit code and, from the `--json` envelope, `error.code`.
    pub fn fails(&self, exit: i32, code: &str) -> &Run {
        assert_eq!(self.code, exit, "exit code\nstdout: {}\nstderr: {}", self.stdout, self.stderr);
        let v = self.json();
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["code"], code, "{v}");
        assert_eq!(v["error"]["exit"], exit, "{v}");
        self
    }
}

pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

impl World {
    pub fn new() -> World {
        World::with_config("")
    }

    /// `extra` is appended to the config file (whole tables, for example `[limits]`).
    pub fn with_config(extra: &str) -> World {
        World::build(extra, "")
    }

    /// `store_keys` goes into the `[store]` table, `extra` after it.
    pub fn build(extra: &str, store_keys: &str) -> World {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let (root, state, home) = (base.join("store"), base.join("state"), base.join("home"));
        for d in [&home, &base.join("tmp")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(base.join("gitconfig"), "").unwrap();
        let port = free_port();
        let config_file = base.join("config.toml");
        let text =
            format!("[store]\nroot = {root:?}\nstate = {state:?}\n{store_keys}\n[serve]\nport = {port}\n{extra}\n");
        std::fs::write(&config_file, text).unwrap();
        World { _tmp: tmp, base, root, state, home, config_file, port, extra_env: Vec::new() }
    }

    pub fn set_env(&mut self, key: &str, value: &str) -> &mut Self {
        self.extra_env.push((key.to_string(), value.to_string()));
        self
    }

    /// The environment every command of this world gets.
    pub fn env_pairs(&self) -> Vec<(String, String)> {
        let s = |p: &Path| p.display().to_string();
        let mut env = vec![
            ("PATH".to_string(), std::env::var("PATH").unwrap_or_default()),
            ("HOME".to_string(), s(&self.home)),
            ("TMPDIR".to_string(), s(&self.base.join("tmp"))),
            ("ARTIFACTS_SANDBOX".to_string(), s(&self.base)),
            ("ARTIFACTS_CONFIG".to_string(), s(&self.config_file)),
            ("GIT_CONFIG_GLOBAL".to_string(), s(&self.base.join("gitconfig"))),
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
            ("GIT_AUTHOR_NAME".to_string(), "Test".to_string()),
            ("GIT_AUTHOR_EMAIL".to_string(), "test@example.invalid".to_string()),
            ("GIT_COMMITTER_NAME".to_string(), "Test".to_string()),
            ("GIT_COMMITTER_EMAIL".to_string(), "test@example.invalid".to_string()),
        ];
        env.extend(self.extra_env.iter().cloned());
        env
    }

    pub fn env(&self) -> Env {
        Env(self.env_pairs().into_iter().collect::<BTreeMap<_, _>>())
    }

    pub fn config(&self) -> Config {
        Config::load(&LoadOptions { env: Some(self.env()), port: None }).expect("the test config loads")
    }

    pub fn store(&self) -> Store {
        Store::open(&self.config()).unwrap()
    }

    pub fn cmd(&self) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.env_clear().envs(self.env_pairs()).current_dir(&self.base);
        cmd
    }

    pub fn run(&self, args: &[&str]) -> Run {
        self.run_with(args, &[], &self.base)
    }

    pub fn run_env(&self, args: &[&str], env: &[(&str, &str)]) -> Run {
        self.run_with(args, env, &self.base)
    }

    pub fn run_with(&self, args: &[&str], env: &[(&str, &str)], cwd: &Path) -> Run {
        let out = self
            .cmd()
            .args(args)
            .envs(env.iter().copied())
            .current_dir(cwd)
            .stdin(Stdio::null())
            .output()
            .expect("the binary starts");
        Run {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// Make an artifact with `new` and write its `index.html`. Returns the folder.
    pub fn artifact(&self, category: &str, slug: &str, html: &str) -> PathBuf {
        self.run(&["new", category, slug, "--title", &format!("Title of {slug}")]).ok();
        let dir = self.root.join(category).join(slug);
        std::fs::write(dir.join("index.html"), html).unwrap();
        dir
    }

    pub fn meta(&self, path: &str) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(self.root.join(path).join("meta.json")).unwrap()).unwrap()
    }

    /// A handler over this world's store, as herdd or `serve` would build it, with no socket.
    pub fn handler(&self) -> Handler {
        self.handler_with(|_| {})
    }

    pub fn handler_with(&self, change: impl FnOnce(&mut Options)) -> Handler {
        let store = self.store();
        let mut opts = Options::from_config(store.config());
        opts.hold = Duration::from_millis(300);
        opts.poll = Duration::from_millis(50);
        opts.settle = Duration::from_millis(10);
        change(&mut opts);
        Handler::new(&store, opts, FAKE_PORT).unwrap()
    }

    /// Everything in the temporary folder outside the store root and the state folder: path,
    /// kind and content. Compared before and after a command that must not write there.
    pub fn outside(&self) -> BTreeMap<PathBuf, String> {
        let mut out = BTreeMap::new();
        let mut stack = vec![self.base.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path == self.root || path == self.state {
                    continue;
                }
                let meta = std::fs::symlink_metadata(&path).unwrap();
                let what = if meta.is_dir() {
                    stack.push(path.clone());
                    "dir".to_string()
                } else if meta.file_type().is_symlink() {
                    format!("link {}", std::fs::read_link(&path).unwrap().display())
                } else {
                    format!("file {:?}", std::fs::read(&path).unwrap())
                };
                out.insert(path, what);
            }
        }
        out
    }
}

/// A request as a browser on this machine would send it.
pub fn get(target: &str) -> Request {
    Request::get(target).header("Host", &format!("localhost:{FAKE_PORT}"))
}

pub fn body(resp: &mut Response) -> Vec<u8> {
    resp.read_body().unwrap()
}

pub fn text(resp: &mut Response) -> String {
    String::from_utf8_lossy(&body(resp)).into_owned()
}

pub fn csp(resp: &Response) -> String {
    resp.header("Content-Security-Policy").unwrap_or("").to_string()
}

/// Send raw bytes to a loopback port and read the whole answer.
pub fn raw(port: u16, request: &[u8]) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let _ = s.write_all(request);
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    String::from_utf8_lossy(&out).into_owned()
}

pub fn http_get(port: u16, target: &str) -> String {
    raw(port, format!("GET {target} HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n").as_bytes())
}

pub fn status(answer: &str) -> u16 {
    answer.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0)
}
