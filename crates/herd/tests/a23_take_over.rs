//! Take over and hand back (wire.md section 8, "Take over and hand back"): on the fake herdr
//! with herdd in process, the owner holds a worker herd keeps nudging. herd parks what it
//! would type while the session is held and asks no judge about it. On the hand back it types
//! the owner's note first, then looks again at what it parked of its own: what still holds is
//! filed again, and nothing parked runs as it was. The rig sets `[hand_back] parked = "type"`,
//! so what is filed again runs at its level; the other settings are in
//! a63_hand_back_parked.rs. The CLI verbs and the guard modes too.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use herd_protocol::{Ctx, Request, Response};
use herd_store::model::{Command, CommandFilter};
use serde_json::{json, Value};

const STUCK: Duration = Duration::from_millis(1500);
const T: Duration = Duration::from_secs(20);
const NOTE: &str = "I fixed the config by hand. Run the tests again.";

/// A started rig: `nudge.continue` and `session.wake` at `auto`, `[hand_back] parked =
/// "type"`, a worker resting, and its
/// first stretch without progress opening after [`STUCK`]. `judge` names a fake judge to
/// write into `rules.toml`, recording its calls in the returned file.
async fn rig(judge: bool) -> (Rig, String, String, PathBuf) {
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .set("policy.toml", "levels.\"nudge.continue\"", "auto".into())
            .set("policy.toml", "levels.\"session.wake\"", "auto".into())
            .set("policy.toml", "hand_back.parked", "type".into())
    })
    .await;
    let calls = r.scratch.path().join("judge.calls");
    if judge {
        let tool = judge_tool(r.scratch.path(), &calls);
        std::fs::write(
            r.home.home.profile_dir().join("rules.toml"),
            format!(
                "schema = 0\n[judge]\nargv = [\"{}\"]\ntimeout_s = 10\n",
                tool.display()
            ),
        )
        .unwrap();
    }
    r.timings.idle_stuck_override = Some(STUCK);
    r.timings.wake_grace_override = Some(Duration::from_millis(300));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    (r, worker, wpane, calls)
}

/// A fake judge that records each call and says `continue`.
fn judge_tool(dir: &Path, calls: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let p = bin.join("judge.sh");
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\nin=$(cat)\nprintf '%s\\n' \"$in\" >> '{}'\necho '{{\"verdict\":\"continue\",\"reason\":\"keep going\"}}'\n",
            calls.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

fn judge_calls(p: &Path) -> usize {
    std::fs::read_to_string(p)
        .unwrap_or_default()
        .lines()
        .count()
}

/// The texts herd typed into `name`, oldest first.
fn prompts_to(r: &Rig, name: &str) -> Vec<String> {
    r.requests("agent.prompt")
        .into_iter()
        .filter(|q| q.params["target"] == name)
        .map(|q| q.params["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// Every command about `session` of `kind`, oldest first.
async fn of_kind(r: &Rig, session: &str, kind: &str) -> Vec<Command> {
    let s = r.d().store().clone();
    let mut all: Vec<Command> = s
        .read(|v| v.commands(&CommandFilter::default()))
        .await
        .unwrap()
        .into_iter()
        .filter(|c| c.kind == kind && c.session_id.as_deref() == Some(session))
        .collect();
    all.sort_by_key(|c| c.created_at);
    all
}

/// `cmd.submit` by the owner on the web.
async fn owner_submit(r: &mut Rig, id: &str, kind: &str, params: Value) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": kind, "params": params}),
    )
    .await
}

/// `cmd.submit` on herdd's socket with `ctx` (a pane's environment), or as `local`.
async fn socket_submit(r: &Rig, ctx: Option<Ctx>, id: &str, kind: &str, params: Value) -> Value {
    let socket = r.home.home.socket();
    let req = json!({"id": id, "kind": kind, "params": params});
    tokio::task::spawn_blocking(move || {
        let mut req = Request::new("a23", "cmd.submit", req.as_object().unwrap().clone());
        req.ctx = ctx;
        match herd::client::call(&socket, &req, Duration::from_secs(10)).unwrap() {
            Response::Ok { result, .. } => json!({ "result": result }),
            Response::Err { error, .. } => json!({ "error": error }),
        }
    })
    .await
    .unwrap()
}

/// The session as `sessions.list` shows it to the board.
async fn listed(r: &mut Rig, session: &str) -> Value {
    let v = r.rpc("sessions.list", json!({})).await;
    v["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == session)
        .cloned()
        .unwrap_or_else(|| panic!("{session} not listed: {v}"))
}

async fn done(r: &Rig, id: &str) -> Command {
    r.wait_status(id, &["done", "failed", "unknown", "refused", "expired"], T)
        .await
}

/// The hand back's `result.again`, once herd has looked again at what it parked.
async fn again(r: &Rig, id: &str) -> Vec<Value> {
    r.until("herd looks again", T, || async {
        r.command(id)
            .await
            .result
            .is_some_and(|v| v.to_value()["again"].is_array())
    })
    .await;
    r.command(id).await.result.unwrap().to_value()["again"]
        .as_array()
        .unwrap()
        .clone()
}

fn parked(c: &Command) -> bool {
    c.status.as_str() == "refused" && c.reason.as_deref() == Some("held")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a23_the_owner_takes_over_and_hands_back_with_a_note_and_herd_looks_again_at_what_it_parked(
) {
    let (mut r, worker, _, _) = rig(false).await;
    let name = r.session(&worker).await.name.unwrap();

    // herd nudges the resting worker, as it does without a hold.
    r.until("the first nudge typed", T, || async {
        of_kind(&r, &worker, "nudge.continue")
            .await
            .iter()
            .any(|c| c.status.as_str() == "done")
    })
    .await;

    // The owner takes it over from the board.
    let v = owner_submit(
        &mut r,
        "c_a23takeover00000001",
        "session.take_over",
        json!({"session": worker, "reason": "fixing the config by hand"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let typed_before = prompts_to(&r, &name).len();
    let s = listed(&mut r, &worker).await;
    assert_eq!(s["guard"]["mode"], "held", "{s}");
    assert_eq!(s["guard"]["by"]["kind"], "owner", "{s}");
    assert_eq!(s["guard"]["reason"], "fixing the config by hand", "{s}");

    // While it is held, herd's rules fire and are parked: the next stuck stretch's nudge, and
    // a wake for a message the session has not read.
    let v = owner_submit(
        &mut r,
        "c_a23message000000001",
        "message.post",
        json!({"to": worker, "text": "the spec changed"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    r.until("a nudge and a wake parked", T, || async {
        of_kind(&r, &worker, "nudge.continue")
            .await
            .iter()
            .any(parked)
            && of_kind(&r, &worker, "session.wake")
                .await
                .iter()
                .any(parked)
    })
    .await;
    let s = listed(&mut r, &worker).await;
    assert!(s["guard"]["parked"].as_u64().unwrap() >= 2, "{s}");
    assert_eq!(
        prompts_to(&r, &name).len(),
        typed_before,
        "nothing is typed into a held session"
    );
    // The owner's own typing acts are refused too: the owner types in the pane.
    let v = owner_submit(
        &mut r,
        "c_a23ownerreply000001",
        "pane.reply",
        json!({"session": worker, "text": "hello"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "refused", "{v}");
    assert_eq!(v["result"]["command"]["reason"], "held", "{v}");
    let parked_ids: Vec<String> = [
        of_kind(&r, &worker, "nudge.continue").await,
        of_kind(&r, &worker, "session.wake").await,
    ]
    .concat()
    .into_iter()
    .filter(parked)
    .map(|c| c.id)
    .collect();

    // The owner hands it back with a note.
    let v = owner_submit(
        &mut r,
        "c_a23handback00000001",
        "session.hand_back",
        json!({"session": worker, "note": NOTE}),
    )
    .await;
    let c = &v["result"]["command"];
    assert_eq!(c["status"], "done", "{v}");
    assert!(listed(&mut r, &worker).await.get("guard").is_none());
    let back = r.command("c_a23handback00000001").await;
    let result = back.result.as_ref().unwrap().to_value();
    let dropped: Vec<String> = serde_json::from_value(result["dropped"].clone()).unwrap();
    for id in &parked_ids {
        assert!(dropped.contains(id), "{id} not dropped: {result}");
    }
    let reply = result["reply"]
        .as_str()
        .expect("the note's reply")
        .to_string();
    let c = done(&r, &reply).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.kind, "pane.reply");

    // The note first. Then herd looks again at the acts it parked of its own; the owner's
    // reply, refused while held, stays as it ended. The wake still has news to point at, so
    // herd files it again and types it after the note. The stuck stretch the nudge answered
    // ended with the note's turn, so herd withdraws the nudge, whether or not it has seen that
    // turn finish yet: a nudge filed again could be typed before then.
    let looked = again(&r, "c_a23handback00000001").await;
    assert!(
        looked.iter().all(|a| a["parked"] != "c_a23ownerreply000001"
            && parked_ids.contains(&a["parked"].as_str().unwrap().to_string())),
        "{looked:?}"
    );
    let wakes: Vec<&Value> = looked
        .iter()
        .filter(|a| a["kind"] == "session.wake" && a["command"].is_string())
        .collect();
    assert_eq!(wakes.len(), 1, "{looked:?}");
    let c = done(&r, wakes[0]["command"].as_str().unwrap()).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(c.cause.as_deref(), wakes[0]["parked"].as_str(), "{c:?}");
    let nudges: Vec<&Value> = looked
        .iter()
        .filter(|a| a["kind"] == "nudge.continue")
        .collect();
    assert!(!nudges.is_empty(), "{looked:?}");
    for nudge in nudges {
        assert!(nudge.get("command").is_none(), "{nudge}");
        assert_eq!(nudge["withdrawn"], "incident_closed", "{nudge}");
    }
    tokio::time::sleep(Duration::from_millis(800)).await;
    let typed = prompts_to(&r, &name)[typed_before..].to_vec();
    assert_eq!(typed.len(), 2, "{typed:?}");
    assert_eq!(typed[0], NOTE);
    assert!(
        typed[1].starts_with("herd: there is news for you"),
        "{typed:?}"
    );
    // Nothing else is new after the hand back: each command since stands in for a parked one.
    for kind in ["nudge.continue", "session.wake"] {
        for c in of_kind(&r, &worker, kind).await {
            assert!(
                c.created_at < back.created_at
                    || parked(&c)
                    || c.cause.as_ref().is_some_and(|x| parked_ids.contains(x)),
                "nothing new after the hand back: {c:?}"
            );
        }
    }
    let events = r.events().await;
    let taken = events
        .iter()
        .find(|e| e.kind == "session.taken_over")
        .unwrap();
    assert_eq!(taken.session_id.as_deref(), Some(worker.as_str()));
    let handed = events
        .iter()
        .find(|e| e.kind == "session.handed_back")
        .unwrap()
        .payload
        .to_value();
    assert_eq!(handed["mode"], "free", "{handed}");
    assert_eq!(handed["reply"], reply.as_str(), "{handed}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a23_a_held_session_gets_no_judge_call_and_no_nudge() {
    let (mut r, worker, _, calls) = rig(true).await;
    let v = owner_submit(
        &mut r,
        "c_a23takeoverjudge001",
        "session.take_over",
        json!({"session": worker}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    r.until("the nudge parked", T, || async {
        of_kind(&r, &worker, "nudge.continue")
            .await
            .iter()
            .any(parked)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        judge_calls(&calls),
        0,
        "the judge is not asked about a held session"
    );
    let nudges = of_kind(&r, &worker, "nudge.continue").await;
    assert!(nudges.iter().all(parked), "{nudges:?}");
    assert!(r.events().await.iter().all(|e| e.kind != "session.judged"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a23_take_over_parks_waiting_cards_and_only_the_owner_sends_it() {
    // At the example's levels a nudge waits as a card; taking the session over parks it.
    let mut r = Rig::prepared().await;
    r.timings.idle_stuck_override = Some(Duration::from_millis(300));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, wpane, _) = r.worker().await;
    r.until("a nudge card", T, || async {
        of_kind(&r, &worker, "nudge.continue")
            .await
            .iter()
            .any(|c| c.status.as_str() == "suggested")
    })
    .await;

    // A session may not take a session over, nor may it hand one back.
    let ctx = Some(Ctx {
        pane: Some(wpane.clone()),
        session: Some(worker.clone()),
        ..Ctx::default()
    });
    for (id, kind, params) in [
        (
            "c_a23sessiontake00002",
            "session.take_over",
            json!({"session": worker}),
        ),
        (
            "c_a23sessionback00002",
            "session.hand_back",
            json!({"session": worker}),
        ),
        (
            "c_a23sessionguard0002",
            "session.guard",
            json!({"session": worker, "mode": "guarded"}),
        ),
    ] {
        let v = socket_submit(&r, ctx.clone(), id, kind, params).await;
        assert_eq!(v["error"]["code"], "refused", "{kind}: {v}");
        assert_eq!(v["error"]["detail"]["reason"], "not_allowed", "{kind}: {v}");
    }

    // Nothing held is nothing to hand back.
    let v = owner_submit(
        &mut r,
        "c_a23handbackearly001",
        "session.hand_back",
        json!({"session": worker}),
    )
    .await;
    assert_eq!(v["error"]["detail"]["reason"], "state", "{v}");

    let out = r.herd(None, None, &["take-over", &worker]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let cards = of_kind(&r, &worker, "nudge.continue").await;
    assert!(!cards.is_empty());
    for c in &cards {
        assert_eq!(c.status.as_str(), "dismissed", "{c:?}");
        assert_eq!(c.reason.as_deref(), Some("held"), "{c:?}");
    }
    let s = listed(&mut r, &worker).await;
    assert_eq!(s["guard"]["by"]["kind"], "local", "{s}");
    assert!(s["guard"]["parked"].as_u64().unwrap() >= 1, "{s}");
    // Taking it over again changes nothing.
    let out = r.herd(None, None, &["take-over", &worker]).await;
    assert_eq!(out.code, 0, "{out:?}");
    // A held session's guard is set by the hand back.
    let out = r.herd(None, None, &["guard", &worker, "guarded"]).await;
    assert_eq!(out.code, 6, "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a23_a_hand_back_from_a_shell_waits_for_the_owner_and_types_the_note() {
    let mut r = Rig::ready().await;
    let (_, _, worker, _, _) = r.worker().await;
    let name = r.session(&worker).await.name.unwrap();
    let out = r
        .herd(None, None, &["take-over", &worker, "--reason", "pairing"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r
        .herd(
            None,
            None,
            &["--json", "hand-back", &worker, "--note", NOTE],
        )
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["command"]["status"], "suggested", "{v}");
    let id = v["command"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        listed(&mut r, &worker).await["guard"]["mode"],
        "held",
        "still held until the owner approves"
    );
    // A loosening from a shell takes the owner's confirm.
    let v = r.rpc("cmd.approve", json!({"id": id})).await;
    assert_eq!(v["error"]["detail"]["reason"], "confirm", "{v}");
    let v = r
        .rpc("cmd.approve", json!({"id": id, "confirm": true}))
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    assert!(listed(&mut r, &worker).await.get("guard").is_none());
    let back = r.command(&id).await;
    let reply = back.result.unwrap().to_value()["reply"]
        .as_str()
        .unwrap()
        .to_string();
    let c = done(&r, &reply).await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    assert_eq!(prompts_to(&r, &name).last().unwrap(), NOTE);
    // A hand back from a shell is a loosening: the owner is told.
    assert!(r
        .events()
        .await
        .iter()
        .any(|e| { e.kind == "notice.raised" && e.payload.to_value()["kind"] == "loosened" }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a23_a_guarded_session_waits_for_the_owner_before_herd_acts() {
    let (mut r, worker, _, _) = rig(false).await;
    let out = r.herd(None, None, &["guard", &worker, "guarded"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(listed(&mut r, &worker).await["guard"]["mode"], "guarded");
    // nudge.continue is at auto, but a guarded session's nudge waits for the owner's click.
    r.until("a nudge card", T, || async {
        of_kind(&r, &worker, "nudge.continue")
            .await
            .iter()
            .any(|c| c.status.as_str() == "suggested")
    })
    .await;
    let n = of_kind(&r, &worker, "nudge.continue").await;
    let card = n.iter().find(|c| c.status.as_str() == "suggested").unwrap();
    assert_eq!(card.level.as_deref(), Some("click"), "{card:?}");
    // Back to free from a shell waits for the owner.
    let out = r
        .herd(None, None, &["--json", "guard", &worker, "free"])
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    let v = r
        .rpc("cmd.approve", json!({"id": id, "confirm": true}))
        .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    assert!(listed(&mut r, &worker).await.get("guard").is_none());
    let e = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "policy.loosened")
        .map(|e| e.payload.to_value())
        .find(|p| p["what"] == "guard")
        .unwrap();
    assert_eq!(e["mode"], "free", "{e}");
}

/// The `policy.show` of a continue nudge about `item`: its level and the holds the lane layer
/// of its trace lists, as `(id, reason)`.
async fn item_nudge(r: &mut Rig, item: &str) -> (String, Vec<(String, String)>) {
    let s = r
        .rpc(
            "policy.show",
            json!({"kind": "nudge.continue", "item": item}),
        )
        .await;
    let level = s["result"]["level"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let lane = s["result"]["trace"]
        .as_array()
        .and_then(|t| t.iter().find(|l| l["layer"] == "lane"))
        .cloned()
        .unwrap_or(Value::Null);
    let holds = lane["holds"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| {
            let text = |k: &str| h[k].as_str().unwrap_or_default().to_string();
            (text("id"), text("reason"))
        })
        .collect();
    (level, holds)
}

/// Taking a session over forces its item Lit, and the hand back gives the lane back. If the
/// take over left the item to its lane's switch, a dark lane would still run the item's other
/// commands at `auto` while the owner works in the pane; if the hand back lifted every hold,
/// it would undo the owner's own `lit.force` too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a23_a_take_over_forces_the_item_lit_and_the_hand_back_gives_the_lane_back() {
    let mut r = Rig::prepared().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(
        &pfile,
        format!(
            "{text}\n[[lane]]\nname = \"tasks\"\nmatch = {{ kind = \"task\" }}\n\
             dark = {{ \"nudge.continue\" = \"auto\" }}\nmax_hours = 8\n"
        ),
    )
    .unwrap();
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (_, _, worker, _, _) = r.worker().await;
    let name = r.session(&worker).await.name.unwrap();
    // The owner turns the lane of task items dark: the worker's item runs at auto.
    let until = herd_protocol::format_ms(r.clock.advance(0) + 2 * 3_600_000);
    let v = owner_submit(
        &mut r,
        "c_a23darklane00000001",
        "lane.switch",
        json!({"lights": {"tasks": "dark"}, "expires_at": until}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    assert_eq!(item_nudge(&mut r, "demo/3b").await, ("auto".into(), vec![]));

    // Taken over, the item is forced Lit by a hold of the session's own.
    let v = owner_submit(
        &mut r,
        "c_a23takeoverlit00001",
        "session.take_over",
        json!({"session": worker, "reason": "fixing the config by hand"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let mine = (
        format!("takeover:{worker}"),
        format!("{name} is taken over (fixing the config by hand)"),
    );
    assert_eq!(
        item_nudge(&mut r, "demo/3b").await,
        ("suggest".into(), vec![mine.clone()])
    );
    let tightened = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "policy.tightened")
        .map(|e| e.payload.to_value())
        .find(|p| p["what"] == "lit")
        .expect("the hold's policy.tightened");
    assert_eq!(tightened["source"], "takeover", "{tightened}");
    assert_eq!(tightened["by"]["kind"], "owner", "{tightened}");
    // The owner forces it Lit as well.
    let v = owner_submit(
        &mut r,
        "c_a23litforce00000001",
        "lit.force",
        json!({"item": "demo/3b", "reason": "until the config is reviewed"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");

    // The hand back lifts the take over's hold and no other: the owner's force stays.
    let v = owner_submit(
        &mut r,
        "c_a23handbacklit00001",
        "session.hand_back",
        json!({"session": worker}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    let force = (
        "force:owner".to_string(),
        "until the config is reviewed".to_string(),
    );
    assert_eq!(
        item_nudge(&mut r, "demo/3b").await,
        ("suggest".into(), vec![force])
    );
    let loosened = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "policy.loosened")
        .map(|e| e.payload.to_value())
        .find(|p| p["what"] == "lit")
        .expect("the hold's policy.loosened");
    assert_eq!(loosened["holds"][0]["id"], mine.0.as_str(), "{loosened}");
    assert_eq!(loosened["left"], 1, "{loosened}");
    // Once the owner clears that too, the lane's switch reaches the item again.
    let v = owner_submit(
        &mut r,
        "c_a23litclear00000001",
        "lit.clear",
        json!({"item": "demo/3b"}),
    )
    .await;
    assert_eq!(v["result"]["command"]["status"], "done", "{v}");
    assert_eq!(item_nudge(&mut r, "demo/3b").await, ("auto".into(), vec![]));
}
