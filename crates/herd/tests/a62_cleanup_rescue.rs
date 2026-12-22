//! Cleanup, the safety fixes (profile.md section 3, "`[cleanup]`"): a worktree herd removes
//! leaves a rescue, a worktree herd keeps says why once, and a commit after the merge says so.
//!
//! The forge is herd-testkit's GitHub twin, through its `gh`. `wt` is a stand-in over real
//! git: `wt open` adds a git worktree of a real clone, `wt ls` reads its head and status, and
//! `wt rm` removes it with every file in it, as `wt rm` does with ignored files.
//!
//! - Before herd removes a worktree it records `refs/herd/rescue/<item>/<head>` in the clone
//!   and copies the worktree's ignored files, smallest first up to `rescue_max_mb`, into
//!   `state/rescue/`, with the rest listed in `left-out.txt`. Past `rescue_days` herd drops
//!   the ref and the folder.
//! - A worktree herd keeps for a reason that passes by itself (`unknown`, `in_use`, …) gets one
//!   notice per reason, not one per look.
//! - A commit after the head of the merged pull request keeps the worktree, and the notice
//!   says exactly that.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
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

/// `wt` over real git. `mode` says what `wt ls` reads besides the facts: `ok`, `unknown`
/// (a fact it couldn't read) or `in_use` (a process holds it).
struct GitWt {
    clone: PathBuf,
    root: PathBuf,
    mode: Mutex<&'static str>,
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
        let status = git(Path::new(path), &["status", "--porcelain"]);
        let untracked = status.lines().filter(|l| l.starts_with("??")).count();
        let tracked = status.lines().filter(|l| !l.starts_with("??")).count();
        let mode = *self.mode.lock().unwrap();
        let unknown: Vec<&str> = if mode == "unknown" {
            vec!["processes"]
        } else {
            vec![]
        };
        let holders: Vec<Value> = if mode == "in_use" {
            vec![json!({"label": "vim (pid 7)"})]
        } else {
            vec![]
        };
        Ok(Some(json!({
            "path": path, "branch": BRANCH, "head": head, "state": "ok", "locked": null,
            "lock_stale": false, "tracked": tracked, "untracked": untracked,
            "ignored_keep": [], "reachable": true, "submodules": false, "holders": holders,
            "unknown": unknown, "unique": 1, "in_main": false, "unpushed": 1,
        })))
    }
    fn remove(&self, path: &str) -> Result<Value, String> {
        git(&self.clone, &["worktree", "remove", "--force", path]);
        self.removed.lock().unwrap().push(path.to_string());
        Ok(json!({"path": path, "branch": BRANCH, "removed": true}))
    }
}

/// A clone of `example-org/app` with one commit that ignores `build/` and `*.log`.
fn clone_of(dir: &Path) -> PathBuf {
    let clone = dir.join("repos").join("app");
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    std::fs::write(clone.join(".gitignore"), "build/\n*.log\n").unwrap();
    std::fs::write(clone.join("README.md"), "app\n").unwrap();
    git(&clone, &["add", "."]);
    git(&clone, &["commit", "-q", "-m", "start"]);
    clone
}

/// `example-org/app#12` open on `BRANCH`; a rig with `[cleanup]` (and `extra` in it), both
/// kinds at `auto`, reading the twin, with `wt` over real git.
async fn rig(hub: &GitHubTwin, extra: &str) -> (Rig, Arc<GitWt>) {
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
    std::fs::write(&pfile, format!("{text}\n[cleanup]\n{extra}")).unwrap();
    let wt = Arc::new(GitWt {
        clone: clone_of(r.scratch.path()),
        root: r.scratch.path().join("worktrees"),
        mode: Mutex::new("ok"),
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
            json!({"id": "c_a62_worker_0001", "kind": "pr_session.start",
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

/// The rescue folders under `state/rescue/`.
fn rescues(r: &Rig) -> Vec<PathBuf> {
    let dir = r.home.home.state_dir().join("rescue");
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a62_a_removed_worktree_leaves_a_rescue_ref_and_its_ignored_files() {
    let hub = GitHubTwin::start("example-user");
    let (mut r, wt) = rig(&hub, "rescue_max_mb = 1\n").await;
    let (sid, path) = worker(&mut r).await;
    let head = commit(&path, "widget");
    // Ignored files: two small ones, and one past the cap.
    let p = Path::new(&path);
    std::fs::create_dir_all(p.join("build")).unwrap();
    std::fs::write(p.join("build/out.bin"), "built").unwrap();
    std::fs::write(p.join("debug.log"), "log line").unwrap();
    std::fs::write(p.join("build/big.bin"), vec![7u8; 2 * 1024 * 1024]).unwrap();
    merge(&r, &hub, &head).await;
    removed(&r, &sid).await;
    assert!(!p.exists());
    assert_eq!(wt.removed.lock().unwrap().len(), 1);

    // The clone has a ref to the worktree's head.
    let refs = git(
        &wt.clone,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/herd/rescue/",
        ],
    );
    let want = format!("refs/herd/rescue/adhoc/app-12/{} {head}", &head[..12]);
    assert_eq!(refs, want);

    // The ignored files, smallest first up to the cap, and the rest listed.
    let dirs = rescues(&r);
    assert_eq!(dirs.len(), 1, "{dirs:?}");
    let d = &dirs[0];
    assert_eq!(
        std::fs::read_to_string(d.join("files/build/out.bin")).unwrap(),
        "built"
    );
    assert_eq!(
        std::fs::read_to_string(d.join("files/debug.log")).unwrap(),
        "log line"
    );
    assert!(!d.join("files/build/big.bin").exists());
    let left = std::fs::read_to_string(d.join("left-out.txt")).unwrap();
    assert!(left.contains("build/big.bin"), "{left}");
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(d.join("rescue.json")).unwrap()).unwrap();
    assert_eq!(record["ref"], want.split(' ').next().unwrap());
    assert_eq!(record["head"], head);
    assert_eq!(record["session"], sid);
    assert_eq!(record["worktree"], path);

    // Past rescue_days herd drops the ref and the folder.
    let mut old = record.clone();
    old["made_at"] = json!(0);
    std::fs::write(d.join("rescue.json"), old.to_string()).unwrap();
    r.until("the rescue dropped", T, || async { rescues(&r).is_empty() })
        .await;
    let refs = git(&wt.clone, &["for-each-ref", "refs/herd/rescue/"]);
    assert_eq!(refs, "");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a62_a_kept_worktree_says_why_once_per_reason() {
    let hub = GitHubTwin::start("example-user");
    let (mut r, wt) = rig(&hub, "").await;
    let (sid, path) = worker(&mut r).await;
    let head = commit(&path, "widget");
    *wt.mode.lock().unwrap() = "unknown";
    merge(&r, &hub, &head).await;

    // wt can't read a fact: herd keeps the worktree, asks again on each look, and says why
    // once.
    r.until("the first notice", T, || async {
        !notices(&r).await.is_empty()
    })
    .await;
    passes(&r).await;
    let n = notices(&r).await;
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(
        n[0].contains(&path) && n[0].contains("could not read") && n[0].contains("looks again"),
        "{n:?}"
    );
    // Another reason: one more notice, once.
    *wt.mode.lock().unwrap() = "in_use";
    r.until("the second notice", T, || async {
        notices(&r).await.len() >= 2
    })
    .await;
    passes(&r).await;
    let n = notices(&r).await;
    assert_eq!(n.len(), 2, "{n:?}");
    assert!(n[1].contains("in use by vim (pid 7)"), "{n:?}");
    // It passes: the worktree goes.
    *wt.mode.lock().unwrap() = "ok";
    removed(&r, &sid).await;
    assert_eq!(notices(&r).await.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a62_a_commit_after_the_merged_head_keeps_the_worktree_and_says_so() {
    let hub = GitHubTwin::start("example-user");
    let (mut r, wt) = rig(&hub, "").await;
    let (sid, path) = worker(&mut r).await;
    let merged = commit(&path, "widget");
    commit(&path, "after");
    merge(&r, &hub, &merged).await;
    r.until("worktree.remove refused", T, || async {
        !of_kind(&r, &sid, CommandKind::WorktreeRemove)
            .await
            .is_empty()
    })
    .await;
    let kept = of_kind(&r, &sid, CommandKind::WorktreeRemove)
        .await
        .remove(0);
    assert_eq!(
        (kept.status.as_str(), kept.reason.as_deref()),
        ("refused", Some("after_merge")),
        "{kept:?}"
    );
    r.until("the notice", T, || async { !notices(&r).await.is_empty() })
        .await;
    passes(&r).await;
    let n = notices(&r).await;
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(
        n[0].contains(&path) && n[0].contains("after the head of its merged pull request"),
        "{n:?}"
    );
    assert!(Path::new(&path).exists());
    assert!(wt.removed.lock().unwrap().is_empty());
}
