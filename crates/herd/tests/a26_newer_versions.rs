//! A newer harness version in the whole story (harness.md section 5, profile.md sections 4
//! and 7): Claude Code updated itself past the tested version, so herd refuses to start it
//! (`no_composer`). An agent's write of `newer = "patch"` in the override waits for the owner;
//! once the owner approves it, herd starts the worker and types its first prompt on the tested
//! version's checks, with one notice. Deleting the file applies at once, with no approval.

mod common;

use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);
const OVERRIDE: &str = "harness/claude.override.toml";

/// `herd spawn demo/<key>` from a shell, as JSON.
async fn spawn(r: &Rig, key: &str) -> (i32, Value) {
    let out = r
        .herd(None, None, &["--json", "spawn", &format!("demo/{key}")])
        .await;
    (out.code, json_of(&out))
}

async fn pending(r: &mut Rig) -> Vec<String> {
    let show = r.rpc("policy.show", json!({})).await;
    show["result"]["pending"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|p| p["file"].as_str().map(str::to_string))
        .collect()
}

async fn version_notices(r: &Rig) -> Vec<String> {
    r.events()
        .await
        .iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == "harness_version")
        .map(|p| p["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a26_the_owner_lets_a_newer_claude_run_on_the_tested_checks_and_takes_it_back() {
    let mut r = Rig::ready().await;
    r.versions.set("claude", "2.1.353");
    assert_eq!(
        r.herd(None, None, &["register", "demo", "--create"])
            .await
            .code,
        0
    );
    for key in ["3b", "3c"] {
        let out = r
            .herd(
                None,
                None,
                &["item", "add", "demo", key, "--title", "x", "--kind", "task"],
            )
            .await;
        assert_eq!(out.code, 0, "{out:?}");
    }

    // 2.1.353 is not the tested 2.1.351: refused at submit.
    let (code, v) = spawn(&r, "3b").await;
    assert_eq!(
        (code, &v["command"]["reason"]),
        (3, &json!("no_composer")),
        "{v}"
    );

    // Anyone running as the owner can write the profile: the setting waits for the owner.
    let file = r.home.home.profile_dir().join(OVERRIDE);
    std::fs::write(&file, "[probe]\nnewer = \"patch\"\n").unwrap();
    let deadline = Instant::now() + T;
    while !pending(&mut r).await.contains(&OVERRIDE.to_string()) {
        assert!(Instant::now() < deadline, "the override never waited");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (code, v) = spawn(&r, "3b").await;
    assert_eq!(
        (code, &v["command"]["reason"]),
        (3, &json!("no_composer")),
        "{v}"
    );
    assert!(r.requests("agent.start").is_empty());

    // The owner approves: the worker starts on 2.1.353, its first prompt typed after the
    // 2.1.351 checks passed on its screen, and one notice says so.
    r.ack_all().await;
    let (code, v) = spawn(&r, "3b").await;
    assert_eq!(code, 8, "suggested: {v}");
    let id = v["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;
    let c = r.wait_status(&id, &["done", "failed", "unknown"], T).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let sid = c.session_id.clone().unwrap();
    assert_eq!(
        r.session(&sid).await.harness_version.as_deref(),
        Some("2.1.353")
    );
    assert_eq!(r.requests("agent.prompt").len(), 1);
    let n = version_notices(&r).await;
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(
        n[0].contains("2.1.353") && n[0].contains("2.1.351"),
        "{}",
        n[0]
    );

    // Deleting the file takes the setting out at once: no approval, and the next start is
    // refused again.
    std::fs::remove_file(&file).unwrap();
    let acked = r.home.home.acked_dir().join(OVERRIDE);
    r.until("the removal applies", T, || async { !acked.exists() })
        .await;
    assert!(pending(&mut r).await.is_empty());
    let (code, v) = spawn(&r, "3c").await;
    assert_eq!(
        (code, &v["command"]["reason"]),
        (3, &json!("no_composer")),
        "{v}"
    );
    assert_eq!(version_notices(&r).await.len(), 1);
    r.shutdown().await;
}
