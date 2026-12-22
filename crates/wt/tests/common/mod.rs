//! Test world: everything lives in one fresh temporary folder. The binary is started with a
//! cleared environment, `HOME`, the config and every root inside that folder, and `WT_SANDBOX`
//! set to it, so a test that forgot to override a root fails at once instead of reaching a real
//! repository. git may only use the `file` transport, so nothing can reach the network.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

pub const BIN: &str = env!("CARGO_BIN_EXE_wt");

/// The guard's deadline for a run that tests its rules: a minute, which no run reaches. With the
/// default 50 ms a busy machine turns a rule's answer into the deadline's (a deny), so the rules
/// would be tested against the clock. The deadline has tests of its own (`g41_*` in guard.rs).
pub const GUARD_ROOM: (&str, &str) = ("WT_GUARD_DEADLINE_MS", "60000");

pub struct World {
    _tmp: tempfile::TempDir,
    pub root: PathBuf,
    pub home: PathBuf,
    pub repos: PathBuf,
    pub worktrees: PathBuf,
    pub state: PathBuf,
    pub config_file: PathBuf,
    pub fakebin: PathBuf,
    sections: BTreeMap<String, Vec<String>>,
}

#[derive(Debug)]
pub struct Run {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Run {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|e| {
            panic!(
                "stdout is not JSON ({e}): {:?}\nstderr: {}",
                self.stdout, self.stderr
            )
        })
    }

    pub fn ok(&self) -> &Run {
        assert_eq!(
            self.code, 0,
            "expected exit 0\nstdout: {}\nstderr: {}",
            self.stdout, self.stderr
        );
        self
    }

    /// The path a command printed: the last stdout line.
    pub fn path(&self) -> PathBuf {
        PathBuf::from(self.stdout.lines().last().unwrap_or(""))
    }
}

/// A helper process that is killed when the test ends.
pub struct Helper(pub Child);

impl Helper {
    pub fn pid(&self) -> u32 {
        self.0.id()
    }

    pub fn stop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.stop();
    }
}

impl World {
    pub fn new() -> World {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let w = World {
            home: root.join("home"),
            repos: root.join("repos"),
            worktrees: root.join("repos/worktrees"),
            state: root.join("state"),
            config_file: root.join("config.toml"),
            fakebin: root.join("fakebin"),
            _tmp: tmp,
            root,
            sections: BTreeMap::new(),
        };
        for d in [&w.home, &w.repos, &w.worktrees, &w.state, &w.fakebin] {
            std::fs::create_dir_all(d).unwrap();
        }
        // No background maintenance: after a commit git may start a detached helper whose
        // working directory is the worktree, and the in-use scan would (rightly) see it.
        std::fs::write(
            w.root.join("gitconfig"),
            "[maintenance]\n\tauto = false\n[gc]\n\tauto = 0\n",
        )
        .unwrap();
        let mut w = w;
        w.set(
            "roots",
            &format!(
                "repos = \"{}\"\nworktrees = \"{}\"\nstate = \"{}\"",
                w.repos.display(),
                w.worktrees.display(),
                w.state.display()
            ),
        );
        // No PR lookup and no crontab read unless a test asks for it.
        w.set("pr", "lookup = \"off\"");
        w.set("in_use", "crontab = false");
        w
    }

    /// Replace one config section and rewrite the file.
    pub fn set(&mut self, section: &str, body: &str) -> &mut World {
        self.sections.insert(
            section.to_string(),
            body.lines().map(String::from).collect(),
        );
        self.write_config();
        self
    }

    fn write_config(&self) {
        let mut text = String::new();
        // Tables without a dot first, so sub-tables follow their parents.
        let mut keys: Vec<&String> = self.sections.keys().collect();
        keys.sort_by_key(|k| (k.contains('.'), k.to_string()));
        for k in keys {
            text.push_str(&format!("[{k}]\n{}\n\n", self.sections[k].join("\n")));
        }
        std::fs::write(&self.config_file, text).unwrap();
    }

    /// The whole environment a child of this world gets.
    pub fn env(&self) -> Vec<(&'static str, String)> {
        let path = format!(
            "{}:{}",
            self.fakebin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let s = |p: &Path| p.display().to_string();
        vec![
            ("PATH", path),
            ("HOME", s(&self.home)),
            ("WT_CONFIG", s(&self.config_file)),
            ("WT_SANDBOX", s(&self.root)),
            ("GIT_CONFIG_GLOBAL", s(&self.root.join("gitconfig"))),
            ("GIT_CONFIG_SYSTEM", "/dev/null".into()),
            ("GIT_ALLOW_PROTOCOL", "file".into()),
            ("GIT_AUTHOR_NAME", "Test".into()),
            ("GIT_AUTHOR_EMAIL", "test@example.test".into()),
            ("GIT_COMMITTER_NAME", "Test".into()),
            ("GIT_COMMITTER_EMAIL", "test@example.test".into()),
            ("TZ", "UTC".into()),
        ]
    }

    fn base_env(&self, cmd: &mut Command) {
        cmd.env_clear().envs(self.env());
    }

    /// Run the real binary in `dir` with extra environment variables.
    pub fn wt_env(
        &self,
        dir: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        stdin: Option<&[u8]>,
    ) -> Run {
        let mut cmd = Command::new(BIN);
        self.base_env(&mut cmd);
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.args(args)
            .current_dir(dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = cmd.spawn().unwrap();
        if let Some(data) = stdin {
            let mut si = child.stdin.take().unwrap();
            // The guard may answer before it has read everything (a payload over the limit).
            let _ = si.write_all(data);
        }
        let out = child.wait_with_output().unwrap();
        Run {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// Start the real binary in `dir` and return at once; stdout and stderr are discarded.
    pub fn spawn_wt(&self, dir: &Path, args: &[&str]) -> Child {
        let mut cmd = Command::new(BIN);
        self.base_env(&mut cmd);
        cmd.args(args)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    pub fn wt(&self, args: &[&str]) -> Run {
        self.wt_env(&self.root, args, &[], None)
    }

    pub fn wt_in(&self, dir: &Path, args: &[&str]) -> Run {
        self.wt_env(dir, args, &[], None)
    }

    /// Run `wt guard` with a payload on stdin, its deadline out of reach ([`GUARD_ROOM`]).
    pub fn guard(&self, flags: &[&str], payload: &str) -> Run {
        let mut args = vec!["guard"];
        args.extend_from_slice(flags);
        self.wt_env(&self.home, &args, &[GUARD_ROOM], Some(payload.as_bytes()))
    }

    /// Run real git in `dir`; panics when it fails. Returns trimmed stdout.
    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let (ok, out, err) = self.try_git(dir, args);
        assert!(ok, "git {args:?} in {} failed: {err}", dir.display());
        out
    }

    pub fn try_git(&self, dir: &Path, args: &[&str]) -> (bool, String, String) {
        let mut cmd = Command::new("git");
        self.base_env(&mut cmd);
        let out = cmd.args(args).current_dir(dir).output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        )
    }

    pub fn commit(&self, dir: &Path, file: &str, text: &str) -> String {
        std::fs::write(dir.join(file), text).unwrap();
        self.git(dir, &["add", file]);
        self.git(dir, &["commit", "-q", "-m", &format!("add {file}")]);
        self.git(dir, &["rev-parse", "HEAD"])
    }

    /// A parent checkout under the repos root with one commit on `main`.
    pub fn repo(&self, name: &str) -> PathBuf {
        self.repo_at(&self.repos.join(name))
    }

    pub fn repo_at(&self, path: &Path) -> PathBuf {
        std::fs::create_dir_all(path).unwrap();
        self.git(path, &["init", "-q", "-b", "main", "."]);
        self.commit(path, "README.md", "hello\n");
        path.to_path_buf()
    }

    /// A bare repository outside the repos root with one commit on `default`, and a clone of it
    /// under the repos root. Returns (origin, parent).
    pub fn cloned_repo(&self, name: &str, default: &str) -> (PathBuf, PathBuf) {
        let seed = self.root.join("seed").join(name);
        std::fs::create_dir_all(&seed).unwrap();
        self.git(&seed, &["init", "-q", "-b", default, "."]);
        self.commit(&seed, "README.md", "hello\n");
        let origin = self.root.join("origins").join(format!("{name}.git"));
        std::fs::create_dir_all(origin.parent().unwrap()).unwrap();
        self.git(
            &self.root,
            &[
                "clone",
                "-q",
                "--bare",
                seed.to_str().unwrap(),
                origin.to_str().unwrap(),
            ],
        );
        let parent = self.repos.join(name);
        self.git(
            &self.root,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                parent.to_str().unwrap(),
            ],
        );
        (origin, parent)
    }

    /// Push a new commit on `branch` to the bare origin, through a scratch clone.
    pub fn push_to_origin(&self, origin: &Path, branch: &str, file: &str) -> String {
        let scratch =
            self.root
                .join("scratch")
                .join(format!("{}-{}", branch.replace('/', "-"), file));
        std::fs::create_dir_all(scratch.parent().unwrap()).unwrap();
        self.git(
            &self.root,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                scratch.to_str().unwrap(),
            ],
        );
        let (exists, _, _) = self.try_git(
            &scratch,
            &["rev-parse", "--verify", "-q", &format!("origin/{branch}")],
        );
        if exists {
            self.git(
                &scratch,
                &["checkout", "-q", "-B", branch, &format!("origin/{branch}")],
            );
        } else {
            self.git(&scratch, &["checkout", "-q", "-b", branch]);
        }
        let head = self.commit(&scratch, file, "from origin\n");
        self.git(&scratch, &["push", "-q", "origin", branch]);
        head
    }

    /// A long-running helper whose working directory is `dir`.
    pub fn sleeper(&self, dir: &Path) -> Helper {
        self.sleeper_named("sleep", dir)
    }

    /// A long-running process whose executable has the given file name (to stand in for a
    /// harness). macOS refuses to run a copy of a system binary, so this is a copy of the `wt`
    /// binary itself, parked in `wt guard` with stdin held open and a deadline far away.
    pub fn sleeper_named(&self, name: &str, dir: &Path) -> Helper {
        if name == "sleep" {
            let child = Command::new("/bin/sleep")
                .arg("300")
                .current_dir(dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            return Helper(child);
        }
        let program = self.root.join("helpers").join(name);
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        if !program.exists() {
            std::fs::copy(BIN, &program).unwrap();
        }
        let mut cmd = Command::new(program);
        self.base_env(&mut cmd);
        let child = cmd
            .arg("guard")
            .env("WT_GUARD_DEADLINE_MS", "600000")
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Helper(child)
    }

    /// Put an executable script first in PATH.
    pub fn fake_program(&self, name: &str, script: &str) {
        use std::os::unix::fs::PermissionsExt;
        let p = self.fakebin.join(name);
        std::fs::write(&p, script).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Run the real binary in `dir` with a payload on stdin (the worktree hooks).
    pub fn wt_stdin(&self, dir: &Path, args: &[&str], payload: &str) -> Run {
        self.wt_env(dir, args, &[], Some(payload.as_bytes()))
    }

    /// The environment for code that calls the library directly instead of the binary.
    pub fn lib_env(&self) -> wt::config::Env {
        wt::config::Env::from_pairs(&[
            ("HOME", self.home.to_str().unwrap()),
            ("WT_CONFIG", self.config_file.to_str().unwrap()),
            ("WT_SANDBOX", self.root.to_str().unwrap()),
        ])
    }

    /// Every file and folder under the world root with its size, plus git's own view of every
    /// parent: a fingerprint to prove that a command changed nothing.
    pub fn fingerprint(&self) -> Vec<String> {
        fn walk(dir: &Path, out: &mut Vec<String>) {
            let Ok(rd) = std::fs::read_dir(dir) else {
                return;
            };
            for e in rd.flatten() {
                let p = e.path();
                let meta = std::fs::symlink_metadata(&p).unwrap();
                if meta.file_type().is_dir() {
                    out.push(format!("d {}", p.display()));
                    walk(&p, out);
                } else if meta.file_type().is_symlink() {
                    out.push(format!(
                        "l {} -> {:?}",
                        p.display(),
                        std::fs::read_link(&p).ok()
                    ));
                } else {
                    // The index is rewritten by read-only git commands; its size stays.
                    out.push(format!("f {} {}", p.display(), meta.len()));
                }
            }
        }
        let mut out = Vec::new();
        for top in [&self.repos, &self.root.join("elsewhere"), &self.home] {
            walk(top, &mut out);
        }
        out.push(format!("log {}", self.log_lines().len()));
        out.retain(|l| {
            !l.contains("/.git/") || l.contains("/.git/worktrees") || l.contains("/refs/")
        });
        out.sort();
        out
    }

    /// A git wrapper first in PATH that appends every call to a file and fails the calls whose
    /// arguments contain all of `fail_when` (space-separated words). Returns the call log.
    pub fn spy_git(&self, fail_when: &str) -> PathBuf {
        let real = String::from_utf8(
            Command::new("sh")
                .args(["-c", "command -v git"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let calls = self.root.join("git-calls.log");
        let mut script = format!("#!/bin/sh\necho \"$*\" >> '{}'\n", calls.display());
        if !fail_when.is_empty() {
            script.push_str("hit=1\n");
            for word in fail_when.split(' ') {
                script.push_str(&format!(
                    "found=0; for a in \"$@\"; do [ \"$a\" = '{word}' ] && found=1; done; [ $found = 1 ] || hit=0\n"
                ));
            }
            script
                .push_str("if [ $hit = 1 ]; then echo 'boom from the fake git' >&2; exit 1; fi\n");
        }
        script.push_str(&format!("exec {} \"$@\"\n", real.trim()));
        self.fake_program("git", &script);
        calls
    }

    pub fn log_lines(&self) -> Vec<serde_json::Value> {
        read_jsonl(&self.state.join("log.jsonl"))
    }

    pub fn guard_log(&self) -> Vec<serde_json::Value> {
        read_jsonl(&self.state.join("guard.jsonl"))
    }
}

pub fn read_jsonl(path: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("bad log line {l:?}: {e}")))
        .collect()
}
