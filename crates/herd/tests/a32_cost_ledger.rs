//! The cost ledger and lane budgets in the whole story (profile.md sections 2 and 3, data.md
//! section 3, "The cost ledger"): herd reads each session's own transcript by its harness id
//! from the folder `[transcripts]` names, prices the tokens from the owner's `[prices]`, and
//! rolls them up per item, plan, lane and role on the board. A lane with a `[budget]` warns
//! at its share, then holds a start of new work there as a suggestion, while the session that
//! spent it runs on untouched; a new local day lifts the hold. A session whose transcript
//! herd can't find is listed as not counted, never counted as nothing.
//!
//! The transcripts are small synthetic files the test writes in Claude Code's format.

mod common;

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::*;
use herd_protocol::format_ms;
use herd_store::model::CommandFilter;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);
const HOUR: i64 = 3_600_000;

/// Two lanes by repository; only `docs` has a budget, $1.00 a day, warned at 80%.
const POLICY: &str = r#"
[budget]
lanes = { docs = 1.0 }

[[lane]]
name = "docs"
match = { repo = "example-org/docs" }
dark = { "dispatch.next" = "auto" }
max_hours = 8

[[lane]]
name = "app"
match = { repo = "example-org/app" }
dark = { "dispatch.next" = "auto" }
max_hours = 8
"#;

/// The owner's prices, US dollars per million tokens. `example-unpriced` has no line.
const PRICES: &str = r#"
[prices]
"example-large" = { input = 5, output = 25, cache_read = 0.5, cache_write = 6.25 }
"example-small" = { input = 1, output = 5, cache_read = 0.1, cache_write = 1.25 }
"#;

/// A started rig: the example profile with `[transcripts].claude` in the scratch folder, the
/// prices, the two lanes and the budget, acknowledged.
async fn rig() -> (Rig, PathBuf) {
    let fake = herdr_client::fake::FakeHerdr::start()
        .await
        .expect("fake herdr");
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| b).await;
    let projects = r.scratch.path().join("claude-projects");
    std::fs::create_dir_all(projects.join("-work-example")).unwrap();
    let dir = r.home.home.profile_dir();
    let append = |file: &str, more: &str| {
        let text = std::fs::read_to_string(dir.join(file)).unwrap();
        std::fs::write(dir.join(file), format!("{text}\n{more}")).unwrap();
    };
    append(
        "profile.toml",
        &format!(
            "{PRICES}\n[transcripts]\nclaude = \"{}\"\n",
            projects.display()
        ),
    );
    append("policy.toml", POLICY);
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    (r, projects.join("-work-example"))
}

/// Appends one assistant response to a session's transcript, as Claude Code writes it: the
/// first line of a response, then the line that carries its final usage, each line in one
/// write. (`writeln!` on the file would write a line in many pieces, which herd could read
/// half written.)
fn respond(dir: &std::path::Path, harness_id: &str, n: u32, model: &str, output: u64, at: i64) {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("{harness_id}.jsonl")))
        .unwrap();
    for out in [output / 2, output] {
        let line = json!({
            "type": "assistant", "timestamp": format_ms(at), "sessionId": harness_id,
            "message": {"id": format!("msg_{n}"), "type": "message", "role": "assistant",
                        "model": model, "content": [{"type": "text", "text": "Done."}],
                        "usage": {"input_tokens": 0, "output_tokens": out,
                                  "cache_read_input_tokens": 0,
                                  "cache_creation_input_tokens": 0}}
        });
        f.write_all(format!("{line}\n").as_bytes()).unwrap();
    }
}

/// `herd item add demo KEY --repo REPO` from the planner's pane.
async fn add(r: &Rig, planner: &str, pane: &str, key: &str, repo: &str) {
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
                "task",
                "--repo",
                repo,
            ],
        )
        .await;
    assert_eq!(out.code, 0, "item add {key}: {out:?}");
}

/// The planner's `herd spawn ITEM`: its exit code and command.
async fn spawn(r: &Rig, planner: &str, pane: &str, item: &str) -> (i32, Value) {
    let out = r
        .herd(Some(pane), Some(planner), &["--json", "spawn", item])
        .await;
    (out.code, json_of(&out)["command"].clone())
}

/// Waits for a start that runs by itself; returns the worker's session id.
async fn ran(r: &Rig, (code, c): (i32, Value)) -> String {
    assert!(code == 0 || code == 8, "{code}: {c}");
    assert_ne!(c["status"], "suggested", "{c}");
    let id = c["id"].as_str().unwrap();
    let done = r.wait_status(id, &["done", "failed", "unknown"], T).await;
    assert_eq!(done.status.as_str(), "done", "{done:?}");
    done.session_id.clone().unwrap()
}

/// The harness's own id of a session herd started.
async fn harness_id(r: &Rig, session: &str) -> String {
    r.session(session)
        .await
        .harness_session_id
        .expect("a preassigned id")
}

/// The board's `costs` once `done` says it is what the test waits for.
async fn costs_until(r: &mut Rig, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + T;
    loop {
        let b = r.rpc("board.get", json!({})).await;
        let c = b["result"]["costs"].clone();
        if done(&c) {
            return c;
        }
        assert!(Instant::now() < deadline, "{what}: {b}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The row of `key` = `name` in one of the board's lists.
fn row<'a>(c: &'a Value, list: &str, key: &str, name: &str) -> &'a Value {
    c[list]
        .as_array()
        .and_then(|l| l.iter().find(|x| x[key] == name))
        .unwrap_or_else(|| panic!("no {list} row {name}: {c}"))
}

/// Dollars as the board gives them, to the cent.
fn cents(v: &Value) -> i64 {
    (v.as_f64().unwrap_or(f64::NAN) * 100.0).round() as i64
}

/// The level a planner's `session.start` of `item` gets now, and the `cap` line the budget
/// put in its trace (null when none).
async fn start_level(r: &mut Rig, item: &str) -> (String, Value) {
    let s = r
        .rpc(
            "policy.show",
            json!({"kind": "session.start", "item": item}),
        )
        .await;
    let level = s["result"]["level"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let cap = s["result"]["trace"]
        .as_array()
        .and_then(|t| {
            t.iter()
                .find(|l| l["layer"] == "cap" && l.get("budget_usd").is_some())
        })
        .cloned()
        .unwrap_or(Value::Null);
    (level, cap)
}

/// The texts of the budget notices, oldest first.
async fn budget_notices(r: &Rig) -> Vec<String> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == "budget")
        .map(|p| p["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// A worker in `docs` spends 85 cents: the board rolls it up per item, plan, lane and role
/// and herd warns once. At $1.05 the lane is over its budget: a planner's start there waits
/// as a suggestion, while the worker that spent it stays live and a start in `app`, which
/// has no budget, runs. The worker in `app` has no transcript yet, so the board lists it as
/// not counted. The next local day the hold is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a32_a_lane_over_its_daily_budget_holds_new_starts_until_midnight() {
    let (mut r, dir) = rig().await;
    let (planner, pane) = r.planner().await;
    for (key, repo) in [
        ("w1", "example-org/docs"),
        ("w2", "example-org/docs"),
        ("w3", "example-org/docs"),
        ("a1", "example-org/app"),
    ] {
        add(&r, &planner, &pane, key, repo).await;
    }
    let worker = ran(&r, spawn(&r, &planner, &pane, "demo/w1").await).await;
    let now = r.clock.advance(0);
    // The planner used a small model, and one herd has no price for.
    let pid = harness_id(&r, &planner).await;
    respond(&dir, &pid, 1, "example-small", 2_000, now);
    respond(&dir, &pid, 2, "example-unpriced", 500, now);
    // The worker's 34,000 output tokens of the large model: 85 cents, past 80% of $1.00.
    let wid = harness_id(&r, &worker).await;
    respond(&dir, &wid, 1, "example-large", 34_000, now);
    let c = costs_until(&mut r, "the worker's spend", |c| {
        c["lanes"].as_array().is_some_and(|l| {
            l.iter()
                .any(|x| x["lane"] == "docs" && x["state"] == "warn")
        })
    })
    .await;
    let docs = row(&c, "lanes", "lane", "docs");
    assert_eq!(
        (
            cents(&docs["today_usd"]),
            cents(&docs["budget_usd"]),
            cents(&docs["warn_usd"])
        ),
        (85, 100, 80),
        "{c}"
    );
    assert_eq!(cents(&row(&c, "items", "item", "demo/w1")["today_usd"]), 85);
    assert_eq!(row(&c, "items", "item", "demo/w1")["lane"], "docs");
    assert_eq!(cents(&row(&c, "roles", "role", "worker")["today_usd"]), 85);
    assert_eq!(cents(&row(&c, "roles", "role", "planner")["today_usd"]), 1);
    assert_eq!(cents(&row(&c, "plans", "plan", "demo")["total_usd"]), 86);
    assert_eq!(cents(&c["today_usd"]), 86);
    // Tokens per model; the model with no price is counted in tokens and shown unpriced.
    assert_eq!(
        row(&c, "models", "model", "example-large")["output"],
        34_000
    );
    let unpriced = row(&c, "models", "model", "example-unpriced");
    assert_eq!(
        (&unpriced["output"], &unpriced["usd"]),
        (&json!(500), &Value::Null)
    );
    let notices = budget_notices(&r).await;
    assert_eq!(
        notices,
        [
            "Lane docs spent $0.85 of its $1.00 budget today (85%). At $1.00 herd starts no new \
          work there until midnight"
        ]
    );
    // Under the budget a start in the lane still runs at its level.
    assert_eq!(
        start_level(&mut r, "demo/w2").await,
        ("auto".to_string(), Value::Null)
    );
    // The worker spends 20 cents more: $1.05, over the budget.
    respond(&dir, &wid, 2, "example-large", 8_000, now);
    let c = costs_until(&mut r, "over the budget", |c| {
        c["lanes"].as_array().is_some_and(|l| {
            l.iter()
                .any(|x| x["lane"] == "docs" && x["state"] == "over")
        })
    })
    .await;
    assert_eq!(cents(&row(&c, "lanes", "lane", "docs")["today_usd"]), 105);
    let (level, cap) = start_level(&mut r, "demo/w2").await;
    assert_eq!(level, "suggest");
    assert_eq!(
        cap,
        json!({"layer": "cap", "level": "suggest", "lane": "docs", "budget_usd": 1.0,
               "spent_usd": 1.05,
               "why": "budget: lane docs spent $1.05 today, at least its $1.00 [budget], so a \
                       start there waits for you until midnight"})
    );
    let (code, held) = spawn(&r, &planner, &pane, "demo/w2").await;
    assert_eq!(code, 8, "{held}");
    assert_eq!(
        (&held["status"], &held["level"]),
        (&json!("suggested"), &json!("suggest")),
        "{held}"
    );
    // The worker that spent it is untouched: still live, nothing filed to stop it.
    assert_eq!(r.session(&worker).await.state.as_str(), "live");
    let closes = r
        .d()
        .store()
        .read(|v| {
            v.commands(&CommandFilter {
                kind: Some(herd_protocol::CommandKind::SessionClose),
                ..CommandFilter::default()
            })
        })
        .await
        .unwrap();
    assert!(closes.is_empty(), "{closes:?}");
    // A lane with no budget goes on. Its worker has no transcript: not counted, and said so.
    let app = ran(&r, spawn(&r, &planner, &pane, "demo/a1").await).await;
    let c = costs_until(&mut r, "the app worker not counted", |c| {
        c["uncounted"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["session"] == app.as_str()))
    })
    .await;
    let missing = row(&c, "uncounted", "session", &app);
    assert_eq!(
        (&missing["status"], &missing["lane"], &missing["role"]),
        (&json!("missing"), &json!("app"), &json!("worker")),
        "{c}"
    );
    assert!(
        missing["why"]
            .as_str()
            .is_some_and(|w| w.starts_with("no transcript of ")),
        "{missing}"
    );
    let notices = budget_notices(&r).await;
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert_eq!(
        notices[1],
        "Lane docs spent $1.05 today, its whole $1.00 budget. herd starts no new work there \
         until midnight; sessions already running go on"
    );
    // The next local day: the hold is gone at once, and the board counts the day from zero.
    r.clock.advance(24 * HOUR);
    assert_eq!(
        start_level(&mut r, "demo/w2").await,
        ("auto".to_string(), Value::Null)
    );
    let c = costs_until(&mut r, "a new day", |c| {
        c["lanes"].as_array().is_some_and(|l| {
            l.iter()
                .any(|x| x["lane"] == "docs" && x["state"] == "ok" && x["today_usd"] == 0.0)
        })
    })
    .await;
    assert_eq!(cents(&row(&c, "lanes", "lane", "docs")["total_usd"]), 105);
    ran(&r, spawn(&r, &planner, &pane, "demo/w3").await).await;
    // The suggestion filed while the lane was over never ran: the new day doesn't approve it.
    // A day later it is past its own expiry, so it reads `expired` once herdd's sweep has
    // seen the new time, and `suggested` until then.
    let id = held["id"].as_str().unwrap();
    let status = r.command(id).await.status;
    assert!(
        matches!(status.as_str(), "suggested" | "expired"),
        "{status:?}"
    );
    assert_eq!(r.session(&worker).await.state.as_str(), "live");
    r.shutdown().await;
}
