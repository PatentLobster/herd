//! The rest of the cost ledger in the whole story (profile.md sections 3 and 6, data.md
//! section 3, "The cost ledger"): herd's own calls count as its own spend, the day's total
//! holds new starts anywhere until midnight, and an item past its budget is held like a
//! breaker holds it, while the sessions that spent it run on.
//!
//! The clock is herd's test clock: the tests move it to noon first, so no step crosses
//! midnight unless the test says so. The transcripts are small synthetic files in Claude
//! Code's format, as in a32_cost_ledger.rs.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::*;
use herd_protocol::format_ms;
use herd_store::model::{Command, CommandFilter};
use herdr_client::AgentStatus;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);
const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;

/// How long a worker rests before it is stuck, in these tests: the clock moves past it.
const STUCK: i64 = 10 * MIN;

/// The owner's prices, US dollars per million tokens.
const PRICES: &str = r#"
[prices]
"example-large" = { input = 5, output = 25, cache_read = 0.5, cache_write = 6.25 }
"#;

/// Moves the test clock to the next noon (UTC is local here), so the day has hours left.
fn to_noon(r: &Rig) {
    let now = r.clock.advance(0);
    let noon = now - now.rem_euclid(DAY) + 12 * HOUR;
    let target = if noon > now { noon } else { noon + DAY };
    r.clock.advance(target - now);
}

/// A started rig: the example profile with `[transcripts].claude` in the scratch folder, the
/// prices, `policy` appended to `policy.toml` and `rules` as `rules.toml`, acknowledged. It
/// returns the folder the sessions' transcripts go in.
async fn rig(policy: &str, rules: Option<String>) -> (Rig, PathBuf) {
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
    append("policy.toml", policy);
    if let Some(rules) = rules {
        std::fs::write(dir.join("rules.toml"), rules).unwrap();
    }
    r.timings.idle_stuck_override = Some(Duration::from_millis(STUCK as u64));
    to_noon(&r);
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    (r, projects.join("-work-example"))
}

/// Appends one assistant response of `output` tokens of `example-large` to a session's
/// transcript, as Claude Code writes it.
fn respond(dir: &Path, harness_id: &str, n: u32, output: u64, at: i64) {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("{harness_id}.jsonl")))
        .unwrap();
    let line = json!({
        "type": "assistant", "timestamp": format_ms(at), "sessionId": harness_id,
        "version": "2.1.351",
        "message": {"id": format!("msg_{n}"), "type": "message", "role": "assistant",
                    "model": "example-large", "content": [{"type": "text", "text": "Done."}],
                    "usage": {"input_tokens": 0, "output_tokens": output,
                              "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}
    });
    writeln!(f, "{line}").unwrap();
}

/// `herd item add demo KEY` from the planner's pane.
async fn add(r: &Rig, planner: &str, pane: &str, key: &str) {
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
    let sid = done.session_id.clone().unwrap();
    r.until("the worker rests", T, || async {
        r.session(&sid).await.status.is_resting()
    })
    .await;
    sid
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

/// The row of `key` = `name` in one of the board's lists, if there is one.
fn row<'a>(c: &'a Value, list: &str, key: &str, name: &str) -> Option<&'a Value> {
    c[list]
        .as_array()
        .and_then(|l| l.iter().find(|x| x[key] == name))
}

/// Dollars as the board gives them, to the cent.
fn cents(v: &Value) -> i64 {
    (v.as_f64().unwrap_or(f64::NAN) * 100.0).round() as i64
}

/// The payloads of the `budget` notices, oldest first.
async fn budget_notices(r: &Rig) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == "budget")
        .collect()
}

/// Every command of one kind, oldest first.
async fn commands_of(r: &Rig, kind: herd_protocol::CommandKind) -> Vec<Command> {
    r.d()
        .store()
        .read(move |v| {
            v.commands(&CommandFilter {
                kind: Some(kind),
                ..CommandFilter::default()
            })
        })
        .await
        .unwrap()
}

/// The `nudge.continue` commands of one session.
async fn nudges(r: &Rig, session: &str) -> Vec<Command> {
    commands_of(r, herd_protocol::CommandKind::NudgeContinue)
        .await
        .into_iter()
        .filter(|c| c.session_id.as_deref() == Some(session))
        .collect()
}

/// The sources of an item's holds.
async fn holds(r: &Rig, item: &str) -> Vec<String> {
    let item = item.to_string();
    r.d()
        .store()
        .read(move |v| v.lit_holds(&item))
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.source)
        .collect()
}

/// The fake judge: appends its standard input as one line to `calls`. Its first answer comes
/// in the result envelope of `claude -p --output-format json`, with what the call cost; every
/// later one is the bare answer with no cost.
fn judge_tool(dir: &Path, calls: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let p = bin.join("judge.sh");
    let envelope = json!({
        "type": "result", "subtype": "success", "is_error": false,
        "result": "{\"verdict\":\"done\",\"reason\":\"the work is finished\"}",
        "total_cost_usd": 0.25,
    });
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\nin=$(cat)\nprintf '%s\\n' \"$in\" >> '{calls}'\n\
             if [ \"$(wc -l < '{calls}')\" -eq 1 ]; then\n  echo '{envelope}'\nelse\n  \
             echo '{{\"verdict\":\"done\"}}'\nfi\n",
            calls = calls.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// The `session.judged` payloads, oldest first.
async fn judged(r: &Rig) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "session.judged")
        .map(|e| e.payload.to_value())
        .collect()
}

/// A worker that rested works and rests again, then the clock moves past `STUCK`: its next
/// stuck stretch opens.
async fn stuck_again(r: &Rig, worker: &str) {
    let pane = r.session(worker).await.pane_id.unwrap();
    r.fake.set_agent_status(&pane, AgentStatus::Working);
    r.until("working", T, || async {
        r.session(worker).await.status.as_str() == "working"
    })
    .await;
    r.fake.set_agent_status(&pane, AgentStatus::Idle);
    r.until("resting", T, || async {
        r.session(worker).await.status.is_resting()
    })
    .await;
    r.clock.advance(STUCK + MIN);
}

/// The judge's calls are herd's own spend: the one that reported its cost counts in the
/// role `judge` and in the day's total, and the one that reported none counts as a call of
/// unknown cost, never as free. Before, the ledger counted no judge call at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a50_the_judges_calls_are_counted_as_herds_own_spend() {
    let scratch = herd_testkit::test_dir();
    let calls = scratch.path().join("judge.calls");
    let tool = judge_tool(scratch.path(), &calls);
    let rules = format!(
        "schema = 0\n[judge]\nargv = [\"{}\"]\ntimeout_s = 10\n",
        tool.display()
    );
    let (mut r, _) = rig("", Some(rules)).await;
    let (planner, pane) = r.planner().await;
    add(&r, &planner, &pane, "w1").await;
    let worker = ran(&r, spawn(&r, &planner, &pane, "demo/w1").await).await;
    r.clock.advance(STUCK + MIN);
    r.until("the judge's first answer", T, || async {
        judged(&r).await.len() == 1
    })
    .await;
    let a = judged(&r).await;
    assert_eq!(
        (&a[0]["verdict"], &a[0]["cost_usd"]),
        (&json!("done"), &json!(0.25)),
        "{a:?}"
    );
    let c = costs_until(&mut r, "the judge's cost", |c| {
        row(c, "roles", "role", "judge").is_some()
    })
    .await;
    let judge = row(&c, "roles", "role", "judge").unwrap();
    assert_eq!(
        (
            cents(&judge["today_usd"]),
            cents(&judge["total_usd"]),
            &judge["own"],
            &judge["unknown_calls"]
        ),
        (25, 25, &json!(true), &json!(0)),
        "{c}"
    );
    assert_eq!(cents(&c["today_usd"]), 25, "{c}");
    // Herd's own spend is no item's and no plan's.
    assert!(row(&c, "items", "item", "demo/w1").is_none(), "{c}");
    assert!(row(&c, "plans", "plan", "demo").is_none(), "{c}");

    // The next stretch: the judge reports no cost. One call of unknown cost, and the dollars
    // stay as they were.
    stuck_again(&r, &worker).await;
    r.until("the judge's second answer", T, || async {
        judged(&r).await.len() == 2
    })
    .await;
    assert_eq!(judged(&r).await[1]["cost_usd"], Value::Null);
    let c = costs_until(&mut r, "a call of unknown cost", |c| {
        row(c, "roles", "role", "judge").is_some_and(|j| j["unknown_calls"] == 1)
    })
    .await;
    assert_eq!(
        cents(&row(&c, "roles", "role", "judge").unwrap()["today_usd"]),
        25
    );
    assert_eq!(cents(&c["today_usd"]), 25, "{c}");
    r.shutdown().await;
}

/// With a total budget of $1.00 a day and no lane at all, a worker of an item in no lane
/// spends $1.05: a planner's start of another item waits as a suggestion, with the cap in its
/// trace, and herd says so once. The worker that spent it runs on untouched. The next local
/// day the hold is gone and the board counts the day from zero.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a50_the_days_total_holds_new_starts_anywhere_until_midnight() {
    let (mut r, dir) = rig("[budget]\ntotal = 1.0\n", None).await;
    let (planner, pane) = r.planner().await;
    for key in ["w1", "w2", "w3"] {
        add(&r, &planner, &pane, key).await;
    }
    let worker = ran(&r, spawn(&r, &planner, &pane, "demo/w1").await).await;
    let c = costs_until(&mut r, "the total, counted", |c| {
        c["total"]["state"] == "ok"
    })
    .await;
    assert_eq!(
        (
            cents(&c["total"]["budget_usd"]),
            cents(&c["total"]["warn_usd"])
        ),
        (100, 80),
        "{c}"
    );
    // 42,000 output tokens of the large model: $1.05.
    let wid = r.session(&worker).await.harness_session_id.unwrap();
    respond(&dir, &wid, 1, 42_000, r.clock.advance(0));
    let c = costs_until(&mut r, "over the total", |c| c["total"]["state"] == "over").await;
    assert_eq!(cents(&c["today_usd"]), 105, "{c}");
    let s = r
        .rpc(
            "policy.show",
            json!({"kind": "session.start", "item": "demo/w2"}),
        )
        .await;
    assert_eq!(s["result"]["level"], "suggest", "{s}");
    let cap = s["result"]["trace"]
        .as_array()
        .and_then(|t| t.iter().find(|l| l["layer"] == "cap" && l["total"] == true))
        .cloned()
        .unwrap_or_else(|| panic!("a cap of the total: {s}"));
    assert_eq!(
        cap,
        json!({"layer": "cap", "level": "suggest", "total": true, "budget_usd": 1.0,
               "spent_usd": 1.05,
               "why": "budget: herd counted $1.05 today, at least the $1.00 total [budget], so \
                       a start waits for you until midnight"})
    );
    let (code, held) = spawn(&r, &planner, &pane, "demo/w2").await;
    assert_eq!(code, 8, "{held}");
    assert_eq!(held["status"], "suggested", "{held}");
    // One notice, and nothing done to the worker that spent it.
    let notices = budget_notices(&r).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(
        (&notices[0]["total"], &notices[0]["text"]),
        (
            &json!(true),
            &json!(
                "herd counted $1.05 today, its whole $1.00 total budget. It starts no new work \
                 until midnight; sessions already running go on"
            )
        )
    );
    assert_eq!(r.session(&worker).await.state.as_str(), "live");
    assert!(commands_of(&r, herd_protocol::CommandKind::SessionClose)
        .await
        .is_empty());

    // The next local day: the hold is gone at once, and the day starts from nothing.
    r.clock.advance(DAY);
    let s = r
        .rpc(
            "policy.show",
            json!({"kind": "session.start", "item": "demo/w2"}),
        )
        .await;
    assert_eq!(s["result"]["level"], "auto", "{s}");
    let c = costs_until(&mut r, "a new day", |c| {
        c["total"]["state"] == "ok" && c["today_usd"] == 0.0
    })
    .await;
    assert_eq!(cents(&c["total_usd"]), 105, "{c}");
    ran(&r, spawn(&r, &planner, &pane, "demo/w3").await).await;
    assert_eq!(r.session(&worker).await.state.as_str(), "live");
    // No new day's notice says the total is spent. The planner wrote no transcript in this
    // story, so the one that may come says the total can't see it.
    let p = r.session(&planner).await;
    let name = p.name.unwrap_or(p.id);
    let notices = budget_notices(&r).await;
    for n in &notices[1..] {
        let text = n["text"].as_str().unwrap_or_default();
        assert!(
            text.starts_with("herd could not count all of today's spend") && text.contains(&name),
            "{notices:?}"
        );
    }
    r.shutdown().await;
}

/// With a budget of $0.50 per item, item a's worker spends $0.60: herd holds item a as a
/// breaker would, withdraws the nudge it had filed for that worker, and says so once. Item
/// b, which spent nothing, keeps its nudge, and the worker that spent the budget runs on.
/// Once the owner lifts the hold herd nudges the worker again, and at the next whole budget,
/// $1.00, it holds the item once more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a50_an_item_past_its_budget_is_held_and_no_other() {
    let (mut r, dir) = rig("[budget]\nitem = 0.5\n", None).await;
    let (planner, pane) = r.planner().await;
    add(&r, &planner, &pane, "a").await;
    add(&r, &planner, &pane, "b").await;
    let wa = ran(&r, spawn(&r, &planner, &pane, "demo/a").await).await;
    let wb = ran(&r, spawn(&r, &planner, &pane, "demo/b").await).await;
    // Both rest past the stuck time: herd files a nudge for each, to wait for the owner.
    r.clock.advance(STUCK + MIN);
    r.until("a nudge for each worker", T, || async {
        nudges(&r, &wa).await.len() == 1 && nudges(&r, &wb).await.len() == 1
    })
    .await;
    // Item a's worker spends 24,000 output tokens of the large model: $0.60.
    let ha = r.session(&wa).await.harness_session_id.unwrap();
    respond(&dir, &ha, 1, 24_000, r.clock.advance(0));
    r.until("item a held", T, || async {
        holds(&r, "demo/a").await == ["budget"]
    })
    .await;
    let na = &nudges(&r, &wa).await[0];
    assert_eq!(
        (na.status.as_str(), na.reason.as_deref()),
        ("dismissed", Some("budget")),
        "{na:?}"
    );
    let nb = &nudges(&r, &wb).await[0];
    assert_eq!(nb.status.as_str(), "suggested", "{nb:?}");
    assert!(holds(&r, "demo/b").await.is_empty());
    let notices = budget_notices(&r).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(
        (&notices[0]["item"], &notices[0]["text"]),
        (
            &json!("demo/a"),
            &json!(
                "demo/a spent $0.60 in all, past $0.50 at its $0.50 [budget] per item. herd \
                 starts, restarts, nudges and wakes nothing for it until you lift its hold on \
                 its panel; sessions already running go on"
            )
        )
    );
    let c = costs_until(&mut r, "item a held on the board", |c| {
        row(c, "items", "item", "demo/a").is_some_and(|i| i["held"] == true)
    })
    .await;
    assert_eq!(cents(&c["item_budget_usd"]), 50, "{c}");
    let a = row(&c, "items", "item", "demo/a").unwrap();
    assert_eq!(
        (cents(&a["total_usd"]), cents(&a["hold_at_usd"])),
        (60, 100),
        "{a}"
    );
    assert_eq!(r.session(&wa).await.state.as_str(), "live");

    // The owner lifts the hold: herd works the item again, and the same whole budget never
    // holds it twice.
    let lifted = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a50_clear_a_00001", "kind": "lit.clear", "params": {"item": "demo/a"}}),
        )
        .await;
    assert_eq!(lifted["result"]["command"]["status"], "done", "{lifted}");
    assert!(holds(&r, "demo/a").await.is_empty());
    stuck_again(&r, &wa).await;
    r.until("a new nudge for item a's worker", T, || async {
        nudges(&r, &wa).await.len() == 2
    })
    .await;
    assert!(holds(&r, "demo/a").await.is_empty());
    assert_eq!(budget_notices(&r).await.len(), 1);

    // Past the next whole budget, $1.00, herd holds it again.
    respond(&dir, &ha, 2, 18_000, r.clock.advance(0));
    r.until("item a held again", T, || async {
        holds(&r, "demo/a").await == ["budget"]
    })
    .await;
    let notices = budget_notices(&r).await;
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(
        notices[1]["text"]
            .as_str()
            .unwrap()
            .starts_with("demo/a spent $1.05 in all, past $1.00 at its $0.50 [budget] per item."),
        "{notices:?}"
    );
    assert_eq!(
        nudges(&r, &wa).await[1].reason.as_deref(),
        Some("budget"),
        "the waiting nudge is withdrawn again"
    );
    assert!(holds(&r, "demo/b").await.is_empty());
    assert_eq!(r.session(&wa).await.state.as_str(), "live");
    r.shutdown().await;
}
