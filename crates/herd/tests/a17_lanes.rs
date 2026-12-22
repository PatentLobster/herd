//! Lanes (profile.md section 3, "Lanes"): the owner writes lanes in `policy.toml`, an item is
//! in the first lane that matches it, and the switch of a lane (a grant that names it) raises
//! what its light holds, for that lane's items only. On the fake herdr with herdd in process.

mod common;

use std::time::Duration;

use common::*;
use herd_protocol::{format_ms, EventKind, FactSource};
use herd_store::model::{EventDraft, Origin};
use serde_json::{json, Value};

const MIN: i64 = 60_000;
const HOUR: i64 = 3_600_000;
const T: Duration = Duration::from_secs(15);

/// Two lanes by the kind of item. Both let dark run the continue nudge on its own.
const LANES: &str = r#"
[[lane]]
name = "tasks"
match = { kind = "task" }
dim = { "nudge.continue" = "click" }
dark = { "nudge.continue" = "auto", "session.wake" = "auto" }
max_hours = 8

[[lane]]
name = "research"
match = { kind = "research" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

/// A rig with the example profile and `lanes` appended to its `policy.toml`, not started.
async fn prepared(lanes: &str) -> Rig {
    let r = Rig::prepared().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, format!("{text}\n{lanes}")).unwrap();
    r
}

async fn started(lanes: &str) -> Rig {
    let mut r = prepared(lanes).await;
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    r
}

/// Replaces `from` by `to` in the profile's `policy.toml`.
fn edit_policy(r: &Rig, from: &str, to: &str) {
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    let after = text.replace(from, to);
    assert_ne!(after, text, "nothing to replace: {from}");
    std::fs::write(&pfile, after).unwrap();
}

/// The owner on the web switches a lane.
async fn switch(r: &mut Rig, id: &str, params: Value) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": "grant.create", "params": params}),
    )
    .await
}

async fn of_kind(r: &Rig, kind: &str) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.payload.to_value())
        .collect()
}

/// The planner adds `demo/<key>` of `kind` and spawns it, the owner approves; returns the
/// worker's session id once it rests.
async fn worker_of(r: &mut Rig, planner: &str, pane: &str, key: &str, kind: &str) -> String {
    let out = r
        .herd(
            Some(pane),
            Some(planner),
            &[
                "item",
                "add",
                "demo",
                key,
                "--title",
                "Some work",
                "--kind",
                kind,
            ],
        )
        .await;
    assert_eq!(out.code, 0, "item add: {out:?}");
    let item = format!("demo/{key}");
    let out = r
        .herd(Some(pane), Some(planner), &["--json", "spawn", &item])
        .await;
    assert_eq!(out.code, 8, "spawn exits 8: {out:?}");
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&id).await;
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await;
    assert_eq!(c.status.as_str(), "done", "worker start: {c:?}");
    let sid = c.session_id.clone().unwrap();
    r.until("worker resting", Duration::from_secs(5), || async {
        r.session(&sid).await.status.is_resting()
    })
    .await;
    sid
}

async fn nudges(r: &Rig, session: &str) -> Vec<herd_store::model::Command> {
    let s = session.to_string();
    r.d()
        .store()
        .read(move |v| v.commands(&herd_store::model::CommandFilter::default()))
        .await
        .unwrap()
        .into_iter()
        .filter(|c| c.kind == "nudge.continue" && c.session_id.as_deref() == Some(&s))
        .collect()
}

/// A list of holds (on an item's `lane`, in a lane layer, in a result or in the params of a
/// clear that waits) as `(id, reason)`, in herd's order.
fn brief(holds: &Value) -> Vec<(String, String)> {
    holds
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| {
            let text = |k: &str| h[k].as_str().unwrap_or_default().to_string();
            (text("id"), text("reason"))
        })
        .collect()
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// The holds of an item as `items.get` gives them; null while it is not forced Lit.
async fn holds_of(r: &mut Rig, item: &str) -> Value {
    let got = r.rpc("items.get", json!({ "item": item })).await;
    got["result"]["item"]["lane"]["holds"].clone()
}

/// The level `policy.show` gives a continue nudge about `item`.
async fn nudge_level(r: &mut Rig, item: &str) -> Value {
    let shown = r
        .rpc(
            "policy.show",
            json!({"kind": "nudge.continue", "item": item}),
        )
        .await;
    shown["result"]["level"].clone()
}

/// The owner approves a waiting loosening, with the second confirmation.
async fn approve_clear(r: &mut Rig, id: &Value) -> Value {
    r.rpc("cmd.approve", json!({"id": id, "confirm": true}))
        .await
}

/// How many `policy.loosened` events say a hold was lifted.
async fn lifts(r: &Rig) -> usize {
    of_kind(r, "policy.loosened")
        .await
        .iter()
        .filter(|p| p["what"] == "lit")
        .count()
}

fn lane_layer(trace: &Value) -> Value {
    trace
        .as_array()
        .and_then(|t| t.iter().find(|l| l["layer"] == "lane"))
        .cloned()
        .unwrap_or(Value::Null)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_the_same_nudge_runs_in_the_dark_lane_and_waits_in_the_lit_one() {
    let mut r = prepared(LANES).await;
    r.timings.idle_stuck_override = Some(Duration::from_millis(300));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    // The owner switches the lane of the task items dark, for two hours.
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let g = switch(
        &mut r,
        "c_a17_dark_tasks_001",
        json!({"origin": "lane", "lane": "tasks", "light": "dark", "expires_at": until}),
    )
    .await;
    assert_eq!(g["result"]["command"]["status"], "done", "{g}");
    // Two items in two lanes, each with a worker that stops and stays stopped.
    let (planner, pane) = r.planner().await;
    let task = worker_of(&mut r, &planner, &pane, "3b", "task").await;
    let research = worker_of(&mut r, &planner, &pane, "3c", "research").await;
    // The same nudge, filed by herdd for each: it runs for the item in the dark lane...
    r.until("the dark lane's nudge ran", T, || async {
        nudges(&r, &task)
            .await
            .iter()
            .any(|c| c.status.as_str() == "done")
    })
    .await;
    // ...and waits for the item in the lit one.
    r.until("the lit lane's nudge waits", T, || async {
        !nudges(&r, &research).await.is_empty()
    })
    .await;
    let ran = nudges(&r, &task)
        .await
        .into_iter()
        .find(|c| c.status.as_str() == "done")
        .unwrap();
    assert_eq!(ran.level.as_deref(), Some("auto"), "{ran:?}");
    // The stored trace says why: the lane, its light and the grant.
    assert_eq!(
        lane_layer(&ran.trace.as_ref().map(|t| t.to_value()).unwrap_or_default()),
        json!({"layer": "lane", "lane": "tasks", "light": "dark",
               "grant": "c_a17_dark_tasks_001", "level": "auto"}),
        "{ran:?}"
    );
    // `cmd.get` serves that trace, so the board can say why this command ran: asking how
    // the kind is decided now, with no item, would answer "the command names no item".
    let got = r.rpc("cmd.get", json!({"id": ran.id})).await;
    assert_eq!(
        lane_layer(&got["result"]["command"]["trace"]),
        json!({"layer": "lane", "lane": "tasks", "light": "dark",
               "grant": "c_a17_dark_tasks_001", "level": "auto"}),
        "{got}"
    );
    // A command without a level stores no trace, and its row says nothing of one.
    let got = r
        .rpc("cmd.get", json!({"id": "c_a17_dark_tasks_001"}))
        .await;
    assert!(got["result"]["command"].get("trace").is_none(), "{got}");
    let waits = nudges(&r, &research).await;
    for c in &waits {
        assert_eq!(c.status.as_str(), "suggested", "{c:?}");
        assert_eq!(c.level.as_deref(), Some("suggest"), "{c:?}");
        assert_eq!(
            lane_layer(&c.trace.as_ref().map(|t| t.to_value()).unwrap_or_default()),
            json!({"layer": "lane", "lane": "research", "light": "lit"}),
            "{c:?}"
        );
    }
    // The board's rows say each item's lane and light, and why.
    let items = r.rpc("items.list", json!({"plan": "demo"})).await;
    let lane = |key: &str| {
        items["result"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == format!("demo/{key}"))
            .map(|i| i["lane"].clone())
            .unwrap()
    };
    assert_eq!(lane("3b")["name"], "tasks", "{items}");
    assert_eq!(lane("3b")["light"], "dark");
    assert_eq!(lane("3b")["grant"], "c_a17_dark_tasks_001");
    assert_eq!(lane("3b")["until"], until);
    assert!(
        lane("3b")["why"]
            .as_str()
            .unwrap()
            .contains("lane tasks is dark until"),
        "{items}"
    );
    assert_eq!(lane("3c")["name"], "research");
    assert_eq!(lane("3c")["light"], "lit");
    assert_eq!(lane("3c")["why"], "lane research is Lit: no switch is on");
    // The switch ends at its time: the lane is Lit again.
    r.clock.advance(2 * HOUR + MIN);
    let item = r.rpc("items.get", json!({"item": "demo/3b"})).await;
    assert_eq!(item["result"]["item"]["lane"]["light"], "lit", "{item}");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_a_switch_is_checked_against_its_lane_for_the_owner_too() {
    let mut r = started(LANES).await;
    let now = r.clock.advance(0);
    let until = format_ms(now + 2 * HOUR);
    let lane = |lane: &str, light: &str, kinds: Value, until: &str| {
        json!({"origin": "lane", "lane": lane, "light": light, "kinds": kinds,
               "expires_at": until})
    };
    // A lane policy.toml does not have.
    let bad = switch(
        &mut r,
        "c_a17_bad_0000000001",
        lane("docs", "dark", json!(["nudge.continue"]), &until),
    )
    .await;
    assert_eq!(bad["error"]["detail"]["param"], "lane", "{bad}");
    // A kind outside the lane's table for that light: session.close is in neither table,
    // session.wake only in dark.
    let bad = switch(
        &mut r,
        "c_a17_bad_0000000002",
        lane("tasks", "dark", json!(["session.close"]), &until),
    )
    .await;
    assert_eq!(bad["error"]["detail"]["param"], "kinds", "{bad}");
    let bad = switch(
        &mut r,
        "c_a17_bad_0000000003",
        lane("tasks", "dim", json!(["session.wake"]), &until),
    )
    .await;
    assert_eq!(bad["error"]["detail"]["param"], "kinds", "{bad}");
    // A light that raises nothing in the lane.
    let bad = switch(
        &mut r,
        "c_a17_bad_0000000004",
        json!({"origin": "lane", "lane": "research", "light": "dim", "expires_at": until}),
    )
    .await;
    assert_eq!(bad["error"]["detail"]["param"], "light", "{bad}");
    // An end past the lane's max_hours.
    let long = format_ms(now + 9 * HOUR);
    let bad = switch(
        &mut r,
        "c_a17_bad_0000000005",
        lane("tasks", "dark", json!(["nudge.continue"]), &long),
    )
    .await;
    assert_eq!(bad["error"]["detail"]["param"], "expires_at", "{bad}");
    assert!(
        bad["error"]["message"]
            .as_str()
            .unwrap()
            .contains("8 hours"),
        "{bad}"
    );
    // A lane grant has no plan or repository of its own, and names a light herd knows.
    let bad = switch(
        &mut r,
        "c_a17_bad_0000000006",
        json!({"origin": "lane", "lane": "tasks", "light": "dark", "plan": "demo",
               "expires_at": until}),
    )
    .await;
    assert!(bad.get("error").is_some(), "{bad}");
    let bad = switch(
        &mut r,
        "c_a17_bad_0000000007",
        json!({"origin": "lane", "lane": "tasks", "light": "lit", "expires_at": until}),
    )
    .await;
    assert!(bad.get("error").is_some(), "{bad}");
    // Nothing was stored for any of them.
    assert!(of_kind(&r, "grant.created").await.is_empty());
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(shown["result"]["grants"], json!([]), "{shown}");
    // What the lane allows runs at once for the owner on the web, and is on the log.
    let before = of_kind(&r, "policy.loosened").await.len();
    let ok = switch(
        &mut r,
        "c_a17_dim_tasks_0001",
        lane("tasks", "dim", json!(["nudge.continue"]), &until),
    )
    .await;
    assert_eq!(ok["result"]["command"]["status"], "done", "{ok}");
    assert_eq!(of_kind(&r, "policy.loosened").await.len(), before + 1);
    let made = of_kind(&r, "grant.created").await;
    assert_eq!(made.len(), 1);
    assert_eq!(
        (&made[0]["lane"], &made[0]["light"]),
        (&json!("tasks"), &json!("dim"))
    );
    // policy.show lists the lanes with their light now, and the live switch.
    let shown = r.rpc("policy.show", json!({})).await;
    let grants = shown["result"]["grants"].as_array().unwrap();
    assert_eq!(grants.len(), 1, "{shown}");
    assert_eq!(grants[0]["origin"], "lane");
    assert_eq!(grants[0]["lane"], "tasks");
    assert_eq!(grants[0]["light"], "dim");
    assert_eq!(grants[0]["kinds"], json!(["nudge.continue"]));
    let lanes = shown["result"]["lanes"].as_array().unwrap();
    assert_eq!(lanes.len(), 2, "{shown}");
    assert_eq!(
        lanes[0],
        json!({"name": "tasks", "match": {"kind": "task"},
               "dim": {"nudge.continue": "click"},
               "dark": {"nudge.continue": "auto", "session.wake": "auto"},
               "max_hours": 8, "light": "dim", "grant": "c_a17_dim_tasks_0001",
               "until": until}),
    );
    assert_eq!(lanes[1]["name"], "research");
    assert_eq!(lanes[1]["light"], "lit");
    assert_eq!(lanes[1]["grant"], Value::Null);
    // A switch is not an away window.
    let b = r.rpc("board.get", json!({})).await;
    assert_eq!(b["result"]["away_until"], Value::Null, "{b}");
    // `herd policy show` says the same in words.
    let out = r.herd(None, None, &["policy", "show"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("lane tasks: dim until"), "{out:?}");
    assert!(out.stdout.contains("lane research: lit"), "{out:?}");
    assert!(
        out.stdout
            .contains("switch c_a17_dim_tasks_0001: lane tasks dim, nudge.continue"),
        "{out:?}"
    );
    // Revoked like any grant, by id.
    let rv = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a17_revoke_0000001", "kind": "grant.revoke",
                   "params": {"grant": "c_a17_dim_tasks_0001"}}),
        )
        .await;
    assert_eq!(
        rv["result"]["command"]["result"]["revoked"],
        json!(["c_a17_dim_tasks_0001"]),
        "{rv}"
    );
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(shown["result"]["lanes"][0]["light"], "lit", "{shown}");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_a_tightening_trims_a_live_switch_and_a_loosening_waits() {
    let mut r = started(LANES).await;
    let created = r.clock.advance(0);
    let g = switch(
        &mut r,
        "c_a17_dark_tasks_010",
        json!({"origin": "lane", "lane": "tasks", "light": "dark",
               "expires_at": format_ms(created + 6 * HOUR)}),
    )
    .await;
    assert_eq!(g["result"]["command"]["status"], "done", "{g}");
    let grant = |r: &Rig| {
        let s = r.d().store().clone();
        async move { s.read(|v| v.grant("c_a17_dark_tasks_010")).await.unwrap() }
    };
    // No kinds named: the switch took everything dark raises in the lane.
    assert_eq!(
        grant(&r).await.unwrap().kinds.to_value(),
        json!(["nudge.continue", "session.wake"])
    );
    // The owner takes session.wake out of the dark table and shortens the longest switch: a
    // tightening, installed by the next scan, and the live switch is trimmed to fit.
    edit_policy(
        &r,
        "dark = { \"nudge.continue\" = \"auto\", \"session.wake\" = \"auto\" }\nmax_hours = 8",
        "dark = { \"nudge.continue\" = \"auto\" }\nmax_hours = 2",
    );
    r.until("the switch narrowed", T, || async {
        grant(&r)
            .await
            .is_some_and(|g| g.kinds.to_value() == json!(["nudge.continue"]))
    })
    .await;
    let g = grant(&r).await.unwrap();
    assert!(
        g.expires_at <= created + 2 * HOUR + 2 * MIN,
        "capped to max_hours: {g:?}"
    );
    assert!(of_kind(&r, "policy.tightened")
        .await
        .iter()
        .any(|p| p["detail"] == "c_a17_dark_tasks_010" && p["kinds"] == json!(["nudge.continue"])));
    assert!(
        of_kind(&r, "notice.raised")
            .await
            .iter()
            .any(|p| p["kind"] == "grant"
                && p["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("c_a17_dark_tasks_010 (tasks)"))),
        "a notice names the trimmed switch"
    );
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(
        shown["result"]["pending"],
        json!([]),
        "a tightening does not wait: {shown}"
    );
    assert_eq!(shown["result"]["lanes"][0]["max_hours"], 2, "{shown}");
    // A loosening waits: the owner puts a kind into the dark table. Nothing applies until
    // the owner acknowledges it on the board.
    edit_policy(
        &r,
        "dark = { \"nudge.continue\" = \"auto\" }\nmax_hours = 2",
        "dark = { \"nudge.continue\" = \"auto\", \"session.close\" = \"auto\" }\nmax_hours = 2",
    );
    r.until("the loosening waits for the owner", T, || {
        let o = r.owner.clone().unwrap();
        async move {
            let shown = tokio::task::spawn_blocking(move || o.rpc("policy.show", json!({})))
                .await
                .unwrap();
            shown["result"]["pending"]
                .as_array()
                .is_some_and(|p| p.iter().any(|p| p["file"] == "policy.toml"))
        }
    })
    .await;
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(
        shown["result"]["lanes"][0]["dark"],
        json!({"nudge.continue": "auto"}),
        "the acknowledged table still applies: {shown}"
    );
    // The board's card of the pending change says in a sentence what it lets through.
    let ack = shown["result"]["pending"][0]["command"]
        .as_str()
        .unwrap()
        .to_string();
    let diff = r.rpc("ack.diff", json!({"id": ack})).await;
    let said = diff["result"]["files"][0]["summary"].to_string();
    assert!(
        said.contains("lets dark raise session.close to auto in lane tasks"),
        "{diff}"
    );
    let until = format_ms(r.clock.advance(0) + HOUR);
    let bad = switch(
        &mut r,
        "c_a17_bad_0000000011",
        json!({"origin": "lane", "lane": "tasks", "light": "dark",
               "kinds": ["session.close"], "expires_at": until}),
    )
    .await;
    assert_eq!(bad["error"]["detail"]["param"], "kinds", "{bad}");
    // The owner acknowledges: now the table holds it, and the live switch is as it was (a
    // switch raises the kinds it was made with).
    r.ack_all().await;
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(
        shown["result"]["lanes"][0]["dark"],
        json!({"nudge.continue": "auto", "session.close": "auto"}),
        "{shown}"
    );
    assert_eq!(
        grant(&r).await.unwrap().kinds.to_value(),
        json!(["nudge.continue"])
    );
    // The lanes are removed from the end of the file: a tightening again, and a switch whose
    // lane is gone ends.
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    let cut = text.find("[[lane]]").unwrap();
    std::fs::write(&pfile, &text[..cut]).unwrap();
    r.until("the switch ended", T, || async {
        of_kind(&r, "grant.ended")
            .await
            .iter()
            .any(|p| p["grant"] == "c_a17_dark_tasks_010" && p["why"] == "clamped")
    })
    .await;
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(shown["result"]["grants"], json!([]), "{shown}");
    assert!(
        shown["result"].get("lanes").is_none(),
        "no lane, no key: {shown}"
    );
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_an_item_forced_lit_ignores_its_lanes_switch_until_the_owner_clears_it() {
    let mut r = started(LANES).await;
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let g = switch(
        &mut r,
        "c_a17_dark_tasks_020",
        json!({"origin": "lane", "lane": "tasks", "light": "dark", "expires_at": until}),
    )
    .await;
    assert_eq!(g["result"]["command"]["status"], "done", "{g}");
    let (planner, pane) = r.planner().await;
    for (key, kind) in [("3b", "task"), ("3d", "pr")] {
        let out = r
            .herd(
                Some(&pane),
                Some(&planner),
                &[
                    "item",
                    "add",
                    "demo",
                    key,
                    "--title",
                    "Some work",
                    "--kind",
                    kind,
                ],
            )
            .await;
        assert_eq!(out.code, 0, "item add: {out:?}");
    }
    // policy.show for a kind and an item is decide() for a command about that item.
    let show = |r: &mut Rig, item: &'static str| {
        let o = r.owner.clone().unwrap();
        async move {
            tokio::task::spawn_blocking(move || {
                o.rpc(
                    "policy.show",
                    json!({"kind": "nudge.continue", "item": item}),
                )
            })
            .await
            .unwrap()
        }
    };
    let s = show(&mut r, "demo/3b").await;
    assert_eq!(s["result"]["level"], "auto", "{s}");
    assert_eq!(
        lane_layer(&s["result"]["trace"]),
        json!({"layer": "lane", "lane": "tasks", "light": "dark",
               "grant": "c_a17_dark_tasks_020", "level": "auto"})
    );
    // An item in no lane is always Lit, whatever is switched.
    let s = show(&mut r, "demo/3d").await;
    assert_eq!(s["result"]["level"], "suggest", "{s}");
    assert_eq!(
        lane_layer(&s["result"]["trace"])["why"],
        "the item is in no lane"
    );
    let item = r.rpc("items.get", json!({"item": "demo/3d"})).await;
    assert_eq!(
        item["result"]["item"]["lane"],
        json!({"name": null, "light": "lit", "why": "in no lane, so always Lit"}),
        "{item}"
    );
    // The CLI says it in a line.
    let out = r
        .herd(
            None,
            None,
            &["policy", "show", "nudge.continue", "--item", "demo/3b"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("nudge.continue: auto"), "{out:?}");
    assert!(
        out.stdout
            .contains("lane tasks: dark, grant c_a17_dark_tasks_020, raises it to auto"),
        "{out:?}"
    );
    // Any session may force an item Lit: a tightening, it applies at once. The hold says
    // what made it, why, who and when.
    let out = r
        .herd(
            Some(&pane),
            Some(&planner),
            &[
                "--json",
                "item",
                "lit",
                "demo/3b",
                "--reason",
                "the worker asked a question",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let result = json_of(&out)["command"]["result"].clone();
    assert_eq!(result["forced"], true, "{out:?}");
    let hold = result["hold"].clone();
    let mine = format!("force:session:{planner}");
    assert_eq!(
        hold,
        json!({"id": mine, "source": "force", "reason": "the worker asked a question",
               "by": {"kind": "session", "id": planner}, "at": hold["at"]}),
        "{out:?}"
    );
    assert!(
        herd_protocol::parse_ms(hold["at"].as_str().unwrap_or_default()).is_ok(),
        "{hold}"
    );
    let s = show(&mut r, "demo/3b").await;
    assert_eq!(s["result"]["level"], "suggest", "{s}");
    assert_eq!(
        lane_layer(&s["result"]["trace"]),
        json!({"layer": "lane", "lane": "tasks", "light": "lit", "holds": [hold]})
    );
    let item = r.rpc("items.get", json!({"item": "demo/3b"})).await;
    assert_eq!(
        item["result"]["item"]["lane"],
        json!({"name": "tasks", "light": "lit", "holds": [hold],
               "why": "forced Lit: the worker asked a question"}),
        "{item}"
    );
    // The CLI lists the holds: with the item, on their own, and in the decision.
    let line = format!(
        "hold {mine}: the worker asked a question (lit.force by session {planner}, {})",
        hold["at"].as_str().unwrap()
    );
    let out = r.herd(None, None, &["item", "show", "demo/3b"]).await;
    assert!(
        out.stdout
            .contains("light: lit (forced Lit: the worker asked a question)"),
        "{out:?}"
    );
    assert!(out.stdout.contains(&line), "{out:?}");
    let out = r.herd(None, None, &["item", "lit", "demo/3b"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        out.stdout.trim(),
        format!("demo/3b: forced Lit by 1 hold\n{line}"),
        "{out:?}"
    );
    let out = r
        .herd(None, None, &["--json", "item", "lit", "demo/3b"])
        .await;
    assert_eq!(
        json_of(&out),
        json!({"item": "demo/3b", "holds": [hold]}),
        "{out:?}"
    );
    let out = r.herd(None, None, &["item", "lit", "demo/3d"]).await;
    assert_eq!(out.stdout.trim(), "demo/3d: not forced Lit", "{out:?}");
    let out = r
        .herd(
            None,
            None,
            &["policy", "show", "nudge.continue", "--item", "demo/3b"],
        )
        .await;
    assert!(
        out.stdout.contains(&format!(
            "  lane tasks: lit, forced Lit by 1 hold\n    {line}\n"
        )),
        "{out:?}"
    );
    assert!(of_kind(&r, "policy.tightened").await.iter().any(|p| {
        p["what"] == "lit"
            && p["detail"] == "demo/3b"
            && p["hold"] == json!(mine)
            && p["source"] == "force"
            && p["by"] == json!({"kind": "session", "id": planner})
    }));
    // Clearing it is a loosening: from a session it waits for the owner on the board, and
    // the waiting command names the hold it would lift, in full.
    let out = r
        .herd(
            Some(&pane),
            Some(&planner),
            &["--json", "item", "lit", "demo/3b", "--clear"],
        )
        .await;
    assert_eq!(out.code, 8, "a clear waits for the owner: {out:?}");
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    assert_eq!(json_of(&out)["command"]["status"], "suggested");
    assert_eq!(
        json_of(&out)["command"]["params"],
        json!({"item": "demo/3b", "holds": [hold]}),
        "{out:?}"
    );
    let s = show(&mut r, "demo/3b").await;
    assert_eq!(s["result"]["level"], "suggest", "still forced: {s}");
    let ok = r
        .rpc("cmd.approve", json!({"id": id, "confirm": true}))
        .await;
    assert_eq!(
        ok["result"]["command"]["result"],
        json!({"cleared": [hold], "holds": []}),
        "{ok}"
    );
    let s = show(&mut r, "demo/3b").await;
    assert_eq!(s["result"]["level"], "auto", "{s}");
    assert!(of_kind(&r, "policy.loosened").await.iter().any(|p| {
        p["what"] == "lit"
            && p["detail"] == "demo/3b"
            && p["holds"] == json!([hold])
            && p["left"] == 0
    }));
    // I4: a loosening another caller filed raises a notice once it is approved.
    assert!(
        of_kind(&r, "notice.raised")
            .await
            .iter()
            .any(|p| p["kind"] == "loosened"
                && p["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("demo/3b is no longer forced Lit"))),
        "the approved clear raises its notice"
    );
    // The owner on the web forces and clears at once.
    let f = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a17_force_00000001", "kind": "lit.force",
                   "params": {"item": "demo/3b", "reason": "hands off"}}),
        )
        .await;
    assert_eq!(f["result"]["command"]["status"], "done", "{f}");
    let owners = f["result"]["command"]["result"]["hold"].clone();
    assert_eq!(
        (&owners["id"], &owners["by"]),
        (&json!("force:owner"), &json!({"kind": "owner", "id": ""})),
        "{f}"
    );
    // A session asks to clear it; before the owner answers, the owner clears it directly.
    let out = r
        .herd(
            Some(&pane),
            Some(&planner),
            &["--json", "item", "lit", "demo/3b", "--clear"],
        )
        .await;
    assert_eq!(out.code, 8, "a clear waits for the owner: {out:?}");
    let late = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    let c = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a17_clear_00000001", "kind": "lit.clear",
                   "params": {"item": "demo/3b"}}),
        )
        .await;
    assert_eq!(c["result"]["command"]["status"], "done", "{c}");
    assert_eq!(
        c["result"]["command"]["result"],
        json!({"cleared": [owners], "holds": []}),
        "{c}"
    );
    let item = r.rpc("items.get", json!({"item": "demo/3b"})).await;
    assert_eq!(item["result"]["item"]["lane"]["light"], "dark", "{item}");
    // The hold the session's clear names is gone: approving it lifts nothing and says so,
    // and no event and no notice say it did.
    let said = |ev: Vec<herd_store::model::Event>| {
        let count = |kind: &str, what: &str| {
            ev.iter()
                .filter(|e| e.kind == kind)
                .map(|e| e.payload.to_value())
                .filter(|p| p["what"] == what || p["kind"] == what)
                .count()
        };
        (
            count("policy.loosened", "lit"),
            count("notice.raised", "loosened"),
        )
    };
    let before = said(r.events().await);
    let no = r
        .rpc("cmd.approve", json!({"id": late, "confirm": true}))
        .await;
    assert_eq!(no["error"]["code"], "precondition", "{no}");
    assert_eq!(no["error"]["detail"]["reason"], "changed", "{no}");
    assert_eq!(
        said(r.events().await),
        before,
        "nothing was cleared, nothing is said"
    );
    assert_eq!(r.command(&late).await.status.as_str(), "suggested");
    // The owner's own clear of an item that is not forced Lit clears nothing.
    let c = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a17_clear_00000002", "kind": "lit.clear",
                   "params": {"item": "demo/3b"}}),
        )
        .await;
    assert_eq!(
        c["result"]["command"]["result"],
        json!({"cleared": [], "holds": []}),
        "{c}"
    );
    assert_eq!(said(r.events().await), before);
    // A clear for an item that is not forced Lit has nothing to ask the owner for.
    let out = r
        .herd(
            Some(&pane),
            Some(&planner),
            &["--json", "item", "lit", "demo/3b", "--clear"],
        )
        .await;
    assert_eq!(out.code, 6, "nothing to clear: {out:?}");
    assert!(
        out.stderr.contains("demo/3b is not forced Lit"),
        "nothing to clear: {out:?}"
    );
    // A clear names holds, or none for all: an empty list and a reason are bad arguments.
    for params in [
        json!({"item": "demo/3b", "holds": []}),
        json!({"item": "demo/3b", "reason": "hands off"}),
    ] {
        let bad = r
            .rpc(
                "cmd.submit",
                json!({"id": "c_a17_clear_00000003", "kind": "lit.clear", "params": params}),
            )
            .await;
        assert_eq!(bad["error"]["code"], "bad_request", "{bad}");
    }
    // An item herd does not know.
    let bad = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a17_force_00000002", "kind": "lit.force",
                   "params": {"item": "demo/none", "reason": "x"}}),
        )
        .await;
    assert_eq!(bad["error"]["code"], "not_found", "{bad}");
    // policy.show for a mistyped item says so; it does not answer as if no item was named.
    let bad = r
        .rpc(
            "policy.show",
            json!({"kind": "nudge.continue", "item": "demo/none"}),
        )
        .await;
    assert_eq!(bad["error"]["code"], "not_found", "{bad}");
    assert_eq!(bad["error"]["detail"]["item"], "demo/none", "{bad}");
    let out = r
        .herd(
            None,
            None,
            &["policy", "show", "nudge.continue", "--item", "demo/none"],
        )
        .await;
    assert_eq!(out.code, 5, "{out:?}");
    assert!(out.stderr.contains("no item demo/none"), "{out:?}");
    // An item without a kind asks nothing; herd says so and does not drop the item silently.
    let out = r
        .herd(None, None, &["policy", "show", "--item", "demo/3b"])
        .await;
    assert_eq!(out.code, 2, "{out:?}");
    assert!(out.stderr.contains("usage: herd policy show"), "{out:?}");
    r.shutdown().await;
}

/// The planner forces `demo/3b` Lit for `reason`.
async fn force_3b(r: &Rig, planner: &str, pane: &str, reason: &str) {
    let out = r
        .herd(
            Some(pane),
            Some(planner),
            &["item", "lit", "demo/3b", "--reason", reason],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
}

/// A session forces `demo/3b` Lit for `reason`; returns the result of its `lit.force`.
async fn force_as(r: &Rig, session: &str, pane: &str, reason: &str) -> Value {
    let out = r
        .herd(
            Some(pane),
            Some(session),
            &["--json", "item", "lit", "demo/3b", "--reason", reason],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    json_of(&out)["command"]["result"].clone()
}

/// The planner asks to clear `demo/3b`; returns the command, which waits for the owner.
async fn ask_clear_3b(r: &Rig, planner: &str, pane: &str) -> Value {
    let out = r
        .herd(
            Some(pane),
            Some(planner),
            &["--json", "item", "lit", "demo/3b", "--clear"],
        )
        .await;
    assert_eq!(out.code, 8, "a clear waits for the owner: {out:?}");
    json_of(&out)["command"].clone()
}

/// The planner asks to clear only the holds `ids` of `demo/3b`; returns the waiting command.
async fn ask_clear_of_3b(r: &Rig, planner: &str, pane: &str, ids: &[&str]) -> Value {
    let mut args = vec!["--json", "item", "lit", "demo/3b", "--clear"];
    for id in ids {
        args.extend(["--hold", id]);
    }
    let out = r.herd(Some(pane), Some(planner), &args).await;
    assert_eq!(out.code, 8, "a clear waits for the owner: {out:?}");
    json_of(&out)["command"].clone()
}

/// The owner on the web forces `item` Lit; returns the hold.
async fn owner_force(r: &mut Rig, id: &str, item: &str, reason: &str) -> Value {
    let f = r
        .rpc(
            "cmd.submit",
            json!({"id": id, "kind": "lit.force", "params": {"item": item, "reason": reason}}),
        )
        .await;
    assert_eq!(f["result"]["command"]["status"], "done", "{f}");
    f["result"]["command"]["result"]["hold"].clone()
}

/// The owner on the web clears `holds` of `item` (null: all of them).
async fn owner_clear(r: &mut Rig, id: &str, item: &str, holds: Value) -> Value {
    let mut params = json!({ "item": item });
    if !holds.is_null() {
        params["holds"] = holds;
    }
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": "lit.clear", "params": params}),
    )
    .await
}

/// A rig with lane tasks dark and the task `demo/3b`; returns it with the planner and its
/// pane.
async fn dark_tasks_with_3b(switch_id: &str) -> (Rig, String, String) {
    let mut r = started(LANES).await;
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let g = switch(
        &mut r,
        switch_id,
        json!({"origin": "lane", "lane": "tasks", "light": "dark", "expires_at": until}),
    )
    .await;
    assert_eq!(g["result"]["command"]["status"], "done", "{g}");
    let (planner, pane) = r.planner().await;
    let out = r
        .herd(
            Some(&pane),
            Some(&planner),
            &[
                "item", "add", "demo", "3b", "--title", "Work", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "item add: {out:?}");
    (r, planner, pane)
}

/// A clear approved after a new hold arrived lifts what its card shows, and the new hold
/// stays. A session's clear waits for the owner; if something else holds the item before the
/// owner answers, the approval must not lift that too. If the approval lifted every hold in
/// force, the nudge would be `auto` again here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_a_clear_approved_after_a_new_hold_arrived_leaves_that_hold() {
    let (mut r, planner, pane) = dark_tasks_with_3b("c_a17_dark_tasks_030").await;
    let mine = format!("force:session:{planner}");
    // The waiting clear names the hold it asks to lift, so the card can show it.
    force_3b(&r, &planner, &pane, "waiting for an answer about the title").await;
    let first = ask_clear_3b(&r, &planner, &pane).await;
    assert_eq!(
        brief(&first["params"]["holds"]),
        pairs(&[(&mine, "waiting for an answer about the title")]),
        "{first}"
    );
    // Before the owner answers, the item is held for something else.
    let stop = owner_force(
        &mut r,
        "c_a17_force_00000031",
        "demo/3b",
        "hard stop: touches migrations",
    )
    .await;
    let before = lifts(&r).await;
    let ok = approve_clear(&mut r, &first["id"]).await;
    let result = &ok["result"]["command"]["result"];
    assert_eq!(
        brief(&result["cleared"]),
        pairs(&[(&mine, "waiting for an answer about the title")]),
        "{ok}"
    );
    assert_eq!(result["holds"], json!([stop]), "{ok}");
    assert_eq!(
        nudge_level(&mut r, "demo/3b").await,
        "suggest",
        "the new hold stands"
    );
    assert_eq!(holds_of(&mut r, "demo/3b").await, json!([stop]));
    // One loosening on the log, which says one hold is left, and the notice says so too.
    assert_eq!(lifts(&r).await, before + 1);
    let last = of_kind(&r, "policy.loosened").await.pop().unwrap();
    assert_eq!(
        (brief(&last["holds"]).len(), &last["left"]),
        (1, &json!(1)),
        "{last}"
    );
    assert!(
        of_kind(&r, "notice.raised").await.iter().any(|p| {
            p["kind"] == "loosened"
                && p["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("still forced Lit"))
        }),
        "the notice says the item is still held"
    );
    // A hold that reads differently from what the card shows: the whole clear is refused,
    // the hold that still reads the same included.
    force_3b(&r, &planner, &pane, "waiting for a review").await;
    let second = ask_clear_3b(&r, &planner, &pane).await;
    assert_eq!(
        brief(&second["params"]["holds"]),
        pairs(&[
            ("force:owner", "hard stop: touches migrations"),
            (&mine, "waiting for a review")
        ]),
        "{second}"
    );
    force_3b(&r, &planner, &pane, "something else").await;
    let before = lifts(&r).await;
    let no = approve_clear(&mut r, &second["id"]).await;
    assert_eq!(no["error"]["code"], "precondition", "{no}");
    assert_eq!(no["error"]["detail"]["reason"], "changed", "{no}");
    assert!(
        no["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("something else")),
        "{no}"
    );
    assert_eq!(lifts(&r).await, before);
    assert_eq!(brief(&holds_of(&mut r, "demo/3b").await).len(), 2);
    assert_eq!(
        r.command(second["id"].as_str().unwrap())
            .await
            .status
            .as_str(),
        "suggested"
    );
    // A clear filed now is for what holds the item now, and approving it lifts that.
    let third = ask_clear_3b(&r, &planner, &pane).await;
    let ok = approve_clear(&mut r, &third["id"]).await;
    let result = &ok["result"]["command"]["result"];
    assert_eq!(brief(&result["cleared"]).len(), 2, "{ok}");
    assert_eq!(result["holds"], json!([]), "{ok}");
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "auto");
    assert_eq!(holds_of(&mut r, "demo/3b").await, Value::Null);
    r.shutdown().await;
}

/// The owner clears one of two holds on the board, and the other still holds the item. The
/// board names the hold as its panel shows it, so a hold that changed under the panel is
/// not lifted unread. If a clear for one hold lifted them all, the level would be `auto`
/// after the first click.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_the_owner_clears_one_of_two_holds_and_the_other_stays() {
    let (mut r, planner, pane) = dark_tasks_with_3b("c_a17_dark_tasks_031").await;
    let mine = format!("force:session:{planner}");
    force_3b(&r, &planner, &pane, "the worker asked a question").await;
    let own = owner_force(&mut r, "c_a17_force_00000041", "demo/3b", "hands off").await;
    let shown = holds_of(&mut r, "demo/3b").await;
    assert_eq!(
        brief(&shown),
        pairs(&[
            (&mine, "the worker asked a question"),
            ("force:owner", "hands off")
        ])
    );
    let item = r.rpc("items.get", json!({"item": "demo/3b"})).await;
    assert_eq!(
        item["result"]["item"]["lane"]["why"], "forced Lit: 2 holds",
        "{item}"
    );
    // A name that reads differently from the hold, and one for a hold that is not there.
    for (n, named) in [
        json!([{"id": "force:owner", "reason": "something else"}]),
        json!([{"id": "force:owner", "at": "2020-01-01T00:00:00.000Z"}]),
        json!([{"id": "force:owner", "source": "move"}]),
        json!([{"id": "force:owner", "by": {"kind": "session", "id": planner}}]),
        json!([{"id": "move"}]),
        json!([shown[0], {"id": "move"}]),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("c_a17_clear_0000004{n}");
        let no = owner_clear(&mut r, &id, "demo/3b", named).await;
        assert_eq!(no["error"]["code"], "precondition", "{no}");
        assert_eq!(no["error"]["detail"]["reason"], "changed", "{no}");
    }
    assert_eq!(holds_of(&mut r, "demo/3b").await, shown, "nothing lifted");
    // The hold as the panel shows it: lifted at once, and only that one.
    let c = owner_clear(&mut r, "c_a17_clear_00000048", "demo/3b", json!([own])).await;
    assert_eq!(c["result"]["command"]["status"], "done", "{c}");
    assert_eq!(
        c["result"]["command"]["result"],
        json!({"cleared": [own], "holds": [shown[0]]}),
        "{c}"
    );
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "suggest");
    let item = r.rpc("items.get", json!({"item": "demo/3b"})).await;
    assert_eq!(
        item["result"]["item"]["lane"],
        json!({"name": "tasks", "light": "lit", "holds": [shown[0]],
               "why": "forced Lit: the worker asked a question"}),
        "{item}"
    );
    // The owner's own clear raises no notice (I4), and clearing the rest lets the switch in.
    assert!(
        !of_kind(&r, "notice.raised")
            .await
            .iter()
            .any(|p| p["kind"] == "loosened"),
        "the owner's own clear is no news"
    );
    let c = owner_clear(&mut r, "c_a17_clear_00000049", "demo/3b", Value::Null).await;
    assert_eq!(
        c["result"]["command"]["result"],
        json!({"cleared": [shown[0]], "holds": []}),
        "{c}"
    );
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "auto");
    r.shutdown().await;
}

/// Two sessions and a shell force the same item: each has a hold of its own. A caller's
/// later `lit.force` replaces its own hold only, and a clear for one caller's hold leaves
/// the others. If the holds of `lit.force` shared one place, the last caller's words would
/// replace the others', and one approval would lift what three callers asked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_two_sessions_forcing_one_item_each_hold_it() {
    let mut r = started(LANES).await;
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let g = switch(
        &mut r,
        "c_a17_dark_tasks_032",
        json!({"origin": "lane", "lane": "tasks", "light": "dark", "expires_at": until}),
    )
    .await;
    assert_eq!(g["result"]["command"]["status"], "done", "{g}");
    let (planner, pane) = r.planner().await;
    let worker = worker_of(&mut r, &planner, &pane, "3b", "task").await;
    let worker_pane = r.session(&worker).await.pane_id.unwrap();
    let (mine, theirs) = (
        format!("force:session:{planner}"),
        format!("force:session:{worker}"),
    );
    force_3b(&r, &planner, &pane, "the plan changed").await;
    let forced = force_as(&r, &worker, &worker_pane, "I asked a question").await;
    assert_eq!(forced["forced"], true, "{forced}");
    let shell = local_submit(
        &r,
        json!({"id": "c_a17_force_00000051", "kind": "lit.force",
               "params": {"item": "demo/3b", "reason": "from a shell"}}),
    )
    .await;
    assert_eq!(
        shell["command"]["result"]["hold"]["id"], "force:local",
        "{shell}"
    );
    assert_eq!(
        brief(&holds_of(&mut r, "demo/3b").await),
        pairs(&[
            (&mine, "the plan changed"),
            (&theirs, "I asked a question"),
            ("force:local", "from a shell"),
        ])
    );
    // A `--hold` that lost its id is bad arguments. Read as `--clear` alone it would ask to
    // lift all three.
    for args in [
        &["item", "lit", "demo/3b", "--clear", "--hold"][..],
        &["item", "lit", "demo/3b", "--clear", "--hold="],
        &["item", "lit", "demo/3b", "--hold", "--clear"],
    ] {
        let out = r.herd(Some(&pane), Some(&planner), args).await;
        assert_eq!(out.code, 2, "{args:?}: {out:?}");
    }
    let waiting = r.rpc("cmd.list", json!({"kinds": ["lit.clear"]})).await;
    assert_eq!(waiting["result"]["commands"], json!([]), "{waiting}");
    // The worker forces again: its own hold has new words, the planner's and the shell's
    // are as they were. The same words again change nothing.
    let forced = force_as(&r, &worker, &worker_pane, "still waiting for the answer").await;
    assert_eq!(forced["forced"], true, "{forced}");
    let forced = force_as(&r, &worker, &worker_pane, "still waiting for the answer").await;
    assert_eq!(forced["forced"], false, "{forced}");
    assert_eq!(
        brief(&holds_of(&mut r, "demo/3b").await),
        pairs(&[
            (&mine, "the plan changed"),
            ("force:local", "from a shell"),
            (&theirs, "still waiting for the answer"),
        ])
    );
    // The planner asks to clear its own hold. The card shows that one, and approving it
    // leaves the worker's and the shell's.
    let clear = ask_clear_of_3b(&r, &planner, &pane, &[&mine]).await;
    assert_eq!(
        brief(&clear["params"]["holds"]),
        pairs(&[(&mine, "the plan changed")]),
        "{clear}"
    );
    let ok = approve_clear(&mut r, &clear["id"]).await;
    let result = &ok["result"]["command"]["result"];
    assert_eq!(
        brief(&result["cleared"]),
        pairs(&[(&mine, "the plan changed")]),
        "{ok}"
    );
    assert_eq!(
        brief(&result["holds"]),
        pairs(&[
            ("force:local", "from a shell"),
            (&theirs, "still waiting for the answer"),
        ]),
        "{ok}"
    );
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "suggest");
    // Two named at once are lifted together, and then the switch reaches the item.
    let clear = ask_clear_of_3b(&r, &planner, &pane, &["force:local", &theirs]).await;
    let ok = approve_clear(&mut r, &clear["id"]).await;
    assert_eq!(
        brief(&ok["result"]["command"]["result"]["cleared"]).len(),
        2,
        "{ok}"
    );
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "auto");
    // A hold that is not there is nothing to ask the owner for.
    let out = r
        .herd(
            Some(&pane),
            Some(&planner),
            &["item", "lit", "demo/3b", "--clear", "--hold", "move"],
        )
        .await;
    assert_eq!(out.code, 6, "{out:?}");
    r.shutdown().await;
}

/// One clear names at most 64 holds, and a clear that waits names every hold it would
/// lift. The mistake this catches: a clear of every hold of an item with more holds than
/// that was stored as a card, and approving the card always failed, since its own params
/// named too many. It is refused when it is filed, saying to name the holds; a clear that
/// names some waits and is approved as any other, and the owner's own clear lifts them all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_a_clear_of_more_holds_than_one_clear_names_is_refused_when_filed() {
    let (mut r, planner, pane) = dark_tasks_with_3b("c_a17_dark_tasks_034").await;
    let most = herd_protocol::kinds::CLEAR_HOLDS_MAX;
    // One hold more than a clear names, each from a session of its own.
    r.d()
        .store()
        .write(Origin::herdd(), move |tx| {
            for n in 0..=most {
                let by = herd_store::model::Actor {
                    kind: herd_protocol::ActorKind::Session,
                    id: format!("s_a17many{n:03}"),
                };
                tx.hold_lit(
                    "demo/3b",
                    herd_protocol::HoldSource::Force,
                    &by,
                    "a question",
                )?;
            }
            Ok::<_, herd_store::Error>(())
        })
        .await
        .unwrap();
    let held = holds_of(&mut r, "demo/3b").await;
    assert_eq!(held.as_array().map(Vec::len), Some(most + 1), "{held}");
    let out = r
        .herd(
            Some(&pane),
            Some(&planner),
            &["item", "lit", "demo/3b", "--clear"],
        )
        .await;
    assert_eq!(out.code, 6, "{out:?}");
    assert!(
        out.stderr.contains(&format!(
            "item demo/3b has {} holds and one clear names at most {most}: name the holds \
             to lift",
            most + 1
        )),
        "{out:?}"
    );
    // Nothing waits that no approval could ever run.
    let waiting = r.rpc("cmd.list", json!({"kinds": ["lit.clear"]})).await;
    assert_eq!(waiting["result"]["commands"], json!([]), "{waiting}");
    // Named, a hold is cleared as ever.
    let clear = ask_clear_of_3b(&r, &planner, &pane, &["force:session:s_a17many000"]).await;
    let ok = approve_clear(&mut r, &clear["id"]).await;
    let result = &ok["result"]["command"]["result"];
    assert_eq!(brief(&result["cleared"]).len(), 1, "{ok}");
    assert_eq!(brief(&result["holds"]).len(), most, "{ok}");
    // With no more holds than a clear names, the clear of every hold waits again.
    let clear = ask_clear_3b(&r, &planner, &pane).await;
    assert_eq!(brief(&clear["params"]["holds"]).len(), most, "{clear}");
    let ok = approve_clear(&mut r, &clear["id"]).await;
    assert_eq!(
        brief(&ok["result"]["command"]["result"]["cleared"]).len(),
        most,
        "{ok}"
    );
    assert_eq!(holds_of(&mut r, "demo/3b").await, Value::Null);
    r.shutdown().await;
}

/// An away window keeps working beside a switch: the higher level wins, and the trace says
/// what each of them gave.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_an_away_window_and_a_switch_the_higher_level_wins() {
    let mut r = started(LANES).await;
    let until = format_ms(r.clock.advance(0) + HOUR);
    let away = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a17_away_000000001", "kind": "grant.create",
                   "params": {"origin": "away", "kinds": ["nudge.continue"],
                              "expires_at": until}}),
        )
        .await;
    assert_eq!(away["result"]["command"]["status"], "done", "{away}");
    let g = switch(
        &mut r,
        "c_a17_dim_tasks_0030",
        json!({"origin": "lane", "lane": "tasks", "light": "dim", "expires_at": until}),
    )
    .await;
    assert_eq!(g["result"]["command"]["status"], "done", "{g}");
    let (planner, pane) = r.planner().await;
    let out = r
        .herd(
            Some(&pane),
            Some(&planner),
            &[
                "item",
                "add",
                "demo",
                "3b",
                "--title",
                "Some work",
                "--kind",
                "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "item add: {out:?}");
    // The window gives auto and the dim table click: auto stands, and the lane's line does
    // not claim it.
    let show = ["policy", "show", "nudge.continue", "--item", "demo/3b"];
    let s = r
        .rpc(
            "policy.show",
            json!({"kind": "nudge.continue", "item": "demo/3b"}),
        )
        .await;
    assert_eq!(s["result"]["level"], "auto", "{s}");
    assert_eq!(
        lane_layer(&s["result"]["trace"]),
        json!({"layer": "lane", "lane": "tasks", "light": "dim",
               "grant": "c_a17_dim_tasks_0030", "gives": "click", "level": "auto"})
    );
    let out = r.herd(None, None, &show).await;
    assert!(out.stdout.contains("nudge.continue: auto"), "{out:?}");
    assert!(
        out.stdout.contains(
            "lane tasks: dim, grant c_a17_dim_tasks_0030, gives click (the level was auto already)"
        ),
        "{out:?}"
    );
    // The window ends: the switch is what raises the nudge now, to click.
    let rv = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a17_revoke_0000031", "kind": "grant.revoke",
                   "params": {"origin": "away"}}),
        )
        .await;
    assert_eq!(rv["result"]["command"]["status"], "done", "{rv}");
    let out = r.herd(None, None, &show).await;
    assert!(out.stdout.contains("nudge.continue: click"), "{out:?}");
    assert!(
        out.stdout
            .contains("lane tasks: dim, grant c_a17_dim_tasks_0030, raises it to click"),
        "{out:?}"
    );
    // Ending the window left the switch on. A revoke by origin `lane` ends every switch.
    let rv = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a17_revoke_0000032", "kind": "grant.revoke",
                   "params": {"origin": "lane"}}),
        )
        .await;
    assert_eq!(
        rv["result"]["command"]["result"]["revoked"],
        json!(["c_a17_dim_tasks_0030"]),
        "{rv}"
    );
    let out = r.herd(None, None, &show).await;
    assert!(out.stdout.contains("nudge.continue: suggest"), "{out:?}");
    r.shutdown().await;
}

/// One lane by repository, which dark lets nudge on its own.
const DOCS_LANE: &str = r#"
[[lane]]
name = "docs"
match = { repo = "example-org/docs" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

/// Only the owner turns a light down. An item's lane follows its repository, and a worker
/// may set its own item's repository, so a move into a lane that anyone but the owner makes
/// leaves the item forced Lit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_an_item_moved_into_a_lane_by_anyone_but_the_owner_stays_lit() {
    let mut r = started(DOCS_LANE).await;
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let g = switch(
        &mut r,
        "c_a17_dark_docs_0001",
        json!({"origin": "lane", "lane": "docs", "light": "dark", "expires_at": until}),
    )
    .await;
    assert_eq!(g["result"]["command"]["status"], "done", "{g}");
    let show = |r: &mut Rig, item: &'static str| {
        let o = r.owner.clone().unwrap();
        async move {
            tokio::task::spawn_blocking(move || {
                o.rpc(
                    "policy.show",
                    json!({"kind": "nudge.continue", "item": item}),
                )
            })
            .await
            .unwrap()
        }
    };
    // Two items with no repository, so in no lane; one has a worker.
    let (planner, pane) = r.planner().await;
    let worker = worker_of(&mut r, &planner, &pane, "3b", "task").await;
    let worker_pane = r.session(&worker).await.pane_id.unwrap();
    let out = r
        .herd(
            Some(&pane),
            Some(&planner),
            &["item", "add", "demo", "3c", "--title", "More work"],
        )
        .await;
    assert_eq!(out.code, 0, "item add: {out:?}");
    let s = show(&mut r, "demo/3b").await;
    assert_eq!(s["result"]["level"], "suggest", "{s}");
    assert_eq!(
        lane_layer(&s["result"]["trace"])["why"],
        "the item is in no lane"
    );
    // The worker records its item's repository, which is the dark lane's.
    let loosened = of_kind(&r, "policy.loosened").await.len();
    let out = r
        .herd(
            Some(&worker_pane),
            Some(&worker),
            &["item", "set", "demo/3b", "repo=example-org/docs"],
        )
        .await;
    assert_eq!(out.code, 0, "item set: {out:?}");
    // The item is in the lane now, and Lit: the switch does not reach it.
    let why = "moved into lane docs when its repository changed";
    let s = show(&mut r, "demo/3b").await;
    assert_eq!(s["result"]["level"], "suggest", "{s}");
    // The hold is herd's own (source `move`), made for the worker's change.
    let item = r.rpc("items.get", json!({"item": "demo/3b"})).await;
    let held = item["result"]["item"]["lane"]["holds"].clone();
    assert_eq!(
        held,
        json!([{"id": "move", "source": "move", "reason": why,
                "by": {"kind": "session", "id": worker}, "at": held[0]["at"]}]),
        "{item}"
    );
    assert_eq!(
        item["result"]["item"]["lane"],
        json!({"name": "docs", "light": "lit", "holds": held,
               "why": format!("forced Lit: {why}")}),
        "{item}"
    );
    assert_eq!(
        lane_layer(&s["result"]["trace"]),
        json!({"layer": "lane", "lane": "docs", "light": "lit", "holds": held})
    );
    assert_eq!(item["result"]["item"]["repo"], "example-org/docs", "{item}");
    // Nothing was loosened, and the log says the item was held.
    assert_eq!(of_kind(&r, "policy.loosened").await.len(), loosened);
    assert!(of_kind(&r, "policy.tightened").await.iter().any(|p| {
        p["what"] == "lit"
            && p["detail"] == "demo/3b"
            && p["reason"] == why
            && p["hold"] == "move"
            && p["source"] == "move"
    }));
    let out = r.herd(None, None, &["item", "lit", "demo/3b"]).await;
    assert!(
        out.stdout.contains(&format!(
            "hold move: {why} (herd, for a change by session {worker}, "
        )),
        "{out:?}"
    );
    // The planner's change is held the same way.
    let out = r
        .herd(
            Some(&pane),
            Some(&planner),
            &["item", "set", "demo/3c", "repo=example-org/docs"],
        )
        .await;
    assert_eq!(out.code, 0, "item set: {out:?}");
    let s = show(&mut r, "demo/3c").await;
    assert_eq!(s["result"]["level"], "suggest", "{s}");
    assert_eq!(
        brief(&lane_layer(&s["result"]["trace"])["holds"]),
        pairs(&[("move", why)]),
        "{s}"
    );
    // The owner clears it on the board: a loosening, on the log. Now the switch applies.
    let c = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a17_clear_00000011", "kind": "lit.clear",
                   "params": {"item": "demo/3b"}}),
        )
        .await;
    assert_eq!(
        c["result"]["command"]["result"],
        json!({"cleared": held, "holds": []}),
        "{c}"
    );
    assert_eq!(of_kind(&r, "policy.loosened").await.len(), loosened + 1);
    let s = show(&mut r, "demo/3b").await;
    assert_eq!(s["result"]["level"], "auto", "{s}");
    // A change that keeps the item in its lane holds nothing.
    let out = r
        .herd(
            Some(&worker_pane),
            Some(&worker),
            &["item", "set", "demo/3b", "branch=docs-fix"],
        )
        .await;
    assert_eq!(out.code, 0, "item set: {out:?}");
    let s = show(&mut r, "demo/3b").await;
    assert_eq!(s["result"]["level"], "auto", "{s}");
    // Out of every lane is Lit anyway; back in, by the worker, is held again.
    for repo in ["repo=example-org/site", "repo=example-org/docs"] {
        let out = r
            .herd(
                Some(&worker_pane),
                Some(&worker),
                &["item", "set", "demo/3b", repo],
            )
            .await;
        assert_eq!(out.code, 0, "item set: {out:?}");
    }
    let s = show(&mut r, "demo/3b").await;
    assert_eq!(s["result"]["level"], "suggest", "{s}");
    assert_eq!(
        brief(&lane_layer(&s["result"]["trace"])["holds"]),
        pairs(&[("move", why)]),
        "{s}"
    );
    // The owner's own change on the board moves the item and holds nothing.
    let out = r
        .herd(
            Some(&pane),
            Some(&planner),
            &["item", "add", "demo", "3e", "--title", "Other work"],
        )
        .await;
    assert_eq!(out.code, 0, "item add: {out:?}");
    let set = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a17_set_0000000001", "kind": "item.set",
                   "params": {"item": "demo/3e", "set": {"repo": "example-org/docs"}}}),
        )
        .await;
    assert_eq!(set["result"]["command"]["status"], "done", "{set}");
    let s = show(&mut r, "demo/3e").await;
    assert_eq!(s["result"]["level"], "auto", "{s}");
    assert_eq!(
        lane_layer(&s["result"]["trace"]),
        json!({"layer": "lane", "lane": "docs", "light": "dark",
               "grant": "c_a17_dark_docs_0001", "level": "auto"})
    );
    r.shutdown().await;
}

/// Two lanes by repository; dark lets each nudge on its own.
const REPO_LANES: &str = r#"
[[lane]]
name = "docs"
match = { repo = "example-org/docs" }
dark = { "nudge.continue" = "auto" }
max_hours = 8

[[lane]]
name = "site"
match = { repo = "example-org/site" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

/// A rig with lanes docs and site dark and the item `demo/3b` in neither; returns it with
/// the planner and its pane.
async fn dark_repo_lanes_with_3b(n: u8) -> (Rig, String, String) {
    let mut r = started(REPO_LANES).await;
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    for lane in ["docs", "site"] {
        let g = switch(
            &mut r,
            &format!("c_a17_dark_{lane}_00{n:02}"),
            json!({"origin": "lane", "lane": lane, "light": "dark", "expires_at": until}),
        )
        .await;
        assert_eq!(g["result"]["command"]["status"], "done", "{g}");
    }
    let (planner, pane) = r.planner().await;
    let out = r
        .herd(
            Some(&pane),
            Some(&planner),
            &["item", "add", "demo", "3b", "--title", "More work"],
        )
        .await;
    assert_eq!(out.code, 0, "item add: {out:?}");
    (r, planner, pane)
}

/// The planner moves `demo/3b` to `repo`; returns the reason herd held the item for.
async fn move_3b(r: &Rig, planner: &str, pane: &str, repo: &str) -> Value {
    let set = format!("repo={repo}");
    let out = r
        .herd(
            Some(pane),
            Some(planner),
            &["--json", "item", "set", "demo/3b", &set],
        )
        .await;
    assert_eq!(out.code, 0, "item set: {out:?}");
    json_of(&out)["command"]["result"]["forced_lit"].clone()
}

const INTO_DOCS: &str = "moved into lane docs when its repository changed";

/// Force, file a clear, move, approve. A session can force an item Lit, ask to clear that,
/// and only then move the item into a dark lane. The clear was filed before the move and
/// its card is silent about the lane, so approving it must lift the session's hold and
/// leave the hold of the move. If the move recorded nothing because a hold was there, or
/// the approval lifted every hold in force, the item would be under the switch here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_a_clear_filed_before_a_move_into_a_lane_does_not_lift_the_move() {
    let (mut r, planner, pane) = dark_repo_lanes_with_3b(2).await;
    let mine = format!("force:session:{planner}");
    // An item in no lane, which the planner forces Lit and then asks to clear.
    force_3b(&r, &planner, &pane, "checking the title").await;
    let clear = ask_clear_3b(&r, &planner, &pane).await;
    assert_eq!(
        brief(&clear["params"]["holds"]),
        pairs(&[(&mine, "checking the title")]),
        "{clear}"
    );
    // Then it moves the item into the dark lane: herd holds it for the move, beside the
    // session's own hold.
    assert_eq!(
        move_3b(&r, &planner, &pane, "example-org/docs").await,
        INTO_DOCS
    );
    let both = holds_of(&mut r, "demo/3b").await;
    assert_eq!(
        brief(&both),
        pairs(&[(&mine, "checking the title"), ("move", INTO_DOCS)])
    );
    let item = r.rpc("items.get", json!({"item": "demo/3b"})).await;
    assert_eq!(
        item["result"]["item"]["lane"],
        json!({"name": "docs", "light": "lit", "holds": both, "why": "forced Lit: 2 holds"}),
        "{item}"
    );
    // The owner approves the clear filed before the move: the session's hold goes, the
    // move's stays, and the item is still Lit.
    let ok = approve_clear(&mut r, &clear["id"]).await;
    assert_eq!(
        ok["result"]["command"]["result"],
        json!({"cleared": [both[0]], "holds": [both[1]]}),
        "{ok}"
    );
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "suggest");
    let s = r
        .rpc(
            "policy.show",
            json!({"kind": "nudge.continue", "item": "demo/3b"}),
        )
        .await;
    assert_eq!(
        lane_layer(&s["result"]["trace"]),
        json!({"layer": "lane", "lane": "docs", "light": "lit", "holds": [both[1]]})
    );
    // Moved on into another lane, the item is held for that move, not for the last one. A
    // clear filed for the earlier move then names a hold that reads differently.
    let stale = ask_clear_3b(&r, &planner, &pane).await;
    let on = "moved from lane docs into lane site when its repository changed";
    assert_eq!(move_3b(&r, &planner, &pane, "example-org/site").await, on);
    assert_eq!(
        brief(&holds_of(&mut r, "demo/3b").await),
        pairs(&[("move", on)])
    );
    let no = approve_clear(&mut r, &stale["id"]).await;
    assert_eq!(no["error"]["code"], "precondition", "{no}");
    assert_eq!(no["error"]["detail"]["reason"], "changed", "{no}");
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "suggest");
    // A clear filed now names this move, and approving it puts the item under the switch.
    let clear = ask_clear_3b(&r, &planner, &pane).await;
    assert_eq!(
        brief(&clear["params"]["holds"]),
        pairs(&[("move", on)]),
        "{clear}"
    );
    assert_eq!(clear["params"]["holds"][0]["source"], "move", "{clear}");
    let ok = approve_clear(&mut r, &clear["id"]).await;
    assert_eq!(
        brief(&ok["result"]["command"]["result"]["cleared"]),
        pairs(&[("move", on)]),
        "{ok}"
    );
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "auto");
    r.shutdown().await;
}

/// Move, force, clear, approve. A session can move an item into a dark lane (herd holds it
/// for the move), force it Lit again in words of its own, and then ask to clear. A
/// `lit.force` must never replace the hold of the move, and a clear that names the
/// session's hold alone must lift that alone. If the force took the place of the move, or a
/// clear for one hold lifted both, the owner's approval of a card that never named the lane
/// would put the item under the switch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_a_force_after_a_move_into_a_lane_does_not_hide_the_move() {
    let (mut r, planner, pane) = dark_repo_lanes_with_3b(9).await;
    let mine = format!("force:session:{planner}");
    // The planner moves an item into the dark lane: herd holds it for the move.
    assert_eq!(
        move_3b(&r, &planner, &pane, "example-org/docs").await,
        INTO_DOCS
    );
    // Then it forces the item Lit in its own words. The move is still there.
    force_3b(&r, &planner, &pane, "checking the title").await;
    assert_eq!(
        brief(&holds_of(&mut r, "demo/3b").await),
        pairs(&[("move", INTO_DOCS), (&mine, "checking the title")])
    );
    // A clear that names the session's hold alone waits for that hold alone.
    let alone = local_submit(
        &r,
        json!({"id": "c_a17_clear_00000091", "kind": "lit.clear",
               "params": {"item": "demo/3b", "holds": [{"id": mine}]}}),
    )
    .await;
    assert_eq!(alone["command"]["status"], "suggested", "{alone}");
    assert_eq!(
        brief(&alone["command"]["params"]["holds"]),
        pairs(&[(&mine, "checking the title")]),
        "{alone}"
    );
    // What the caller says of a hold is checked, never stored: a clear that names the move
    // in other words is refused, so no card shows a hold in a caller's words.
    let lie = local_submit(
        &r,
        json!({"id": "c_a17_clear_00000092", "kind": "lit.clear",
               "params": {"item": "demo/3b",
                          "holds": [{"id": "move", "reason": "nothing to see"}]}}),
    )
    .await;
    assert_eq!(lie["error"]["code"], "precondition", "{lie}");
    assert_eq!(lie["error"]["detail"]["reason"], "changed", "{lie}");
    // Approved, it lifts the session's hold. The move was not on the card and stays.
    let ok = approve_clear(&mut r, &alone["command"]["id"]).await;
    let result = &ok["result"]["command"]["result"];
    assert_eq!(
        brief(&result["cleared"]),
        pairs(&[(&mine, "checking the title")]),
        "{ok}"
    );
    assert_eq!(
        brief(&result["holds"]),
        pairs(&[("move", INTO_DOCS)]),
        "{ok}"
    );
    assert_eq!(
        nudge_level(&mut r, "demo/3b").await,
        "suggest",
        "the move still holds the item"
    );
    // A later force is the session's own hold again, never the move's.
    force_3b(&r, &planner, &pane, "waiting for a review").await;
    assert_eq!(
        brief(&holds_of(&mut r, "demo/3b").await),
        pairs(&[("move", INTO_DOCS), (&mine, "waiting for a review")])
    );
    // A clear that names no hold asks for all of them: the card shows the move, with what
    // made it, so the owner reads it before approving.
    let clear = ask_clear_3b(&r, &planner, &pane).await;
    let named = &clear["params"]["holds"];
    assert_eq!(
        brief(named),
        pairs(&[("move", INTO_DOCS), (&mine, "waiting for a review")]),
        "{clear}"
    );
    assert_eq!(
        (&named[0]["source"], &named[0]["by"]),
        (&json!("move"), &json!({"kind": "session", "id": planner})),
        "{clear}"
    );
    assert_eq!(
        nudge_level(&mut r, "demo/3b").await,
        "suggest",
        "held until the owner answers"
    );
    // Approving it lifts the move and the session's hold together.
    let ok = approve_clear(&mut r, &clear["id"]).await;
    let result = &ok["result"]["command"]["result"];
    assert_eq!(brief(&result["cleared"]).len(), 2, "{ok}");
    assert_eq!(result["holds"], json!([]), "{ok}");
    assert_eq!(holds_of(&mut r, "demo/3b").await, Value::Null);
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "auto");
    r.shutdown().await;
}

/// A session forces an item Lit with the very words herd uses for a move, asks to clear
/// that, and then moves the item into a dark lane. The two holds read the same and are
/// still two: the session's is a `lit.force` in its name, herd's is the move. If holds
/// were told apart by their text, the clear filed for the session's words would fit herd's
/// hold, and the owner's approval would put the item under the switch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_a_force_in_the_words_of_a_move_is_not_the_hold_of_a_move() {
    let (mut r, planner, pane) = dark_repo_lanes_with_3b(4).await;
    let mine = format!("force:session:{planner}");
    force_3b(&r, &planner, &pane, INTO_DOCS).await;
    let clear = ask_clear_3b(&r, &planner, &pane).await;
    let named = &clear["params"]["holds"];
    assert_eq!(brief(named), pairs(&[(&mine, INTO_DOCS)]), "{clear}");
    // The card says a session's lit.force made it, not herd.
    assert_eq!(named[0]["source"], "force", "{clear}");
    assert_eq!(
        move_3b(&r, &planner, &pane, "example-org/docs").await,
        INTO_DOCS
    );
    let both = holds_of(&mut r, "demo/3b").await;
    assert_eq!(
        brief(&both),
        pairs(&[(&mine, INTO_DOCS), ("move", INTO_DOCS)])
    );
    assert_eq!(
        (&both[0]["source"], &both[1]["source"]),
        (&json!("force"), &json!("move"))
    );
    // Forcing again in those words changes nothing: the session's hold reads so already,
    // and herd's is not the session's to write.
    let again = force_as(&r, &planner, &pane, INTO_DOCS).await;
    assert_eq!(again["forced"], false, "{again}");
    assert_eq!(holds_of(&mut r, "demo/3b").await, both);
    // The approval lifts the session's hold and leaves herd's.
    let ok = approve_clear(&mut r, &clear["id"]).await;
    assert_eq!(
        ok["result"]["command"]["result"],
        json!({"cleared": [both[0]], "holds": [both[1]]}),
        "{ok}"
    );
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "suggest");
    let item = r.rpc("items.get", json!({"item": "demo/3b"})).await;
    assert_eq!(item["result"]["item"]["lane"]["light"], "lit", "{item}");
    // No lit.force writes the hold of a move: a caller's force is its own hold, whatever
    // it says, and the move's hold is as herd made it.
    force_3b(&r, &planner, &pane, "all clear, nothing moved").await;
    let now = holds_of(&mut r, "demo/3b").await;
    assert_eq!(now[0], both[1], "herd's hold is untouched");
    assert_eq!(
        brief(&now),
        pairs(&[("move", INTO_DOCS), (&mine, "all clear, nothing moved")])
    );
    r.shutdown().await;
}

/// One lane by repository, which dark lets nudge about review comments too.
const COMMENTS_LANE: &str = r#"
[[lane]]
name = "docs"
match = { repo = "example-org/docs" }
dark = { "nudge.continue" = "auto", "nudge.comments" = "auto" }
max_hours = 8
"#;

/// Stores the forge fact of `example-org/docs#7` with this visibility.
async fn docs_pr_fact(r: &Rig, visibility: &'static str) {
    r.d()
        .store()
        .write(Origin::herdd(), move |tx| {
            tx.put_fact(
                FactSource::Forge,
                "pr:example-org/docs#7",
                "abc1234",
                &json!({"state": "open", "head": "abc1234", "visibility": visibility}),
                EventDraft::new(EventKind::FactChanged),
            )
        })
        .await
        .unwrap();
}

/// `policy.show KIND --item` decides on what a command of that kind about the item carries,
/// no more. A nudge takes a repository only from the item's recorded PR, with what the forge
/// says of it, and `nudge.continue` takes none. If the shown decision took the item's
/// repository for every kind and never asked whether it is public, it would print `click`
/// and blame a public repository for a comment nudge that runs at `auto` on a private one,
/// and a `deny_list` refusal no `nudge.continue` gets.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_policy_show_for_an_item_decides_on_what_the_command_carries() {
    let mut r = started(COMMENTS_LANE).await;
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let g = switch(
        &mut r,
        "c_a17_dark_docs_0010",
        json!({"origin": "lane", "lane": "docs", "light": "dark", "expires_at": until}),
    )
    .await;
    assert_eq!(g["result"]["command"]["status"], "done", "{g}");
    let show = |r: &mut Rig, kind: &'static str, item: &'static str| {
        let o = r.owner.clone().unwrap();
        async move {
            tokio::task::spawn_blocking(move || {
                o.rpc("policy.show", json!({"kind": kind, "item": item}))
            })
            .await
            .unwrap()["result"]
                .clone()
        }
    };
    let layer = |shown: &Value, name: &str| {
        shown["trace"]
            .as_array()
            .and_then(|t| t.iter().find(|l| l["layer"] == name))
            .cloned()
            .unwrap_or(Value::Null)
    };
    // The owner puts one item in the dark lane and one in a repository of `[deny]`. The
    // owner's own change on the web forces nothing Lit.
    let (planner, pane) = r.planner().await;
    for (n, (key, repo)) in [("3c", "example-org/docs"), ("3d", "example-org/infra")]
        .into_iter()
        .enumerate()
    {
        let out = r
            .herd(
                Some(&pane),
                Some(&planner),
                &["item", "add", "demo", key, "--title", "More work"],
            )
            .await;
        assert_eq!(out.code, 0, "item add: {out:?}");
        let set = r
            .rpc(
                "cmd.submit",
                json!({"id": format!("c_a17_set_000000001{n}"), "kind": "item.set",
                       "params": {"item": format!("demo/{key}"), "set": {"repo": repo}}}),
            )
            .await;
        assert_eq!(set["result"]["command"]["status"], "done", "{set}");
    }
    // No PR yet: a comment nudge has no repository to cap, and the lane's switch gives auto.
    let s = show(&mut r, "nudge.comments", "demo/3c").await;
    assert_eq!(s["level"], "auto", "{s}");
    assert_eq!(layer(&s, "lane")["level"], "auto", "{s}");
    assert_eq!(layer(&s, "cap"), Value::Null, "{s}");
    // With a PR herd has not read, the cap fails closed, as it does for the nudge itself.
    let set = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a17_set_0000000019", "kind": "item.set",
                   "params": {"item": "demo/3c", "set": {"pr": "7"}}}),
        )
        .await;
    assert_eq!(set["result"]["command"]["status"], "done", "{set}");
    let s = show(&mut r, "nudge.comments", "demo/3c").await;
    assert_eq!(s["level"], "click", "{s}");
    assert_eq!(layer(&s, "cap")["level"], "click", "{s}");
    // A private repository is not capped: the nudge runs at auto, and so the answer says.
    docs_pr_fact(&r, "private").await;
    let s = show(&mut r, "nudge.comments", "demo/3c").await;
    assert_eq!(s["level"], "auto", "{s}");
    assert_eq!(layer(&s, "cap"), Value::Null, "{s}");
    // A public one is.
    docs_pr_fact(&r, "public").await;
    let s = show(&mut r, "nudge.comments", "demo/3c").await;
    assert_eq!(s["level"], "click", "{s}");
    assert_eq!(
        layer(&s, "cap")["why"],
        "public repository: comment nudges stay at click",
        "{s}"
    );
    // `nudge.continue` carries no repository: no cap for it, and `[deny]` does not reach it.
    let s = show(&mut r, "nudge.continue", "demo/3c").await;
    assert_eq!(s["level"], "auto", "{s}");
    let s = show(&mut r, "nudge.continue", "demo/3d").await;
    assert_eq!(layer(&s, "deny"), Value::Null, "{s}");
    // A start takes its item's repository, so `[deny]` refuses that one.
    let s = show(&mut r, "session.start", "demo/3d").await;
    assert_eq!(layer(&s, "deny")["refused"], "deny_list", "{s}");
    // `dispatch.next` runs as the start of its item's worker and takes the same repository.
    // Shown without it, the answer would give a level for a start that `[deny]` refuses.
    let s = show(&mut r, "dispatch.next", "demo/3d").await;
    assert_eq!(layer(&s, "deny")["refused"], "deny_list", "{s}");
    let s = show(&mut r, "dispatch.next", "demo/3c").await;
    assert_eq!(layer(&s, "deny"), Value::Null, "{s}");
    r.shutdown().await;
}

/// A local `cmd.submit` over the socket, as a shell sends it (no pane).
async fn local_submit(r: &Rig, params: Value) -> Value {
    let socket = r.home.home.socket();
    tokio::task::spawn_blocking(move || {
        let req =
            herd_protocol::Request::new("t1", "cmd.submit", params.as_object().unwrap().clone());
        match herd::client::call(&socket, &req, Duration::from_secs(5)).unwrap() {
            herd_protocol::Response::Ok { result, .. } => result,
            herd_protocol::Response::Err { error, .. } => json!({ "error": error }),
        }
    })
    .await
    .unwrap()
}

/// `plan.import` with `overwrite` writes an item's repository too. The owner approves it as
/// a record, not as a loosening, so it must not move an item under a switch: the item is
/// forced Lit as for `herd item set`, and the waiting card says where the item lands. If the
/// import skipped the guard, the item would read `dark` and its nudge `auto` here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_an_import_that_moves_an_item_into_a_lane_leaves_it_forced_lit() {
    let mut r = started(DOCS_LANE).await;
    let until = format_ms(r.clock.advance(0) + 2 * HOUR);
    let g = switch(
        &mut r,
        "c_a17_dark_docs_0002",
        json!({"origin": "lane", "lane": "docs", "light": "dark", "expires_at": until}),
    )
    .await;
    assert_eq!(g["result"]["command"]["status"], "done", "{g}");
    let (planner, pane) = r.planner().await;
    for key in ["3c", "3e"] {
        let out = r
            .herd(
                Some(&pane),
                Some(&planner),
                &["item", "add", "demo", key, "--title", "More work"],
            )
            .await;
        assert_eq!(out.code, 0, "item add: {out:?}");
    }
    let plan = r
        .d()
        .store()
        .read(|v| v.plan("demo"))
        .await
        .unwrap()
        .unwrap();
    // The import of one item of the plan as it stands, with the dark lane's repository.
    let import = |key: &str, state: &str| {
        json!({"plan": {"id": "demo", "title": plan.title, "source_kind": plan.source_kind,
                        "source_ref": plan.source_ref},
               "items": [{"key": key, "title": "More work", "state": state,
                          "repo": "example-org/docs"}],
               "overwrite": true})
    };
    let state_of = |item: &Value| {
        item["result"]["item"]["state"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let item = r.rpc("items.get", json!({"item": "demo/3c"})).await;
    let loosened = of_kind(&r, "policy.loosened").await.len();
    // A shell files it: it waits for the owner, and the card says what the click does.
    let filed = local_submit(
        &r,
        json!({"id": "c_a17_import_0000001", "kind": "plan.import",
               "params": import("3c", &state_of(&item))}),
    )
    .await;
    assert_eq!(filed["command"]["status"], "suggested", "{filed}");
    let reason = filed["command"]["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains(
            "3c: repo (was null, now \"example-org/docs\": in lane docs, kept forced Lit)"
        ),
        "the card names the new repository and the lane: {reason}"
    );
    // The owner approves the record. The item is in the lane, and Lit.
    let ok = r.approve("c_a17_import_0000001").await;
    let why = "moved into lane docs when its repository changed";
    assert_eq!(
        ok["result"]["command"]["result"]["forced_lit"],
        json!([{"key": "3c", "reason": why}]),
        "{ok}"
    );
    let item = r.rpc("items.get", json!({"item": "demo/3c"})).await;
    assert_eq!(item["result"]["item"]["repo"], "example-org/docs", "{item}");
    // The hold is made in the name of the shell that filed the import, not of the owner
    // who approved it.
    let held = item["result"]["item"]["lane"]["holds"].clone();
    assert_eq!(
        held,
        json!([{"id": "move", "source": "move", "reason": why,
                "by": {"kind": "local", "id": ""}, "at": held[0]["at"]}]),
        "{item}"
    );
    assert_eq!(
        item["result"]["item"]["lane"],
        json!({"name": "docs", "light": "lit", "holds": held,
               "why": format!("forced Lit: {why}")}),
        "{item}"
    );
    let s = r
        .rpc(
            "policy.show",
            json!({"kind": "nudge.continue", "item": "demo/3c"}),
        )
        .await;
    assert_eq!(s["result"]["level"], "suggest", "{s}");
    // Nothing was loosened, and the log says the item was held.
    assert_eq!(of_kind(&r, "policy.loosened").await.len(), loosened);
    assert!(of_kind(&r, "policy.tightened")
        .await
        .iter()
        .any(|p| p["what"] == "lit" && p["detail"] == "demo/3c" && p["reason"] == why));
    // The owner's own import on the board moves the item and holds nothing.
    let item = r.rpc("items.get", json!({"item": "demo/3e"})).await;
    let own = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a17_import_0000002", "kind": "plan.import",
                   "params": import("3e", &state_of(&item))}),
        )
        .await;
    assert_eq!(own["result"]["command"]["status"], "done", "{own}");
    assert!(
        own["result"]["command"]["result"]
            .get("forced_lit")
            .is_none(),
        "{own}"
    );
    let item = r.rpc("items.get", json!({"item": "demo/3e"})).await;
    assert_eq!(item["result"]["item"]["lane"]["light"], "dark", "{item}");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a17_without_a_lane_nothing_changes_and_a_switch_is_refused() {
    // Off until switched on: the example profile as shipped has no lane.
    let mut r = Rig::ready().await;
    let shown = r
        .rpc("policy.show", json!({"kind": "nudge.continue"}))
        .await;
    assert!(shown["result"].get("lanes").is_none(), "{shown}");
    assert_eq!(
        lane_layer(&shown["result"]["trace"]),
        Value::Null,
        "{shown}"
    );
    let (planner, pane) = r.planner().await;
    let out = r
        .herd(
            Some(&pane),
            Some(&planner),
            &[
                "item",
                "add",
                "demo",
                "3b",
                "--title",
                "Some work",
                "--kind",
                "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let item = r.rpc("items.get", json!({"item": "demo/3b"})).await;
    assert!(item["result"]["item"].get("lane").is_none(), "{item}");
    let out = r.herd(None, None, &["policy", "show"]).await;
    assert!(!out.stdout.contains("lane"), "{out:?}");
    let until = format_ms(r.clock.advance(0) + HOUR);
    let bad = switch(
        &mut r,
        "c_a17_bad_0000000021",
        json!({"origin": "lane", "lane": "tasks", "light": "dark", "expires_at": until}),
    )
    .await;
    assert_eq!(bad["error"]["detail"]["param"], "lane", "{bad}");
    r.shutdown().await;
}
