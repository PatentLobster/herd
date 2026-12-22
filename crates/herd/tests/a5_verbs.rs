//! Story step 5, the contract verbs: `herd done`, `herd item
//! verdict`, `herd item threads`, `herd ask` outside a herd session (the CLI
//! part) and `herd tell` with its alias `herd notify-planner`. Every call goes through the real `herd` binary, from a worker's pane on the
//! fake herdr and from a shell that is no herd session.

mod common;

use common::*;
use herd_protocol::{EventKind, FactSource, ItemState, Role};
use herd_store::model::{EventDraft, NewSession, Origin};
use herdr_client::AgentStatus;
use serde_json::{json, Value};

const NOT_A_SESSION: &str =
    "This pane is not a herd session. Stop and tell the person at this terminal.";

/// The head the forge fact holds once facts arrive: 40 characters, so a 7-character prefix
/// is not the whole head.
const HEAD: &str = "9f2c1ab3e5d7f9a1c3e5d7f9a1c3e5d7f9a1c3e5";

/// A reviewer's evidence table for an item with no note (agents.md, "An independent review").
const EVIDENCE: &[u8] =
    b"| Criterion | Proof | Result |\n| --- | --- | --- |\n| The widget works | `cargo test widget`: ok | pass |\n";

/// A reviewer session for `item` in a pane of its own on the fake herdr. A reviewer's start
/// needs a pull request on a forge, which these tests don't have, so the row is written the
/// way a start leaves it, while the fake's model is held: herdd never sees the pane without
/// its agent.
fn reviewer(r: &Rig, item: &str) -> (String, String) {
    agent(r, Role::Reviewer, "demo-3b-review", "demo", Some(item))
}

/// A managed session of `role` for `plan` (and `item`), written as a start leaves it, in a
/// pane of its own on the fake herdr. A planner becomes the planner of `plan`.
fn agent(r: &Rig, role: Role, name: &str, plan: &str, item: Option<&str>) -> (String, String) {
    let store = r.d().store().clone();
    let item = item.map(str::to_string);
    let (name, plan) = (name.to_string(), plan.to_string());
    r.fake.with_model(|m| {
        let ws = m.add_workspace(&name);
        let pane = m
            .snapshot()
            .panes
            .items
            .iter()
            .find(|p| p.workspace_id == ws)
            .cloned()
            .expect("the review pane");
        let (pane_id, terminal) = (pane.pane_id.clone(), pane.terminal_id.clone());
        let p2 = pane_id.clone();
        let n2 = name.clone();
        let sid = store
            .write(Origin::herdd(), move |tx| {
                let mut s = NewSession::new("claude", Some(role));
                s.name = Some(n2);
                s.plan_id = Some(plan.clone());
                s.item_id = item;
                let s = tx.create_session(s)?;
                tx.bind_session(&s.id, &terminal, &p2, false)?;
                if role == Role::Planner {
                    tx.set_planner(&plan, Some(&s.id))?;
                }
                Ok::<_, herd_store::Error>(s.id)
            })
            .wait()
            .unwrap();
        assert!(m.add_agent(&pane_id, Some(&name), "claude", AgentStatus::Idle));
        (sid, pane_id)
    })
}

/// Stores the forge fact of `example-org/app#12` with this head and thread list.
async fn pr_fact(r: &Rig, head: &'static str, counted: Value) {
    r.d()
        .store()
        .write(Origin::herdd(), move |tx| {
            tx.put_fact(
                FactSource::Forge,
                "pr:example-org/app#12",
                head,
                &json!({"state": "open", "head": head,
                        "threads": {"unresolved": 1, "counted": counted}}),
                EventDraft::new(EventKind::FactChanged),
            )
        })
        .await
        .unwrap();
}

async fn item_row(r: &Rig) -> herd_store::model::Item {
    r.d()
        .store()
        .read(|v| v.item("demo/3b"))
        .await
        .unwrap()
        .unwrap()
}

fn command_id(n: u8) -> String {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    herd_protocol::ids::new_command_id(ms, [n; 10])
}

/// The payload of the newest `session.finished` event.
async fn last_finished(r: &Rig) -> Value {
    r.events()
        .await
        .into_iter()
        .rev()
        .find(|e| e.kind == "session.finished")
        .expect("a session.finished event")
        .payload
        .to_value()
}

/// The newest `item.verdict` event.
async fn last_verdict(r: &Rig) -> herd_store::model::Event {
    r.events()
        .await
        .into_iter()
        .rev()
        .find(|e| e.kind == "item.verdict")
        .expect("an item.verdict event")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a5_done_finishes_the_session_with_its_report_and_spools() {
    let mut r = Rig::ready().await;
    let (_planner, _ppane, worker, wpane, _) = r.worker().await;
    let out = r
        .herd_in(
            Some(&wpane),
            Some(&worker),
            Some(b"## Routine report\nnothing left\n"),
            &["--json", "done", "-m", "all finished", "-"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(json_of(&out)["command"]["kind"], "session.finish");
    let ev = r.events().await;
    let fin = ev
        .iter()
        .rev()
        .find(|e| e.kind == "session.finished")
        .expect("session.finished");
    assert_eq!(fin.session_id.as_deref(), Some(worker.as_str()));
    assert_eq!(fin.actor_kind, "session");
    let p = fin.payload.to_value();
    assert_eq!(p["text"], "all finished", "{p}");
    let report = p["report"].as_i64().expect("a report id");
    let body = r
        .d()
        .store()
        .read(move |v| v.report(report))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(body.body, "## Routine report\nnothing left\n");
    assert_eq!(body.item_id, None, "a session's report has no item");
    assert_eq!(body.session_id.as_deref(), Some(worker.as_str()));
    // Without standard input: the text only.
    let out = r
        .herd(Some(&wpane), Some(&worker), &["done", "-m", "again"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let fin = r
        .events()
        .await
        .into_iter()
        .rev()
        .find(|e| e.kind == "session.finished")
        .unwrap();
    assert!(fin.payload.to_value().get("report").is_none(), "{:?}", fin);
    // Without -m, piped standard input is the report.
    let out = r
        .herd_in(
            Some(&wpane),
            Some(&worker),
            Some(b"just the report\n"),
            &["done"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let p = last_finished(&r).await;
    assert!(p.get("text").is_none(), "{p}");
    assert!(p["report"].is_i64(), "{p}");
    // With -m and no `-`, standard input is never read: `(sleep 4) | herd done -m x`
    // returns at once, with no report.
    let bin = herd_bin();
    let c = herd_testkit::CleanCommand::new(&bin, &r.home.home)
        .path_prepend(bin.parent().unwrap())
        .pane(&wpane)
        .herd_session(&worker)
        .stdin_held_open(std::time::Duration::from_secs(4));
    let out = tokio::task::spawn_blocking(move || c.run(&["done", "-m", "x"]))
        .await
        .unwrap();
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.elapsed < std::time::Duration::from_secs(2),
        "herd done -m waited for standard input: {out:?}"
    );
    let p = last_finished(&r).await;
    assert_eq!(p["text"], "x", "{p}");
    assert!(p.get("report").is_none(), "{p}");
    // Anything else is a usage error.
    let out = r
        .herd(Some(&wpane), Some(&worker), &["done", "report.md"])
        .await;
    assert_eq!(out.code, 2, "{out:?}");
    // A shell is no session: exit 5 from the CLI, nothing finished.
    let before = count(&r, "session.finished").await;
    for (pane, session) in [(None, None), (Some(wpane.as_str()), None)] {
        let out = r.herd(pane, session, &["done", "-m", "x"]).await;
        assert_eq!(out.code, 5, "{out:?}");
        assert!(out.stderr.contains("not a herd session"), "{out:?}");
    }
    assert_eq!(count(&r, "session.finished").await, before);
    // herdd down: a shell still gets exit 5 and nothing is spooled.
    r.shutdown().await;
    let spool_files = |r: &Rig| {
        std::fs::read_dir(r.home.home.spool_dir())
            .map(|d| {
                d.filter_map(Result::ok)
                    .filter(|e| e.path().is_file())
                    .count()
            })
            .unwrap_or(0)
    };
    let out = r.herd(None, None, &["--json", "done", "-m", "x"]).await;
    assert_eq!(out.code, 5, "{out:?}");
    assert!(out.stderr.contains("not a herd session"), "{out:?}");
    assert_eq!(json_of(&out)["error"]["code"], "not_found", "{out:?}");
    assert_eq!(spool_files(&r), 0, "a shell's finish is never spooled");
    // The session's finish is spooled (exit 0), replayed on channel spool at the next start.
    let out = r
        .herd_in(
            Some(&wpane),
            Some(&worker),
            Some(b"offline report\n"),
            &["--json", "done", "-m", "offline", "-"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(json_of(&out)["spooled"], true, "{out:?}");
    assert!(out.stderr.contains("not checked yet"), "{out:?}");
    assert!(
        out.stderr
            .contains("herdd records the finish when it starts"),
        "{out:?}"
    );
    assert!(!out.stderr.contains("herd item show"), "{out:?}");
    assert_eq!(spool_files(&r), 1);
    r.start().await;
    let ev = r.events().await;
    let fin = ev
        .iter()
        .rev()
        .find(|e| e.kind == "session.finished")
        .unwrap();
    assert_eq!(fin.channel, "spool");
    assert_eq!(fin.payload.to_value()["text"], "offline");
    assert!(fin.payload.to_value()["spooled_at"].is_string());
    assert!(fin.payload.to_value()["report"].is_i64());
    let rejected = std::fs::read_dir(r.home.home.spool_rejected_dir())
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(rejected, 0, "nothing was rejected at replay");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a5_item_verdict_follows_who_may_and_counts_only_for_the_head() {
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["item", "set", "demo/3b", "repo=example-org/app", "pr=12"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    // Both inboxes read up to now.
    for (p, s) in [(&ppane, &planner), (&wpane, &worker)] {
        assert_eq!(r.herd(Some(p), Some(s), &["events"]).await.code, 0);
    }

    // The item's own worker gives no verdict: refused, nothing logged.
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &[
                "--json", "item", "verdict", "demo/3b", "merge", "--sha", "9f2c1ab",
            ],
        )
        .await;
    assert_eq!(out.code, 3, "{out:?}");
    assert_eq!(json_of(&out)["command"]["reason"], "not_allowed");
    assert_eq!(count(&r, "item.verdict").await, 0);

    // Nor does any session outside data.md section 4's table: a reviewer started for another
    // item, a worker of another item, the planner of another plan. Each is refused (exit 3)
    // and nothing is logged.
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "item", "add", "demo", "4", "--title", "Another", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r
        .herd(
            None,
            None,
            &["register", "other", "--create", "--title", "Other plan"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let strangers = [
        (
            "reviewer",
            agent(&r, Role::Reviewer, "demo-4-review", "demo", Some("demo/4")),
        ),
        (
            "worker",
            agent(&r, Role::Worker, "demo-4", "demo", Some("demo/4")),
        ),
        (
            "planner",
            agent(&r, Role::Planner, "other-planner", "other", None),
        ),
    ];
    for (role, (sid, pane)) in &strangers {
        let who = r.herd(Some(pane), Some(sid), &["--json", "whoami"]).await;
        assert_eq!(json_of(&who)["role"], *role, "{who:?}");
        let out = r
            .herd(
                Some(pane),
                Some(sid),
                &[
                    "--json", "item", "verdict", "demo/3b", "merge", "--sha", "9f2c1ab",
                ],
            )
            .await;
        assert_eq!(out.code, 3, "{role}: {out:?}");
        assert_eq!(json_of(&out)["command"]["reason"], "not_allowed", "{role}");
        assert_eq!(count(&r, "item.verdict").await, 0, "{role}");
    }

    // The owner on the web, with no facts yet: logged with counted false, the item
    // unchanged, and the news reaches the planner and, for fix, the worker.
    let before = item_row(&r).await;
    let cid = command_id(1);
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": cid, "kind": "item.verdict",
                   "params": {"item": "demo/3b", "verdict": "fix", "sha": "9f2c1ab",
                              "note": "the widget leaks"}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    assert_eq!(
        v["result"]["command"]["result"],
        json!({"counted": false, "head": null})
    );
    let e = last_verdict(&r).await;
    assert_eq!(e.payload.to_value()["counted"], false);
    assert_eq!(e.actor_kind, "owner");
    let after = item_row(&r).await;
    assert_eq!(
        (after.state, after.verdict, after.updated_at),
        (before.state, None, before.updated_at),
        "an uncounted verdict changes nothing"
    );
    let inbox = r
        .herd(Some(&ppane), Some(&planner), &["events", "--jsonl"])
        .await;
    assert!(inbox.stdout.contains("\"item.verdict\""), "{inbox:?}");
    let inbox = r
        .herd(Some(&wpane), Some(&worker), &["events", "--jsonl"])
        .await;
    assert!(inbox.stdout.contains("\"item.verdict\""), "{inbox:?}");

    // The planner, still without facts: done, and stderr says why it does not count.
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "item", "verdict", "demo/3b", "merge", "--sha", "9f2c1ab", "-m", "ok",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stderr.contains("does not count"), "{out:?}");
    assert!(out.stderr.contains("no forge or git data"), "{out:?}");
    assert_eq!(item_row(&r).await.verdict, None);
    // A merge is no news for the worker.
    let inbox = r
        .herd(Some(&wpane), Some(&worker), &["events", "--jsonl"])
        .await;
    assert!(!inbox.stdout.contains("\"item.verdict\""), "{inbox:?}");

    // A shell: owner-confirmed, stored suggested (exit 8); applied when the owner approves.
    let n = count(&r, "item.verdict").await;
    let out = r
        .herd(
            None,
            None,
            &[
                "--json", "item", "verdict", "demo/3b", "merge", "--sha", "9f2c1ab",
            ],
        )
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let local = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    assert_eq!(count(&r, "item.verdict").await, n, "nothing applied yet");
    let a = r.approve(&local).await;
    assert_eq!(a["result"]["command"]["status"], "done", "{a}");
    assert_eq!(
        a["result"]["command"]["result"],
        json!({"counted": false, "head": null}),
        "{a}"
    );
    assert_eq!(count(&r, "item.verdict").await, n + 1);

    // Facts arrive. The worker reaches ready; a reviewer started for the item gives fix for
    // the head: it counts, and the item goes back to draft.
    assert_eq!(HEAD.len(), 40);
    pr_fact(&r, HEAD, json!([])).await;
    let out = r
        .herd(Some(&wpane), Some(&worker), &["milestone", "ready"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(item_row(&r).await.state, ItemState::Ready);
    let (rev, rpane) = reviewer(&r, "demo/3b");
    let out = r
        .herd(Some(&rpane), Some(&rev), &["--json", "whoami"])
        .await;
    assert_eq!(json_of(&out)["role"], "reviewer", "{out:?}");
    // For a commit that is not the head: logged, not counted, stderr names the head.
    let out = r
        .herd(
            Some(&rpane),
            Some(&rev),
            &["item", "verdict", "demo/3b", "fix", "--sha", "0000000"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stderr
            .contains(&format!("head of the item is {HEAD}, not 0000000")),
        "{out:?}"
    );
    assert_eq!(item_row(&r).await.state, ItemState::Ready);
    // Too short (a prefix of 4): logged, not counted, and stderr asks for 7 characters
    // without claiming another commit was reviewed.
    let out = r
        .herd(
            Some(&rpane),
            Some(&rev),
            &[
                "--json", "item", "verdict", "demo/3b", "fix", "--sha", "9f2c",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(json_of(&out)["command"]["result"]["counted"], false);
    assert!(out.stderr.contains("is too short"), "{out:?}");
    assert!(out.stderr.contains("at least 7 characters"), "{out:?}");
    assert!(!out.stderr.contains("head of the item"), "{out:?}");
    assert_eq!(last_verdict(&r).await.payload.to_value()["counted"], false);
    let it = item_row(&r).await;
    assert_eq!((it.state, it.verdict), (ItemState::Ready, None));
    // An uppercase prefix of 10, with its evidence: sent in lower case, counted, the whole
    // head stored.
    let out = r
        .herd_in(
            Some(&rpane),
            Some(&rev),
            Some(EVIDENCE),
            &[
                "--json",
                "item",
                "verdict",
                "demo/3b",
                "merge",
                "--sha",
                "9F2C1AB3E5",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["command"]["params"]["sha"], "9f2c1ab3e5", "{v}");
    assert_eq!(
        v["command"]["result"],
        json!({"counted": true, "head": HEAD})
    );
    assert!(out.stderr.is_empty(), "{out:?}");
    assert_eq!(
        last_verdict(&r).await.payload.to_value()["sha"],
        "9f2c1ab3e5"
    );
    let it = item_row(&r).await;
    assert_eq!(
        (it.state, it.verdict, it.verdict_sha.as_deref()),
        (
            ItemState::Ready,
            Some(herd_protocol::Verdict::Merge),
            Some(HEAD)
        )
    );
    // The whole head in upper case from the web counts too: herdd compares in lower case.
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": command_id(2), "kind": "item.verdict",
                   "params": {"item": "demo/3b", "verdict": "merge",
                              "sha": HEAD.to_ascii_uppercase()}}),
        )
        .await;
    assert_eq!(
        v["result"]["command"]["result"],
        json!({"counted": true, "head": HEAD}),
        "{v}"
    );
    // A retry with the same --id applies the verdict once.
    let n = count(&r, "item.verdict").await;
    let retry = command_id(3);
    for _ in 0..2 {
        let out = r
            .herd_in(
                Some(&rpane),
                Some(&rev),
                Some(EVIDENCE),
                &[
                    "--json", "--id", &retry, "item", "verdict", "demo/3b", "merge", "--sha",
                    "9f2c1ab",
                ],
            )
            .await;
        assert_eq!(out.code, 0, "{out:?}");
        assert_eq!(json_of(&out)["command"]["id"], retry.as_str());
    }
    assert_eq!(count(&r, "item.verdict").await, n + 1, "one verdict per id");
    // A shell's verdict, approved by the owner: the result says counted, as on submit.
    let out = r
        .herd(
            None,
            None,
            &[
                "--json", "item", "verdict", "demo/3b", "merge", "--sha", "9f2c1ab",
            ],
        )
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let local = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    let a = r.approve(&local).await;
    assert_eq!(
        a["result"]["command"]["result"],
        json!({"counted": true, "head": HEAD}),
        "{a}"
    );
    let stored = r.command(&local).await;
    assert_eq!(
        stored.result.map(|j| j.to_value()),
        Some(json!({"counted": true, "head": HEAD}))
    );
    let out = r
        .herd(
            Some(&rpane),
            Some(&rev),
            &[
                "--json", "item", "verdict", "demo/3b", "fix", "--sha", "9f2c1ab", "-m", "x",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stderr.is_empty(),
        "a counted verdict says nothing: {out:?}"
    );
    assert_eq!(json_of(&out)["command"]["result"]["counted"], true);
    let it = item_row(&r).await;
    assert_eq!(
        (
            it.state,
            it.verdict.map(|v| v.as_str()),
            it.verdict_sha.as_deref()
        ),
        (ItemState::Draft, Some("fix"), Some(HEAD))
    );
    let e = last_verdict(&r).await;
    assert_eq!(e.session_id.as_deref(), Some(rev.as_str()));
    assert_eq!(e.payload.to_value()["counted"], true);
    let st = r
        .events()
        .await
        .into_iter()
        .rev()
        .find(|e| e.kind == "item.state")
        .unwrap();
    assert_eq!(
        st.payload.to_value(),
        json!({"from": "ready", "to": "draft", "why": "verdict fix"})
    );
    let inbox = r
        .herd(Some(&wpane), Some(&worker), &["events", "--jsonl"])
        .await;
    assert!(inbox.stdout.contains("\"item.verdict\""), "{inbox:?}");

    // A reviewer has no other rights.
    let out = r
        .herd(
            Some(&rpane),
            Some(&rev),
            &["item", "set", "demo/3b", "ticket=X-1"],
        )
        .await;
    assert_eq!(out.code, 3, "{out:?}");

    // A shell's verdict waits for the owner while the item goes done.
    let out = r
        .herd(
            None,
            None,
            &[
                "--json", "item", "verdict", "demo/3b", "merge", "--sha", "9f2c1ab",
            ],
        )
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let pending = json_of(&out)["command"]["id"].as_str().unwrap().to_string();

    // A done item takes no verdict, from anyone.
    r.d()
        .store()
        .write(Origin::herdd(), |tx| {
            tx.transition_item("demo/3b", ItemState::Done, "test", Default::default())
        })
        .await
        .unwrap();
    let n = count(&r, "item.verdict").await;
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "--json", "item", "verdict", "demo/3b", "merge", "--sha", "9f2c1ab",
            ],
        )
        .await;
    assert_eq!(out.code, 6, "{out:?}");
    assert_eq!(json_of(&out)["error"]["detail"]["reason"], "state");
    assert_eq!(count(&r, "item.verdict").await, n);
    // Not even as a suggestion for the owner: a shell's verdict is refused too.
    let out = r
        .herd(
            None,
            None,
            &[
                "--json", "item", "verdict", "demo/3b", "fix", "--sha", "9f2c1ab",
            ],
        )
        .await;
    assert_eq!(out.code, 6, "{out:?}");
    assert_eq!(json_of(&out)["error"]["detail"]["reason"], "state");
    // Nor when the owner approves the one that was waiting: refused, nothing logged, and
    // the command still waits.
    let a = r.rpc("cmd.approve", json!({"id": pending})).await;
    assert_eq!(a["error"]["code"], "precondition", "{a}");
    assert_eq!(count(&r, "item.verdict").await, n);
    assert_eq!(r.command(&pending).await.status.as_str(), "suggested");
    // Bad arguments never reach herdd.
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["item", "verdict", "demo/3b", "maybe", "--sha", "9f2c1ab"],
        )
        .await;
    assert_eq!(out.code, 2, "{out:?}");
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["item", "verdict", "demo/3b", "merge"],
        )
        .await;
    assert_eq!(out.code, 2, "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a5_item_threads_reads_the_pr_fact_or_says_it_has_no_forge_data() {
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    // No PR recorded, then a PR with no fact: unsupported (exit 7), needs forge.
    for setup in [None, Some(["repo=example-org/app", "pr=12"])] {
        if let Some(kv) = setup {
            let mut args = vec!["item", "set", "demo/3b"];
            args.extend(kv);
            assert_eq!(r.herd(Some(&ppane), Some(&planner), &args).await.code, 0);
        }
        let out = r
            .herd(Some(&wpane), Some(&worker), &["item", "threads", "demo/3b"])
            .await;
        assert_eq!(out.code, 7, "{out:?}");
        assert!(
            out.stderr.contains(
                "herd has not read this item's PR from the forge (no PR recorded, or no forge), \
                 so it cannot say which review threads count. Ask the owner with herd ask."
            ),
            "{out:?}"
        );
        assert!(out.stdout.is_empty(), "{out:?}");
        let out = r
            .herd(
                Some(&wpane),
                Some(&worker),
                &["--json", "item", "threads", "demo/3b"],
            )
            .await;
        assert_eq!(out.code, 7, "{out:?}");
        let v = json_of(&out);
        assert_eq!(v["error"]["code"], "unsupported");
        assert_eq!(v["error"]["detail"]["needs"], "forge");
    }
    // A plain items.get still answers without the fact.
    let out = r
        .herd(Some(&wpane), Some(&worker), &["item", "show", "demo/3b"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    // With the fact: the counted ids, one per line; text elsewhere on the PR is not shown.
    pr_fact(&r, "9f2c1ab", json!(["T_41", "T_42"])).await;
    let out = r
        .herd(Some(&wpane), Some(&worker), &["item", "threads", "demo/3b"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.stdout, "T_41\nT_42\n");
    let out = r
        .herd(None, None, &["--json", "item", "threads", "demo/3b"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        json_of(&out),
        json!({"item": "demo/3b", "threads": ["T_41", "T_42"], "list": []})
    );
    // Bare, as the contracts write it: the caller's item. A shell has none (exit 5).
    let out = r
        .herd(Some(&wpane), Some(&worker), &["item", "threads"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.stdout, "T_41\nT_42\n");
    let out = r.herd(None, None, &["item", "threads"]).await;
    assert_eq!(out.code, 5, "{out:?}");
    let out = r
        .herd(Some(&ppane), Some(&planner), &["item", "threads"])
        .await;
    assert_eq!(out.code, 5, "a planner has no item: {out:?}");
    // None open: empty stdout, and stderr says so.
    pr_fact(&r, "9f2c1ab", json!([])).await;
    let out = r
        .herd(Some(&wpane), Some(&worker), &["item", "threads", "demo/3b"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.stdout, "");
    assert!(out.stderr.contains("no counted review thread"), "{out:?}");
    let out = r.herd(None, None, &["item", "threads", "demo/9"]).await;
    assert_eq!(out.code, 5, "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a5_ask_outside_a_herd_session_says_to_tell_the_person() {
    let mut r = Rig::ready().await;
    let (planner, _ppane, worker, wpane, _) = r.worker().await;
    let first = r.first_pane();
    // A bare shell, a pane herd does not know, and a herd pane with the wrong HERD_SESSION.
    for (pane, session) in [
        (None, None),
        (Some(first.as_str()), None),
        (Some(wpane.as_str()), Some(planner.as_str())),
    ] {
        let out = r
            .herd(pane, session, &["ask", "-m", "which database?"])
            .await;
        assert_eq!(out.code, 5, "{pane:?} {session:?}: {out:?}");
        assert_eq!(out.stderr.trim(), NOT_A_SESSION, "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
    }
    let out = r
        .herd(None, None, &["--json", "ask", "-m", "which database?"])
        .await;
    assert_eq!(out.code, 5, "{out:?}");
    assert_eq!(json_of(&out)["error"]["message"], NOT_A_SESSION);
    // Nothing was reported for anyone.
    assert_ne!(r.session(&worker).await.status.as_str(), "blocked");
    assert_eq!(count(&r, "signal.session.blocked").await, 0);
}

/// The `message.posted` events a session's `herd events` shows.
async fn posted(r: &Rig, pane: &str, session: &str) -> Vec<Value> {
    let out = r
        .herd(Some(pane), Some(session), &["events", "--jsonl"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    out.stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| e["kind"] == "message.posted")
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a5_tell_reaches_a_session_of_the_plan_by_name_and_is_never_typed() {
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    let wname = r.session(&worker).await.name.unwrap();
    let prompts = r.requests("agent.prompt").len();
    // planner.md: `herd tell NAME -m "…"` leaves a message for a worker by its agent name.
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["--json", "tell", &wname, "-m", "rebase first"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["command"]["status"], "done", "{v}");
    let cid = v["command"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        r.command(&cid).await.session_id.as_deref(),
        Some(worker.as_str())
    );
    // By pane and by item (its live worker) too.
    for to in [wpane.as_str(), "demo/3b"] {
        let out = r
            .herd(
                Some(&ppane),
                Some(&planner),
                &["tell", to, "-m", &format!("to {to}")],
            )
            .await;
        assert_eq!(out.code, 0, "{to}: {out:?}");
    }
    let got = posted(&r, &wpane, &worker).await;
    let texts: Vec<&str> = got
        .iter()
        .filter_map(|e| e["payload"]["text"].as_str())
        .collect();
    assert_eq!(
        texts,
        ["rebase first", &format!("to {wpane}"), "to demo/3b"],
        "{got:?}"
    );
    assert!(
        got.iter().all(|e| e["payload"]["from"] == planner.as_str()),
        "{got:?}"
    );
    // The worker tells its plan (the planner), and `herd notify-planner` is the v1 alias;
    // `--wait-ms` is accepted and ignored.
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["tell", "demo", "-m", "3b is up"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &[
                "notify-planner",
                "demo",
                "checks",
                "pass",
                "--wait-ms",
                "500",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let got = posted(&r, &ppane, &planner).await;
    let texts: Vec<&str> = got
        .iter()
        .filter_map(|e| e["payload"]["text"].as_str())
        .collect();
    assert_eq!(texts, ["3b is up", "checks pass"], "{got:?}");
    // Nothing was typed into any pane.
    assert_eq!(r.requests("agent.prompt").len(), prompts);

    // A shell is no herd session: refused (exit 3, not_allowed) for now, and stderr says so.
    let out = r
        .herd(None, None, &["--json", "tell", &wname, "-m", "hi"])
        .await;
    assert_eq!(out.code, 3, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["command"]["status"], "refused", "{v}");
    assert_eq!(v["command"]["reason"], "not_allowed", "{v}");
    assert!(out.stderr.contains("refused"), "{out:?}");
    let out = r.herd(None, None, &["notify-planner", "demo", "hi"]).await;
    assert_eq!(out.code, 3, "{out:?}");
    // Another plan with a planner: the worker of `demo` may not post into it, by plan or by
    // the planner's name.
    let out = r.herd(None, None, &["register", "other", "--create"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let (_other, _opane) = agent(&r, Role::Planner, "other-planner", "other", None);
    for to in ["other", "other-planner"] {
        let out = r
            .herd(Some(&wpane), Some(&worker), &["tell", to, "-m", "hi"])
            .await;
        assert_eq!(out.code, 3, "{to}: {out:?}");
    }
    // A name nobody has is not found; a missing -m is a usage error.
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["tell", "demo-nobody", "-m", "hi"],
        )
        .await;
    assert_eq!(out.code, 5, "{out:?}");
    for args in [
        &["tell", "demo"][..],
        &["tell"],
        &["notify-planner", "demo"],
    ] {
        let out = r.herd(Some(&ppane), Some(&planner), args).await;
        assert_eq!(out.code, 2, "{args:?}: {out:?}");
    }
    // Nothing more reached the worker or the planner.
    assert_eq!(posted(&r, &wpane, &worker).await.len(), 0);
    assert_eq!(r.requests("agent.prompt").len(), prompts);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a5_milestone_ready_on_a_pr_or_direct_item_says_what_it_needs() {
    // The ready gate of a pr item reads the forge: with no PR recorded it says so; with a
    // PR and no forge to read it the facts are stale (`facts_stale`, `detail.needs`). A direct
    // item's gate needs git facts this build does not have (herdd's tests/forge.rs passes the
    // gate on forge facts).
    let mut r = Rig::ready().await;
    let (planner, ppane) = r.planner().await;
    for (key, kind) in [("4p", "pr"), ("4d", "direct")] {
        let out = r
            .herd(
                Some(&ppane),
                Some(&planner),
                &["item", "add", "demo", key, "--title", key, "--kind", kind],
            )
            .await;
        assert_eq!(out.code, 0, "{out:?}");
        let item = format!("demo/{key}");
        let out = r
            .herd(None, None, &["--json", "milestone", "ready", &item])
            .await;
        let v = json_of(&out);
        assert_eq!(v["error"]["code"], "precondition", "{out:?}");
        assert_eq!(v["error"]["detail"]["reason"], "gate", "{v}");
        let failed = v["error"]["detail"]["failed"].as_array().unwrap().clone();
        if kind == "pr" {
            assert!(v["error"]["detail"].get("needs").is_none(), "{v}");
            assert!(
                failed
                    .iter()
                    .any(|f| f.as_str().unwrap().starts_with("pr: none recorded")),
                "{v}"
            );
        } else {
            assert_eq!(v["error"]["detail"]["needs"], "forge", "{v}");
            assert!(
                failed
                    .iter()
                    .any(|f| f.as_str().unwrap().contains("forge and git facts")),
                "{v}"
            );
        }
    }
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["item", "set", "demo/4p", "repo=example-org/app", "pr=12"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r
        .herd(None, None, &["--json", "milestone", "ready", "demo/4p"])
        .await;
    assert_eq!(out.code, 6, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["error"]["detail"]["reason"], "facts_stale", "{v}");
    assert_eq!(v["error"]["detail"]["needs"], "forge", "{v}");
    // A task item without a report names no forge need.
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "item", "add", "demo", "4r", "--title", "r", "--kind", "research",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r
        .herd(None, None, &["--json", "milestone", "ready", "demo/4r"])
        .await;
    let v = json_of(&out);
    if v["error"]["detail"]["reason"] == "gate" {
        assert!(v["error"]["detail"].get("needs").is_none(), "{v}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a5_plan_create_makes_the_plan_then_asks_for_its_planner() {
    // `herd plan PLAN --create` was accepted and did nothing, so the start failed with
    // "no plan". It now makes the plan first, as `herd register PLAN --create` does.
    let mut r = Rig::ready().await;
    let plan = |r: &Rig, id: &'static str| {
        let store = r.d().store().clone();
        async move { store.read(move |v| v.plan(id)).await.unwrap() }
    };
    let out = r.herd(None, None, &["plan", "fresh"]).await;
    assert_ne!(out.code, 0, "{out:?}");
    assert!(plan(&r, "fresh").await.is_none());

    let out = r
        .herd(
            None,
            None,
            &["--json", "plan", "fresh", "--create", "--title", "Fresh"],
        )
        .await;
    assert_eq!(out.code, 8, "the start waits for the owner: {out:?}");
    let row = plan(&r, "fresh").await.expect("the plan is made");
    assert_eq!(row.title, "Fresh");
    assert_eq!(row.planner_session_id, None);
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;

    // Over a plan that exists, --create changes nothing and the start goes on.
    let out = r.herd(None, None, &["plan", "fresh", "--create"]).await;
    assert_eq!(out.code, 8, "{out:?}");
    assert_eq!(plan(&r, "fresh").await.unwrap().title, "Fresh");

    // Inside a herd session it would make that session the planner: refused.
    let (_, _, worker, wpane, _) = r.worker().await;
    let out = r
        .herd(Some(&wpane), Some(&worker), &["plan", "other", "--create"])
        .await;
    assert_eq!(out.code, 2, "{out:?}");
    assert!(plan(&r, "other").await.is_none());
}
