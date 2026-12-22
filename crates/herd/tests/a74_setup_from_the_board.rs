//! The owner sets herd up from the board's Get started (profile.md section 4, "Editing from
//! the board"; wire.md `profile.set`): a first lane added as one `[[lane]]` table, several keys
//! changed as one change with `sets`, and a lane deleted.
//!
//! - `profile.set` with a path that ends at a lane's name adds the whole `[[lane]]`; it waits for
//!   the owner's approve, and once approved `policy.show` lists the lane.
//! - `sets` changes several keys as one change: one dry run, one write, one ack.
//! - Deleting the last lane only tightens and applies at once.
//! - `path` and `sets` together, or no key at all, are refused and write nothing.
//! - What the owner read or hid on the board (What's new by its version, Home's Get started
//!   card) is kept in herd's board settings (`settings.set {seen}`), not in the browser.

mod common;

use std::time::Duration;

use common::*;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);

fn ok(v: &Value, what: &str) -> Value {
    assert!(v.get("result").is_some(), "{what}: {v}");
    v["result"].clone()
}

fn live(r: &Rig) -> String {
    std::fs::read_to_string(r.home.home.profile_dir().join("policy.toml")).unwrap()
}

async fn hash(r: &mut Rig) -> Value {
    ok(
        &r.rpc("profile.read", json!({"file": "policy.toml"})).await,
        "read",
    )["hash"]
        .clone()
}

async fn lanes(r: &Rig) -> Vec<String> {
    let o = r.owner.clone().unwrap();
    let v = tokio::task::spawn_blocking(move || o.rpc("policy.show", json!({})))
        .await
        .unwrap();
    v["result"]["lanes"]
        .as_array()
        .map(|l| {
            l.iter()
                .filter_map(|x| x["name"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a74_the_owner_sets_herd_up_from_the_board() {
    let mut r = Rig::ready().await;
    assert!(
        lanes(&r).await.is_empty(),
        "the example profile has no lane"
    );

    // --- A first lane, as the board's form sends it: the dry run says it waits.
    let lane = json!({
        "match": {"repo": "example-org/docs"},
        "dim": {"nudge.continue": "click"},
        "dark": {"nudge.continue": "auto", "nudge.ci": "auto"},
        "max_hours": 8,
        "shadow": true,
    });
    let h = hash(&mut r).await;
    let first = live(&r);
    let add =
        json!({"file": "policy.toml", "path": ["lane", "docs"], "value": lane, "base_hash": h});
    let mut dry = add.clone();
    dry["check"] = json!(true);
    let d = ok(&r.rpc("profile.set", dry).await, "dry run of a new lane");
    assert_eq!(d["ok"], true, "{d}");
    assert_eq!(d["waits"], true, "a new lane loosens: {d}");
    assert!(
        d["text"]
            .as_str()
            .unwrap()
            .contains("[[lane]]\nname = \"docs\""),
        "{d}"
    );
    assert!(
        !live(&r).contains("name = \"docs\""),
        "the dry run wrote nothing"
    );

    let w = ok(&r.rpc("profile.set", add).await, "a new lane");
    assert_eq!(w["written"], true, "{w}");
    assert_eq!(w["applied"], false, "{w}");
    let ack = w["ack"].as_str().expect("the ack that waits").to_string();
    assert!(
        live(&r).starts_with(first.trim_end()),
        "the rest of the file stays as it was"
    );
    assert!(
        lanes(&r).await.is_empty(),
        "herd runs on the approved copy until the approve"
    );
    r.approve(&ack).await;
    r.until("lane docs in policy.show", T, || {
        let o = r.owner.clone().unwrap();
        async move {
            let v = tokio::task::spawn_blocking(move || o.rpc("policy.show", json!({})))
                .await
                .unwrap();
            v["result"]["lanes"][0]["name"] == "docs"
        }
    })
    .await;

    // --- Several keys as one change: reviews and dispatch, one dry run, one ack.
    let h = hash(&mut r).await;
    let sets = json!({"file": "policy.toml", "base_hash": h, "sets": [
        {"path": ["reviews", "rounds"], "value": 2},
        {"path": ["dispatch", "max_workers"], "value": 2},
    ]});
    let mut dry = sets.clone();
    dry["check"] = json!(true);
    let d = ok(&r.rpc("profile.set", dry).await, "dry run of sets");
    assert_eq!(d["waits"], true, "{d}");
    let text = d["text"].as_str().unwrap();
    assert!(text.contains("[reviews]\nrounds = 2"), "{text}");
    assert!(text.contains("[dispatch]\nmax_workers = 2"), "{text}");
    assert_eq!(d["sets"].as_array().map(Vec::len), Some(2), "{d}");
    let w = ok(&r.rpc("profile.set", sets).await, "sets");
    let ack = w["ack"].as_str().expect("one ack for both").to_string();
    r.approve(&ack).await;

    // --- Refused: path and sets together, sets empty. Nothing is written.
    let h = hash(&mut r).await;
    let before = live(&r);
    for bad in [
        json!({"file": "policy.toml", "base_hash": h, "path": ["reviews"], "sets": [{"path": ["cleanup"], "value": {}}]}),
        json!({"file": "policy.toml", "base_hash": h, "sets": []}),
        json!({"file": "policy.toml", "base_hash": h}),
    ] {
        let v = r.rpc("profile.set", bad.clone()).await;
        assert_eq!(v["error"]["code"], "bad_request", "{bad} -> {v}");
    }
    assert_eq!(live(&r), before);

    // --- Deleting the last lane tightens: it applies at once.
    let del = ok(
        &r.rpc(
            "profile.set",
            json!({"file": "policy.toml", "path": ["lane", "docs"], "value": null, "base_hash": h}),
        )
        .await,
        "delete the lane",
    );
    assert_eq!(del["applied"], true, "{del}");
    assert!(!live(&r).contains("name = \"docs\""), "{}", live(&r));
    r.until("no lane in policy.show", T, || {
        let o = r.owner.clone().unwrap();
        async move {
            let v = tokio::task::spawn_blocking(move || o.rpc("policy.show", json!({})))
                .await
                .unwrap();
            v["result"]["lanes"].as_array().is_none_or(|l| l.is_empty())
        }
    })
    .await;

    // --- What the owner has seen: kept by herd, read back, a bad version refused.
    let got = ok(&r.rpc("settings.get", json!({})).await, "settings.get");
    assert_eq!(
        got["seen"],
        json!({"whats_new": null, "setup_hidden": false}),
        "{got}"
    );
    let set = ok(
        &r.rpc(
            "settings.set",
            json!({"seen": {"whats_new": "2026-12-w9", "setup_hidden": true}}),
        )
        .await,
        "settings.set seen",
    );
    assert_eq!(set["seen"]["whats_new"], "2026-12-w9", "{set}");
    let got = ok(
        &r.rpc("settings.get", json!({})).await,
        "settings.get again",
    );
    assert_eq!(got["seen"]["setup_hidden"], true, "{got}");
    assert!(got["hidden"].as_array().is_some(), "{got}");
    let bad = r
        .rpc("settings.set", json!({"seen": {"whats_new": "two\nlines"}}))
        .await;
    assert_eq!(bad["error"]["code"], "bad_request", "{bad}");
    let bad = r.rpc("settings.set", json!({"seen": {"other": 1}})).await;
    assert_eq!(bad["error"]["code"], "bad_request", "{bad}");
}
