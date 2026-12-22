//! The light switch (profile.md section 3, "Lanes" and "Presets"): the owner sets a lane's
//! light on the board (`lane.switch`), dark and back to Lit; a session or a shell asks with
//! `herd lane`, and its request waits for the owner. A preset sets every lane's light at once
//! and is approved at once. On the fake herdr with herdd in process.

mod common;

use common::*;
use herd_protocol::format_ms;
use serde_json::{json, Value};

const HOUR: i64 = 3_600_000;

/// Two lanes by the kind of item, and both presets. `research` allows at most two hours.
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
max_hours = 2

[presets]
recommended = { tasks = "dim" }
night = { tasks = "dark", research = "dark" }
"#;

async fn started() -> Rig {
    let mut r = Rig::prepared().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(&pfile, format!("{text}\n{LANES}")).unwrap();
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    r
}

/// The owner on the board sets lights (what the Lanes card in Settings sends).
async fn owner_switch(r: &mut Rig, id: &str, params: Value) -> Value {
    r.rpc(
        "cmd.submit",
        json!({"id": id, "kind": "lane.switch", "params": params}),
    )
    .await
}

/// Each lane's light now, by name, as policy.show gives it.
async fn lights(r: &mut Rig) -> Vec<(String, String)> {
    let shown = r.rpc("policy.show", json!({})).await;
    shown["result"]["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            (
                l["name"].as_str().unwrap().to_string(),
                l["light"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// The level a continue nudge about `item` gets now.
async fn nudge_level(r: &mut Rig, item: &str) -> String {
    let shown = r
        .rpc(
            "policy.show",
            json!({"kind": "nudge.continue", "item": item}),
        )
        .await;
    shown["result"]["level"].as_str().unwrap().to_string()
}

async fn live_switches(r: &mut Rig) -> Vec<Value> {
    let shown = r.rpc("policy.show", json!({})).await;
    shown["result"]["grants"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|g| g["origin"] == "lane")
        .cloned()
        .collect()
}

/// The owner turns a lane dark and back to Lit on the board, and a dim light replaces a dark
/// one rather than sitting under it. A session's `herd lane` that would turn a light down
/// waits for the owner, and needs the second confirmation of a loosening someone else filed;
/// the same session turning the lane Lit again applies at once. If a session's switch ran
/// without the owner, the nudge would read `auto` while the command still waited.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a22_the_owner_switches_a_lane_dark_and_back_and_a_sessions_switch_waits() {
    let mut r = started().await;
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
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "suggest");
    // The owner turns the lane of task items dark for two hours.
    let now = r.clock.advance(0);
    let until = format_ms(now + 2 * HOUR);
    let dark = owner_switch(
        &mut r,
        "c_a22_dark_tasks_001",
        json!({"lights": {"tasks": "dark"}, "expires_at": until}),
    )
    .await;
    let c = &dark["result"]["command"];
    assert_eq!(c["status"], "done", "{dark}");
    let first = c["result"]["lights"][0]["grant"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        c["result"]["lights"],
        json!([{"lane": "tasks", "light": "dark", "grant": first, "until": until}])
    );
    assert_eq!(
        lights(&mut r).await,
        pairs(&[("tasks", "dark"), ("research", "lit")])
    );
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "auto");
    // Dim replaces dark: the lane has one light, not the darker of two switches.
    let dim = owner_switch(
        &mut r,
        "c_a22_dim_tasks_0001",
        json!({"lights": {"tasks": "dim"}, "expires_at": until}),
    )
    .await;
    assert_eq!(
        dim["result"]["command"]["result"]["revoked"],
        json!([first]),
        "{dim}"
    );
    assert_eq!(
        lights(&mut r).await,
        pairs(&[("tasks", "dim"), ("research", "lit")])
    );
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "click");
    // Back to Lit: every switch of the lane ends, and the nudge waits again.
    let lit = owner_switch(
        &mut r,
        "c_a22_lit_tasks_0001",
        json!({"lights": {"tasks": "lit"}}),
    )
    .await;
    assert_eq!(lit["result"]["command"]["status"], "done", "{lit}");
    assert!(live_switches(&mut r).await.is_empty());
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "suggest");
    // The owner's own switches raised no notice (I4).
    let notices = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .count();
    // A session asks to turn the lane dark: it waits for the owner (exit 8), and nothing is
    // raised meanwhile.
    let out = r
        .herd(
            Some(&pane),
            Some(&planner),
            &["--json", "lane", "tasks", "dark", "--for", "2h"],
        )
        .await;
    assert_eq!(out.code, 8, "a session's switch waits: {out:?}");
    let asked = json_of(&out)["command"].clone();
    assert_eq!(asked["status"], "suggested", "{asked}");
    assert_eq!(asked["class"], "loosen");
    let id = asked["id"].as_str().unwrap().to_string();
    assert_eq!(
        lights(&mut r).await,
        pairs(&[("tasks", "lit"), ("research", "lit")])
    );
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "suggest");
    // The owner approves: a loosening a session filed takes the second confirmation.
    let plain = r.rpc("cmd.approve", json!({"id": id})).await;
    assert_eq!(plain["error"]["detail"]["reason"], "confirm", "{plain}");
    let ok = r
        .rpc("cmd.approve", json!({"id": id, "confirm": true}))
        .await;
    assert_eq!(ok["result"]["command"]["status"], "done", "{ok}");
    assert_eq!(
        lights(&mut r).await,
        pairs(&[("tasks", "dark"), ("research", "lit")])
    );
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "auto");
    // A switch someone else asked for raises its notice once approved.
    let raised = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .count();
    assert_eq!(raised, notices + 1);
    // The same session turns the lane Lit: a tightening, at once.
    let out = r
        .herd(Some(&pane), Some(&planner), &["lane", "tasks", "lit"])
        .await;
    assert_eq!(out.code, 0, "lit applies at once: {out:?}");
    assert!(live_switches(&mut r).await.is_empty());
    assert_eq!(nudge_level(&mut r, "demo/3b").await, "suggest");
    // `herd lane` lists each lane with its light, and the presets.
    let out = r.herd(None, None, &["lane"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("lane tasks: lit"), "{out:?}");
    assert!(out.stdout.contains("lane research: lit"), "{out:?}");
    assert!(
        out.stdout
            .contains("preset night: tasks dark, research dark"),
        "{out:?}"
    );
    r.shutdown().await;
}

/// A preset is a set of switches applied together. From a shell it waits as one command,
/// with every lane's light in its params, and the owner's one approval sets them all; a
/// switch never outlasts its lane's `max_hours`. Recommended turns down what it names and
/// turns the other lanes back to Lit. Today turns every lane Lit at once, from anyone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a22_a_preset_sets_every_lane_with_one_approval() {
    let mut r = started().await;
    let out = r
        .herd(
            None,
            None,
            &["--json", "lane", "--preset", "night", "--for", "4h"],
        )
        .await;
    assert_eq!(out.code, 8, "a shell's preset waits: {out:?}");
    let asked = json_of(&out)["command"].clone();
    assert_eq!(asked["params"]["preset"], "night", "{asked}");
    assert_eq!(
        asked["params"]["lights"],
        json!({"tasks": "dark", "research": "dark"})
    );
    assert!(live_switches(&mut r).await.is_empty());
    let id = asked["id"].as_str().unwrap().to_string();
    let now = r.clock.advance(0);
    let ok = r
        .rpc("cmd.approve", json!({"id": id, "confirm": true}))
        .await;
    assert_eq!(ok["result"]["command"]["status"], "done", "{ok}");
    assert_eq!(
        lights(&mut r).await,
        pairs(&[("tasks", "dark"), ("research", "dark")])
    );
    // research lasts at most its two hours; tasks the four asked for.
    let ends = |g: &Value| herd_protocol::parse_ms(g["expires_at"].as_str().unwrap()).unwrap();
    for g in live_switches(&mut r).await {
        let left = ends(&g) - now;
        match g["lane"].as_str().unwrap() {
            "research" => assert!(left <= 2 * HOUR + 5_000, "{g}"),
            _ => assert!(left > 3 * HOUR && left <= 4 * HOUR + 5_000, "{g}"),
        }
    }
    // Recommended dims tasks and turns research, which it doesn't name, back to Lit.
    let out = r
        .herd(
            None,
            None,
            &["--json", "lane", "--preset", "recommended", "--for", "1h"],
        )
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    let ok = r
        .rpc("cmd.approve", json!({"id": id, "confirm": true}))
        .await;
    assert_eq!(ok["result"]["command"]["status"], "done", "{ok}");
    assert_eq!(
        lights(&mut r).await,
        pairs(&[("tasks", "dim"), ("research", "lit")])
    );
    assert_eq!(live_switches(&mut r).await.len(), 1);
    // Today: every lane Lit, at once.
    let out = r.herd(None, None, &["lane", "--preset", "today"]).await;
    assert_eq!(out.code, 0, "today applies at once: {out:?}");
    assert!(live_switches(&mut r).await.is_empty());
    // A preset's name is checked against its lights for the owner too, and a lane must be
    // there and able to take its light.
    let until = format_ms(r.clock.advance(0) + HOUR);
    let bad = owner_switch(
        &mut r,
        "c_a22_bad_000000001",
        json!({"lights": {"tasks": "dark"}, "preset": "night", "expires_at": until}),
    )
    .await;
    assert_eq!(bad["error"]["detail"]["param"], "lights", "{bad}");
    let bad = owner_switch(
        &mut r,
        "c_a22_bad_000000002",
        json!({"lights": {"docs": "dark"}, "expires_at": until}),
    )
    .await;
    assert_eq!(bad["error"]["detail"]["param"], "lights", "{bad}");
    let bad = owner_switch(
        &mut r,
        "c_a22_bad_000000003",
        json!({"lights": {"research": "dim"}, "expires_at": until}),
    )
    .await;
    assert_eq!(bad["error"]["detail"]["param"], "lights", "{bad}");
    assert!(live_switches(&mut r).await.is_empty());
    // policy.show gives each preset as the light of every lane.
    let shown = r.rpc("policy.show", json!({})).await;
    assert_eq!(
        shown["result"]["presets"],
        json!({"today": {"tasks": "lit", "research": "lit"},
               "recommended": {"tasks": "dim", "research": "lit"},
               "night": {"tasks": "dark", "research": "dark"}})
    );
    r.shutdown().await;
}
