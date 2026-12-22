//! herd closes finished sessions and removes their worktrees (profile.md section 3,
//! "`[cleanup]`"): with the table in the approved `policy.toml`, a worker whose pull request
//! merged gets one `close.done`, and once that close ran, its worktree goes through `wt rm`.
//! A worktree with unsaved work stays, with one notice. The forge is herd-testkit's GitHub
//! twin, through its `gh`; `wt` is a stand-in that makes a folder per branch and answers
//! `wt ls` and `wt rm` for it.

mod common;

use std::path::Path;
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
const HEAD: &str = "abc1234def0000000000000000000000000000aa";

/// `wt` as herd sees it: `wt open` makes a folder per branch, `wt ls` lists it with every
/// file in it as untracked, and its branch with one commit that is on no remote (GitHub
/// deleted the branch after a squash merge, so only the merged pull request has it). `wt rm`
/// refuses a folder with files in it and removes an empty one.
struct Wt {
    root: std::path::PathBuf,
    removed: Mutex<Vec<String>>,
}

impl Worktrees for Wt {
    fn exists(&self, _repo: &str, _branch: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn create(
        &self,
        repo: &str,
        branch: &str,
        _existing: bool,
    ) -> Result<std::path::PathBuf, String> {
        let name = repo.rsplit('/').next().unwrap_or(repo);
        let p = self.root.join(name).join(branch.replace('/', "-"));
        std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
        Ok(p)
    }
    fn row(&self, _repo: &str, path: &str) -> Result<Option<Value>, String> {
        let Ok(files) = std::fs::read_dir(path) else {
            return Ok(None);
        };
        Ok(Some(json!({
            "path": path, "branch": "example-user/acme-12-widget", "head": &HEAD[..10],
            "state": "ok", "locked": null, "lock_stale": false, "tracked": 0,
            "untracked": files.count(), "ignored_keep": [], "reachable": true,
            "submodules": false, "holders": [], "unknown": [], "unique": 1,
            "in_main": false, "unpushed": 1,
        })))
    }
    fn remove(&self, path: &str) -> Result<Value, String> {
        if std::fs::read_dir(path).map_err(|e| e.to_string())?.count() > 0 {
            return Err(format!("unsaved: {path} has unsaved work"));
        }
        std::fs::remove_dir(path).map_err(|e| e.to_string())?;
        self.removed.lock().unwrap().push(path.to_string());
        Ok(json!({"path": path, "branch": "example-user/acme-12-widget", "removed": true}))
    }
}

/// `example-org/app#12`, open at `HEAD` on `example-user/acme-12-widget`; a rig with
/// `[cleanup]` and both kinds at `auto`, reading the twin, with the stand-in `wt`.
async fn rig(hub: &GitHubTwin) -> (Rig, Arc<Wt>) {
    hub.open_pr(REPO, 12, HEAD);
    hub.edit(REPO, 12, |p| {
        p.title = "Add the widget".into();
        p.branch = "example-user/acme-12-widget".into();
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
    let wt = Arc::new(Wt {
        root: r.scratch.path().join("worktrees"),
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
            json!({"id": "c_a45_worker_0001", "kind": "pr_session.start",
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

/// The session's commands of one kind, oldest first.
async fn of_kind(r: &Rig, sid: &str, kind: CommandKind) -> Vec<Command> {
    let sid = sid.to_string();
    r.d()
        .store()
        .read(move |v| v.commands(&CommandFilter::of_session(&sid, kind)))
        .await
        .unwrap()
}

async fn notices(r: &Rig, kind: &str) -> Vec<String> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == kind)
        .map(|p| p["text"].as_str().unwrap_or("").to_string())
        .collect()
}

/// GitHub squash-merges #12, and herd reads the item done.
async fn merge(r: &Rig, hub: &GitHubTwin) {
    hub.edit(REPO, 12, |p| {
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

/// Several cleanup passes.
async fn passes(r: &Rig) {
    tokio::time::sleep(r.timings.cleanup_scan * 6).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a45_a_merged_items_worker_is_closed_once_and_its_worktree_goes_after_the_close() {
    let hub = GitHubTwin::start("example-user");
    let (mut r, wt) = rig(&hub).await;
    let (sid, path) = worker(&mut r).await;

    // While its pull request is open, the resting worker is not finished: nothing is filed.
    passes(&r).await;
    assert!(of_kind(&r, &sid, CommandKind::CloseDone).await.is_empty());

    // The owner holds the worker: the merge files nothing for it while the hold lasts.
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a45_hold_000001", "kind": "session.take_over",
                   "params": {"session": sid, "reason": "looking at it"}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    merge(&r, &hub).await;
    passes(&r).await;
    assert!(of_kind(&r, &sid, CommandKind::CloseDone).await.is_empty());
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a45_back_000001", "kind": "session.hand_back",
                   "params": {"session": sid}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");

    // Handed back: one close.done, filed by herdd, run at its level.
    r.until("close.done done", T, || async {
        of_kind(&r, &sid, CommandKind::CloseDone)
            .await
            .iter()
            .any(|c| c.status.as_str() == "done")
    })
    .await;
    let close = of_kind(&r, &sid, CommandKind::CloseDone).await.remove(0);
    assert_eq!(
        (close.actor_kind.as_str(), close.level.as_deref()),
        ("herdd", Some("auto")),
        "{close:?}"
    );
    assert_eq!(r.session(&sid).await.state.as_str(), "exited");

    // After the close, the worktree goes: its branch is in the merged pull request, though no
    // remote has it any more.
    r.until("worktree.remove done", T, || async {
        of_kind(&r, &sid, CommandKind::WorktreeRemove)
            .await
            .iter()
            .any(|c| c.status.as_str() == "done")
    })
    .await;
    let remove = of_kind(&r, &sid, CommandKind::WorktreeRemove)
        .await
        .remove(0);
    assert_eq!(remove.actor_kind.as_str(), "herdd");
    assert!(remove.created_at >= close.created_at);
    assert_eq!(
        remove
            .result
            .as_ref()
            .map(|v| v.to_value()["removed"].clone()),
        Some(json!(true)),
        "{remove:?}"
    );
    assert!(!Path::new(&path).exists());
    assert_eq!(wt.removed.lock().unwrap().clone(), vec![path.clone()]);

    // Once each: more passes file nothing more.
    passes(&r).await;
    assert_eq!(of_kind(&r, &sid, CommandKind::CloseDone).await.len(), 1);
    assert_eq!(
        of_kind(&r, &sid, CommandKind::WorktreeRemove).await.len(),
        1
    );
    assert_eq!(wt.removed.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a45_a_dirty_worktree_stays_with_one_notice() {
    let hub = GitHubTwin::start("example-user");
    let (mut r, wt) = rig(&hub).await;
    let (sid, path) = worker(&mut r).await;
    std::fs::write(Path::new(&path).join("notes.txt"), "not committed").unwrap();
    merge(&r, &hub).await;

    r.until("close.done done", T, || async {
        of_kind(&r, &sid, CommandKind::CloseDone)
            .await
            .iter()
            .any(|c| c.status.as_str() == "done")
    })
    .await;
    // The removal is refused for the unsaved file, and stored, so herd asks once.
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
        ("refused", Some("dirty")),
        "{kept:?}"
    );
    r.until("the notice", T, || async {
        !notices(&r, "cleanup").await.is_empty()
    })
    .await;
    passes(&r).await;
    let n = notices(&r, "cleanup").await;
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(
        n[0].contains(&path) && n[0].contains("changes that aren't committed"),
        "{n:?}"
    );
    assert_eq!(
        of_kind(&r, &sid, CommandKind::WorktreeRemove).await.len(),
        1
    );
    assert!(Path::new(&path).join("notes.txt").exists());
    assert!(wt.removed.lock().unwrap().is_empty());
}
