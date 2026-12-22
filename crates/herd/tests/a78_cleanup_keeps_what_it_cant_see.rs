//! Cleanup keeps what it can't see (profile.md section 3, "`[cleanup]`"). herd removes a
//! worktree unattended, so anything `wt` finds in it keeps it, and a rescue says what it
//! didn't keep.
//!
//! - Every holder `wt ls` names keeps the worktree, the ones `wt rm` only warns about too: a
//!   live session that works in it by its path, a shell at its prompt in it. PR #71 removed
//!   the worktree from under a live agent herd didn't start. The notice names the holder, once
//!   per reason.
//! - A rescue doesn't copy what `wt` reads as made again by a build, names it once in
//!   `left-out.txt`, and names there everything else it didn't copy. When anything was left
//!   out, a notice says so.
//!
//! The forge is herd-testkit's GitHub twin, through its `gh`. `wt` is a stand-in over real
//! git, as in a62: `wt open` adds a git worktree of a real clone, `wt ls` reads its head and
//! status and names the holders a test sets, and `wt rm` removes it with every file in it.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use herd_exec::rescue::Rebuilt;
use herd_exec::Worktrees;
use herd_forge::{GhCli, GitHub};
use herd_protocol::CommandKind;
use herd_store::model::{Command, CommandFilter};
use herd_testkit::GitHubTwin;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(20);
const REPO: &str = "example-org/app";
const BRANCH: &str = "example-user/acme-12-widget";

/// Runs git in `dir`; its trimmed output. Panics when git fails.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Process::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Example",
            "-c",
            "user.email=example@example.com",
        ])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// `wt` over real git. `holders` is what `wt ls` says holds the worktree.
struct GitWt {
    clone: PathBuf,
    root: PathBuf,
    holders: Mutex<Value>,
    removed: Mutex<Vec<String>>,
}

impl Worktrees for GitWt {
    fn exists(&self, _repo: &str, _branch: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn create(&self, _repo: &str, branch: &str, _existing: bool) -> Result<PathBuf, String> {
        let p = self.root.join("app").join(branch.replace('/', "-"));
        std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
        git(
            &self.clone,
            &["worktree", "add", "-b", branch, p.to_str().unwrap(), "HEAD"],
        );
        Ok(std::fs::canonicalize(&p).unwrap())
    }
    fn row(&self, _repo: &str, path: &str) -> Result<Option<Value>, String> {
        if !Path::new(path).exists() {
            return Ok(None);
        }
        let head = git(Path::new(path), &["rev-parse", "HEAD"]);
        Ok(Some(json!({
            "path": path, "branch": BRANCH, "head": head, "state": "ok", "locked": null,
            "lock_stale": false, "tracked": 0, "untracked": 0, "ignored_keep": [],
            "reachable": true, "submodules": false,
            "holders": self.holders.lock().unwrap().clone(),
            "unknown": [], "unique": 1, "in_main": false, "unpushed": 1,
        })))
    }
    fn remove(&self, path: &str) -> Result<Value, String> {
        git(&self.clone, &["worktree", "remove", "--force", path]);
        self.removed.lock().unwrap().push(path.to_string());
        Ok(json!({"path": path, "branch": BRANCH, "removed": true}))
    }
    fn rebuilt(&self) -> Rebuilt {
        Rebuilt {
            names: vec!["target".into()],
            suffixes: vec![".pyc".into()],
        }
    }
}

/// A clone of `example-org/app` with one commit that ignores `target/`, `local/` and
/// `*.log`.
fn clone_of(dir: &Path) -> PathBuf {
    let clone = dir.join("repos").join("app");
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    std::fs::write(clone.join(".gitignore"), "target/\nlocal/\n*.log\n").unwrap();
    std::fs::write(clone.join("README.md"), "app\n").unwrap();
    git(&clone, &["add", "."]);
    git(&clone, &["commit", "-q", "-m", "start"]);
    clone
}

/// `example-org/app#12` open on `BRANCH`; a rig with `[cleanup]`, both kinds at `auto`,
/// reading the twin, with `wt` over real git.
async fn rig(hub: &GitHubTwin) -> (Rig, Arc<GitWt>) {
    hub.open_pr(REPO, 12, "0000000000000000000000000000000000000000");
    hub.edit(REPO, 12, |p| {
        p.title = "Add the widget".into();
        p.branch = BRANCH.into();
    });
    let fake = herdr_client::fake::FakeHerdr::start()
        .await
        .expect("fake herdr");
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"close.done\"", "auto".into())
            .set("policy.toml", "levels.\"worktree.remove\"", "auto".into())
    })
    .await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, format!("{text}\n[cleanup]\n")).unwrap();
    let wt = Arc::new(GitWt {
        clone: clone_of(r.scratch.path()),
        root: r.scratch.path().join("worktrees"),
        holders: Mutex::new(json!([])),
        removed: Mutex::new(Vec::new()),
    });
    r.worktrees = Some(wt.clone());
    r.forge = herdd::ForgeSetup {
        client: Some(Arc::new(GhCli::new(hub.gh())) as Arc<dyn GitHub>),
        poll_override: Some(Duration::from_millis(200)),
    };
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    (r, wt)
}

/// A worker on #12 in its worktree, resting: (session, worktree).
async fn worker(r: &mut Rig) -> (String, String) {
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a78_worker_0001", "kind": "pr_session.start",
                   "params": {"repo": REPO, "pr": 12, "task": "ci"}}),
        )
        .await;
    let id = v["result"]["command"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{v}"))
        .to_string();
    let c = r
        .wait_status(&id, &["done", "failed", "unknown", "refused"], T)
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let sid = c.session_id.clone().unwrap();
    r.until("the worker resting", T, || async {
        r.session(&sid).await.status.is_resting()
    })
    .await;
    let path = r.session(&sid).await.worktree.expect("a worktree");
    (sid, path)
}

/// A commit in the worktree; its head.
fn commit(path: &str, what: &str) -> String {
    let p = Path::new(path);
    std::fs::write(p.join(format!("{what}.txt")), what).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-q", "-m", what]);
    git(p, &["rev-parse", "HEAD"])
}

async fn of_kind(r: &Rig, sid: &str, kind: CommandKind) -> Vec<Command> {
    let sid = sid.to_string();
    r.d()
        .store()
        .read(move |v| v.commands(&CommandFilter::of_session(&sid, kind)))
        .await
        .unwrap()
}

async fn notices(r: &Rig) -> Vec<String> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == "cleanup")
        .map(|p| p["text"].as_str().unwrap_or("").to_string())
        .collect()
}

/// GitHub squash-merges #12 at `head`, and herd reads the item done.
async fn merge(r: &Rig, hub: &GitHubTwin, head: &str) {
    hub.edit(REPO, 12, |p| {
        p.head = head.to_string();
        p.state = "MERGED".into();
        p.merge_commit = Some("f000000000000000000000000000000000000001".into());
    });
    r.until("the item done", T, || async {
        r.d()
            .store()
            .read(|v| v.item("adhoc/app-12"))
            .await
            .unwrap()
            .is_some_and(|i| i.state.as_str() == "done")
    })
    .await;
}

async fn removed(r: &Rig, sid: &str) {
    r.until("worktree.remove done", T, || async {
        of_kind(r, sid, CommandKind::WorktreeRemove)
            .await
            .iter()
            .any(|c| c.status.as_str() == "done")
    })
    .await;
}

async fn passes(r: &Rig) {
    tokio::time::sleep(r.timings.cleanup_scan * 6).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a78_a_holder_wt_rm_only_warns_about_keeps_the_worktree_unattended() {
    let hub = GitHubTwin::start("example-user");
    let (mut r, wt) = rig(&hub).await;
    let (sid, path) = worker(&mut r).await;
    let head = commit(&path, "widget");
    // Another agent, one herd didn't start, works in the worktree by its full path.
    *wt.holders.lock().unwrap() =
        json!([{"kind": "transcript", "strength": "soft", "label": "claude:lead"}]);
    merge(&r, &hub, &head).await;
    r.until("the notice", T, || async { !notices(&r).await.is_empty() })
        .await;
    passes(&r).await;
    let n = notices(&r).await;
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(
        n[0].contains(&path)
            && n[0].contains("in use by claude:lead (a live session that mentioned its path)")
            && n[0].contains("looks again"),
        "{n:?}"
    );
    assert!(Path::new(&path).exists());
    assert!(wt.removed.lock().unwrap().is_empty());
    // A shell at its prompt in it keeps it too, and the same reason says nothing again.
    *wt.holders.lock().unwrap() =
        json!([{"kind": "shell", "strength": "soft", "label": "zsh:12", "pid": 12}]);
    passes(&r).await;
    assert!(Path::new(&path).exists());
    assert!(wt.removed.lock().unwrap().is_empty());
    assert_eq!(notices(&r).await.len(), 1);
    // Nothing holds it any more: it goes.
    *wt.holders.lock().unwrap() = json!([]);
    removed(&r, &sid).await;
    assert!(!Path::new(&path).exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a78_a_rescue_says_what_it_left_out_and_skips_what_a_build_makes() {
    let hub = GitHubTwin::start("example-user");
    let (mut r, wt) = rig(&hub).await;
    let (sid, path) = worker(&mut r).await;
    let head = commit(&path, "widget");
    let p = Path::new(&path);
    std::fs::create_dir_all(p.join("target/debug")).unwrap();
    std::fs::write(p.join("target/debug/app"), vec![7u8; 4096]).unwrap();
    std::fs::write(p.join("debug.log"), "log line").unwrap();
    std::fs::create_dir_all(p.join("local")).unwrap();
    let fifo = Process::new("mkfifo")
        .arg(p.join("local/pipe"))
        .status()
        .unwrap();
    assert!(fifo.success());
    merge(&r, &hub, &head).await;
    removed(&r, &sid).await;
    assert!(!p.exists());
    assert_eq!(wt.removed.lock().unwrap().len(), 1);

    let dir = r.home.home.state_dir().join("rescue");
    let d = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.is_dir())
        .expect("a rescue");
    assert_eq!(
        std::fs::read_to_string(d.join("files/debug.log")).unwrap(),
        "log line"
    );
    assert!(!d.join("files/target").exists(), "a build makes it again");
    let left = std::fs::read_to_string(d.join("left-out.txt")).unwrap();
    assert!(
        left.lines().any(|l| l == "target\tmade again by a build"),
        "{left}"
    );
    assert!(left.lines().any(|l| l == "local/pipe\tfifo"), "{left}");
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(d.join("rescue.json")).unwrap()).unwrap();
    assert_eq!(record["left_out"], 1, "{record}");
    r.until("the notice", T, || async { !notices(&r).await.is_empty() })
        .await;
    let n = notices(&r).await;
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(
        n[0].contains(&path) && n[0].contains("left out 1") && n[0].contains("left-out.txt"),
        "{n:?}"
    );
}
