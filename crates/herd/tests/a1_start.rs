//! Story step 1: `herd daemon` starts herdd for a home.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use common::*;
use herd_protocol::CommandKind;
use herdd::{Daemon, StartError};
use serde_json::{json, Value};

fn mode(p: &std::path::Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a1_daemon_starts_says_hello_and_connects() {
    let mut r = Rig::prepared().await;
    r.start().await;
    let home = r.home.home.clone();
    assert_eq!(mode(&home.socket()), 0o600, "socket 0600");
    assert_eq!(mode(&home.run_dir()), 0o700, "run/ 0700");
    let port: u16 = std::fs::read_to_string(home.web_port_file())
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(port, r.d().web_addr().port());
    let events = r.events().await;
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    assert!(kinds.contains(&"herdd.started"));
    let loaded = events
        .iter()
        .find(|e| e.kind == "config.loaded")
        .expect("config.loaded");
    assert!(
        !loaded.payload.to_value()["pending"]
            .as_array()
            .unwrap()
            .is_empty(),
        "pending files listed"
    );
    assert!(
        events
            .iter()
            .any(|e| e.kind == "cmd.decided" && e.payload.to_value()["kind"] == "ack"),
        "an ack suggestion"
    );
    r.ack_all().await;
    r.wait_connected().await;
    let out = r.herd(None, None, &["--json", "version"]).await;
    assert_eq!(out.code, 0);
    let v = json_of(&out);
    assert_eq!(v["daemon"]["api"], 0);
    assert_eq!(v["daemon"]["rev"], 3);
    assert!(
        v["daemon"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("herdr")),
        "{v}"
    );
    assert!(r.kinds().await.contains(&"herdr.connected".to_string()));
    let methods = r.fake.request_methods();
    assert!(methods.contains(&"ping".to_string()));
    assert!(
        methods.contains(&herdr_client::PROBE_METHOD.to_string()),
        "the capability probe"
    );
    assert_eq!(
        r.requests("events.subscribe").len(),
        1,
        "one lifecycle subscription"
    );
    // agent.list at the poll rate (100 ms in tests).
    r.fake.clear_requests();
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let n = r.requests("agent.list").len();
    assert!(
        (6..=14).contains(&n),
        "agent.list {n} times in 1 s at a 100 ms poll"
    );
}

/// Every file under `profile/`, relative.
fn profile_files(dir: &std::path::Path, prefix: &str, out: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if e.path().is_dir() {
            profile_files(&e.path(), &rel, out);
        } else {
            out.push(rel);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a1_unacked_profile_runs_on_compiled_defaults() {
    let mut r = Rig::prepared().await;
    r.start().await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        r.fake.requests().is_empty(),
        "no herdr request before the ack: {:?}",
        r.fake.request_methods()
    );
    let acks: Vec<_> = r
        .d()
        .store()
        .read(|v| v.commands(&Default::default()))
        .await
        .unwrap()
        .into_iter()
        .filter(|c| c.kind == "ack")
        .collect();
    assert_eq!(acks.len(), 1, "exactly one ack");
    assert_eq!(acks[0].status.as_str(), "suggested");
    let mut listed: Vec<String> = acks[0].params.to_value()["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["file"].as_str().unwrap().to_string())
        .collect();
    let mut all = Vec::new();
    profile_files(&r.home.home.profile_dir(), "", &mut all);
    listed.sort();
    all.sort();
    assert_eq!(listed, all, "the first ack lists every profile file");
    let show = r.rpc("policy.show", json!({})).await;
    let levels = &show["result"]["levels"];
    for k in [
        "session.start",
        "session.close",
        "pr_session.start",
        "session.wake",
        "pr.merge",
    ] {
        assert_eq!(levels[k], "click", "unacknowledged default of {k}: {show}");
    }
    assert_eq!(levels["merge"], "off");
    for k in CommandKind::ALL {
        let name = k.as_str();
        if k.class() == herd_protocol::CommandClass::Act
            && ![
                "session.start",
                "session.close",
                "pr_session.start",
                "session.wake",
                "pr.merge",
                "merge",
            ]
            .contains(&name)
            && levels.get(name).is_some()
        {
            assert_eq!(levels[name], "suggest", "{name}");
        }
    }
    assert_eq!(levels["nudge.ci"], "suggest");
    assert!(show["result"]["pending"].as_array().unwrap().len() == all.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a1_second_daemon_on_same_home_is_refused() {
    let mut r = Rig::ready().await;
    let cfg = r.config();
    match Daemon::start(cfg).await {
        Err(StartError::Locked { pid }) => assert_eq!(pid, Some(std::process::id())),
        Err(e) => panic!("wrong error: {e}"),
        Ok(_) => panic!("a second herdd started on the same home"),
    }
    let out = r.herd(None, None, &["--json", "whoami"]).await;
    assert_eq!(out.code, 0, "the first keeps serving: {out:?}");
    let b = r.rpc("board.get", json!({})).await;
    assert!(b.get("result").is_some(), "{b}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a1_second_instance_on_same_herdr_reads_only() {
    let a = Rig::ready().await;
    // Another home on the same fake, with the same lock directory.
    let spare = herdr_client::fake::FakeHerdr::start().await.unwrap();
    let mut b = Rig::prepared_with(spare).await;
    herd_testkit::ProfileBuilder::example()
        .for_tests(a.fake.socket_path(), b.scratch.path())
        .write(&b.home.home)
        .unwrap();
    std::fs::write(
        b.home.home.profile_dir().join("harness/claude.toml"),
        claude_manifest(4000),
    )
    .unwrap();
    b.locks = a.locks.clone();
    b.start().await;
    b.ack_all().await;
    b.wait_connected().await;
    let out = b.herd(None, None, &["--json", "version"]).await;
    let caps = json_of(&out)["daemon"]["capabilities"].clone();
    assert!(
        caps.as_array().unwrap().contains(&json!("herdr.readonly")),
        "{caps}"
    );
    assert!(!caps.as_array().unwrap().contains(&json!("herdr")));
    let events = b.events().await;
    assert!(
        events
            .iter()
            .any(|e| e.kind == "notice.raised" && e.payload.to_value()["kind"] == "herdr"),
        "a notice"
    );
    a.fake.clear_requests();
    assert_eq!(
        b.herd(None, None, &["register", "demo", "--create"])
            .await
            .code,
        0
    );
    assert_eq!(
        b.herd(
            None,
            None,
            &["item", "add", "demo", "3b", "--title", "x", "--kind", "task"]
        )
        .await
        .code,
        0
    );
    let out = b.herd(None, None, &["--json", "spawn", "demo/3b"]).await;
    assert_eq!(out.code, 3, "{out:?}");
    let v: Value = json_of(&out);
    assert_eq!(v["command"]["status"], "refused");
    assert_eq!(v["command"]["reason"], "herdr_readonly");
    tokio::time::sleep(Duration::from_millis(300)).await;
    for m in [
        "tab.create",
        "agent.start",
        "workspace.create",
        "agent.prompt",
    ] {
        assert!(a.requests(m).is_empty(), "the reading instance called {m}");
    }
}

/// The open `ack` commands: (id, [(file, content_hash)]).
async fn open_acks(r: &Rig) -> Vec<(String, Vec<(String, String)>)> {
    r.d()
        .store()
        .read(|v| v.commands(&Default::default()))
        .await
        .unwrap()
        .into_iter()
        .filter(|c| c.kind == "ack" && c.status.as_str() == "suggested")
        .map(|c| {
            let files = c.params.to_value()["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| {
                    (
                        f["file"].as_str().unwrap().to_string(),
                        f["content_hash"].as_str().unwrap().to_string(),
                    )
                })
                .collect();
            (c.id, files)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a1_a_profile_edited_before_the_first_approve_gets_a_fresh_ack() {
    // Seen on the first real install (28 Nov): the profile was edited after herdd filed the
    // first acknowledgement and before the owner approved it, and herdd restarted. The old
    // ack kept listing the old copy of profile.toml, so the board locked Approve for good.
    // Now the stale ack is withdrawn and a fresh one lists every file with its current hash,
    // both while running and after a restart, and approving it connects herdr.
    let mut r = Rig::prepared().await;
    r.start().await;
    let dir = r.home.home.profile_dir();
    let profile = dir.join("profile.toml");
    let hash = |p: &std::path::Path| herd_profile::ack::content_hash(&std::fs::read(p).unwrap());
    let listed = |fs: &[(String, String)], f: &str| -> Option<String> {
        fs.iter().find(|(n, _)| n == f).map(|(_, h)| h.clone())
    };
    r.until("the first ack is filed", Duration::from_secs(5), || async {
        open_acks(&r).await.len() == 1
    })
    .await;
    let (first, files) = open_acks(&r).await.remove(0);
    assert_eq!(listed(&files, "profile.toml"), Some(hash(&profile)));

    // Edit while herdd runs.
    let mut text = std::fs::read_to_string(&profile).unwrap();
    text.push_str("\n# edited before the first approve\n");
    std::fs::write(&profile, &text).unwrap();
    let want = hash(&profile);
    r.until("a fresh first ack", Duration::from_secs(5), || async {
        let open = open_acks(&r).await;
        open.len() == 1
            && open[0].0 != first
            && listed(&open[0].1, "profile.toml") == Some(want.clone())
    })
    .await;
    let (second, files2) = open_acks(&r).await.remove(0);
    assert_eq!(
        files2.len(),
        files.len(),
        "every file is still listed: {files2:?}"
    );
    assert_eq!(r.command(&first).await.status.as_str(), "dismissed");

    // Edit again while herdd is stopped, then restart: the scan at start refreshes it too.
    r.shutdown().await;
    text.push_str("# edited while herdd was stopped\n");
    std::fs::write(&profile, &text).unwrap();
    let want = hash(&profile);
    r.start().await;
    r.until(
        "a fresh ack after the restart",
        Duration::from_secs(5),
        || async {
            let open = open_acks(&r).await;
            open.len() == 1
                && open[0].0 != second
                && listed(&open[0].1, "profile.toml") == Some(want.clone())
        },
    )
    .await;
    let (third, _) = open_acks(&r).await.remove(0);
    let diff = r.rpc("ack.diff", json!({"id": third})).await;
    let rows = diff["result"]["files"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(!rows.is_empty(), "{diff}");
    assert!(
        rows.iter().all(|f| f["matches"] == json!(true)),
        "Approve stays unlocked: {diff}"
    );
    r.approve(&third).await;
    r.wait_connected().await;
    // The three filed acks each raised a "wait for acknowledgement" notice. The open ack is
    // its own needs_you row, so none of those notices is shown, before or after the approve.
    let board = r.rpc("board.get", json!({})).await;
    let rows = board["result"]["sections"]["needs_you"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !rows.iter().any(|row| row["text"]
            .as_str()
            .is_some_and(|t| t.starts_with("profile files wait for acknowledgement"))),
        "{board}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a1_loosening_files_changed_together_wait_for_one_approve() {
    // Loosening edits wait for the owner, and one approve
    // covers the files that wait together, each listed with its own hash. A file changed
    // again after its ack was filed withdraws that ack; a fresh one lists the current copy.
    let mut r = Rig::ready().await;
    let dir = r.home.home.profile_dir();
    let policy = dir.join("policy.toml");
    let worker = dir.join("templates/prompts/worker.md");
    let hash = |p: &std::path::Path| herd_profile::ack::content_hash(&std::fs::read(p).unwrap());
    let acked_worker =
        std::fs::read(r.home.home.acked_dir().join("templates/prompts/worker.md")).unwrap();
    // Two loosening edits made together: a raised level and a changed first prompt.
    let text = std::fs::read_to_string(&policy).unwrap();
    let raised = text.replace("\"nudge.ci\" = \"suggest\"", "\"nudge.ci\" = \"auto\"");
    assert_ne!(raised, text, "{text}");
    std::fs::write(&policy, &raised).unwrap();
    let mut prompt = std::fs::read_to_string(&worker).unwrap();
    prompt.push_str("Start with the tests.\n");
    std::fs::write(&worker, &prompt).unwrap();
    let want = |p: &str, w: &str| {
        vec![
            ("policy.toml".to_string(), p.to_string()),
            ("templates/prompts/worker.md".to_string(), w.to_string()),
        ]
    };
    let first = want(&hash(&policy), &hash(&worker));
    r.until(
        "one ack lists both files",
        Duration::from_secs(5),
        || async {
            let open = open_acks(&r).await;
            open.len() == 1 && open[0].1 == first
        },
    )
    .await;
    let old = open_acks(&r).await[0].0.clone();
    let show = r.rpc("policy.show", json!({})).await;
    let pending = show["result"]["pending"].as_array().unwrap().clone();
    assert_eq!(pending.len(), 2, "{show}");
    assert!(
        pending.iter().all(|p| p["command"] == old.as_str()),
        "{show}"
    );

    // The prompt changes again before the owner approves: the open ack is withdrawn and
    // one fresh ack lists both files with their current hashes.
    prompt.push_str("Then run them.\n");
    std::fs::write(&worker, &prompt).unwrap();
    let second = want(&hash(&policy), &hash(&worker));
    r.until(
        "a fresh ack lists both files",
        Duration::from_secs(5),
        || async {
            let open = open_acks(&r).await;
            open.len() == 1 && open[0].0 != old && open[0].1 == second
        },
    )
    .await;
    let new = open_acks(&r).await[0].0.clone();
    assert_eq!(r.command(&old).await.status.as_str(), "dismissed");
    let refused = r.rpc("cmd.approve", json!({"id": old})).await;
    assert!(
        refused.get("result").is_none(),
        "the withdrawn ack: {refused}"
    );
    let acked = r.home.home.acked_dir();
    assert_eq!(
        std::fs::read(acked.join("templates/prompts/worker.md")).unwrap(),
        acked_worker,
        "nothing the owner did not see is installed"
    );

    // One approve installs both.
    r.approve(&new).await;
    assert_eq!(
        std::fs::read_to_string(acked.join("policy.toml")).unwrap(),
        raised
    );
    assert_eq!(
        std::fs::read_to_string(acked.join("templates/prompts/worker.md")).unwrap(),
        prompt
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(open_acks(&r).await.is_empty(), "no second ack is needed");
    let show = r.rpc("policy.show", json!({})).await;
    assert_eq!(show["result"]["pending"], json!([]), "{show}");
    assert_eq!(show["result"]["levels"]["nudge.ci"], "auto", "{show}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a1_a_profile_file_that_does_not_load_raises_one_notice_per_copy() {
    // A bad edit used to be ignored without a word: the file was never installed and nothing
    // said why. Now each copy that does not load raises one notice naming the file.
    let mut r = Rig::ready().await;
    let policy = r.home.home.profile_dir().join("policy.toml");
    let good = std::fs::read_to_string(&policy).unwrap();
    std::fs::write(&policy, format!("{good}\n[levels\n")).unwrap();
    r.until(
        "the notice of the bad copy",
        Duration::from_secs(5),
        || async { policy_notices(&r).await.len() == 1 },
    )
    .await;
    let text = policy_notices(&r).await.remove(0);
    assert!(
        text.contains("herd keeps using the last copy that loaded"),
        "{text}"
    );
    let board = r.rpc("board.get", json!({})).await;
    assert!(
        board["result"]["sections"]["notices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["text"] == json!(text)),
        "{board}"
    );
    // Later scans of the same copy stay quiet; another bad copy gets its own notice.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(policy_notices(&r).await.len(), 1);
    std::fs::write(&policy, format!("{good}\n[levels\n\n")).unwrap();
    r.until(
        "the notice of the second bad copy",
        Duration::from_secs(5),
        || async { policy_notices(&r).await.len() == 2 },
    )
    .await;
    // The good copy back: no new notice.
    std::fs::write(&policy, &good).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(policy_notices(&r).await.len(), 2);
}

/// The texts of the notices that say policy.toml does not load.
async fn policy_notices(r: &Rig) -> Vec<String> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .filter_map(|e| e.payload.to_value()["text"].as_str().map(str::to_string))
        .filter(|t| t.starts_with("policy.toml has an error"))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a1_herdd_makes_one_verified_nightly_backup_a_day() {
    let mut r = Rig::prepared().await;
    r.timings.backup_first = Duration::from_millis(100);
    r.timings.backup_check = Duration::from_millis(100);
    r.start().await;
    let dir = r.home.home.backups_dir();
    let nightly = || -> Vec<std::path::PathBuf> {
        std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                let n = p.file_name().unwrap().to_string_lossy();
                n.starts_with("herd.db.nightly-") && n.ends_with(".backup")
            })
            .collect()
    };
    r.until("the nightly backup", Duration::from_secs(10), || async {
        nightly().len() == 1
    })
    .await;
    // Later looks the same day leave it as it is.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let copies = nightly();
    assert_eq!(copies.len(), 1, "{copies:?}");
    let report = herd_store::verify_backup(&copies[0]).expect("a sound copy");
    assert!(report.problems.is_empty(), "{report:?}");
}
