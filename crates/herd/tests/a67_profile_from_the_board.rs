//! The owner edits the profile from the board (profile.md section 4, "Editing from the
//! board"; wire.md "Editing the profile"): `profile.read`, `profile.write` and `profile.set`.
//!
//! - Only the owner on the web: a shell on the socket and an agent session are `refused`
//!   (`not_allowed`), and nothing is read or written for them.
//! - Only the three TOML files and the profile's harness manifests, never a path outside.
//! - A write checks the text as herd does when it loads the file: invalid TOML is refused with
//!   its line and column, and nothing is written; `check` answers the same without writing.
//! - A write from a stale `base_hash` is refused with `changed`, and the file is left alone.
//! - `profile.set` changes one key and keeps every comment.
//! - What only tightens applies at once (the approved copy has the new hash); a loosening
//!   waits in an `ack`, herd keeps the old level, and the owner's approve installs it.

mod common;

use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const T: Duration = Duration::from_secs(15);

/// One request on herd's socket, as a shell or an agent's pane sends it.
async fn socket(r: &Rig, method: &str, params: Value, ctx: Option<Value>) -> Value {
    let path = r.d().socket_path().to_path_buf();
    let mut s = tokio::net::UnixStream::connect(path).await.unwrap();
    let mut req = json!({"id": "t1", "method": method, "params": params});
    if let Some(c) = ctx {
        req["ctx"] = c;
    }
    s.write_all(format!("{req}\n").as_bytes()).await.unwrap();
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).await.unwrap();
    serde_json::from_str(&line).unwrap()
}

fn ok(v: &Value, what: &str) -> Value {
    assert!(v.get("result").is_some(), "{what}: {v}");
    v["result"].clone()
}

fn err(v: &Value, what: &str) -> Value {
    assert!(v.get("error").is_some(), "{what} should be refused: {v}");
    v["error"].clone()
}

async fn level(r: &mut Rig, kind: &str) -> String {
    let show = r.rpc("policy.show", json!({})).await;
    show["result"]["levels"][kind]
        .as_str()
        .unwrap_or("")
        .to_string()
}

fn live(r: &Rig) -> String {
    std::fs::read_to_string(r.home.home.profile_dir().join("policy.toml")).unwrap()
}

fn approved(r: &Rig) -> String {
    std::fs::read_to_string(r.home.home.acked_dir().join("policy.toml")).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a67_the_owner_edits_the_profile_from_the_board() {
    let mut r = Rig::ready().await;

    // --- Nobody but the owner on the web.
    let write = json!({"file": "policy.toml", "text": "schema = 0\n", "base_hash": "absent"});
    let set = json!({"file": "policy.toml", "path": ["levels", "session.start"], "value": "auto"});
    let before = live(&r);
    for (m, p) in [
        ("profile.read", json!({"file": "policy.toml"})),
        ("profile.write", write.clone()),
        ("profile.set", set.clone()),
    ] {
        let e = err(&socket(&r, m, p, None).await, m);
        assert_eq!(e["code"], "refused", "{m} from a shell: {e}");
        assert_eq!(e["detail"]["reason"], "not_allowed", "{e}");
    }
    let (sid, pane) = r.planner().await;
    let ctx = json!({"session": sid, "pane": pane});
    for (m, p) in [
        ("profile.read", json!({})),
        ("profile.write", write),
        ("profile.set", set),
    ] {
        let e = err(&socket(&r, m, p, Some(ctx.clone())).await, m);
        assert_eq!(e["code"], "refused", "{m} from a session: {e}");
        assert_eq!(e["detail"]["reason"], "not_allowed", "{e}");
    }
    assert_eq!(live(&r), before, "a refused caller wrote nothing");

    // --- Only the profile's own files.
    for f in [
        "../policy.toml",
        "templates/nudges/ci.txt",
        "state/acked/policy.toml",
        "harness/none.toml",
    ] {
        let e = err(&r.rpc("profile.read", json!({"file": f})).await, f);
        assert_eq!(e["code"], "bad_request", "{f}: {e}");
    }
    let files = ok(
        &r.rpc("profile.read", json!({"file": "harness/claude.toml"}))
            .await,
        "harness",
    );
    assert!(
        files["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "harness/claude.toml"),
        "{files}"
    );

    // --- Read: the text, its hash, its values and each kind's ceiling.
    let rd = ok(
        &r.rpc("profile.read", json!({"file": "policy.toml"})).await,
        "read",
    );
    assert_eq!(rd["text"].as_str().unwrap(), before);
    assert_eq!(rd["hash"], rd["approved_hash"], "{rd}");
    assert_eq!(rd["class"], "unchanged");
    assert_eq!(rd["doc"]["levels"]["session.start"], "click", "{rd}");
    let merge = rd["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kind"] == "merge")
        .unwrap();
    assert_eq!(merge["max"], "click", "{merge}");
    let hash = rd["hash"].as_str().unwrap().to_string();

    // --- Invalid TOML: refused with its line and column, nothing written; check says the same.
    let bad = format!("{before}\n[levels\n");
    let e = err(
        &r.rpc(
            "profile.write",
            json!({"file": "policy.toml", "text": bad, "base_hash": hash}),
        )
        .await,
        "invalid TOML",
    );
    assert_eq!(e["code"], "bad_request", "{e}");
    assert_eq!(e["detail"]["reason"], "invalid", "{e}");
    let first = &e["detail"]["errors"][0];
    let lines = before.lines().count() as u64;
    assert!(first["line"].as_u64().unwrap() >= lines, "{first}");
    assert!(first["column"].as_u64().is_some(), "{first}");
    assert_eq!(live(&r), before);
    let ck = ok(
        &r.rpc(
            "profile.write",
            json!({"file": "policy.toml", "text": bad, "check": true}),
        )
        .await,
        "check",
    );
    assert_eq!(ck["ok"], false, "{ck}");
    assert!(!ck["errors"].as_array().unwrap().is_empty());
    // A key herd does not know is refused the same way, with its line.
    let unknown = format!("{before}\n[nonsense]\nx = 1\n");
    let e = err(
        &r.rpc(
            "profile.write",
            json!({"file": "policy.toml", "text": unknown, "base_hash": hash}),
        )
        .await,
        "unknown table",
    );
    assert_eq!(e["detail"]["reason"], "invalid", "{e}");

    // --- A comment applies at once (it changes nothing herd reads).
    let commented = format!("# The owner's note: keep merges at the click.\n{before}");
    let w = ok(
        &r.rpc(
            "profile.write",
            json!({"file": "policy.toml", "text": commented, "base_hash": hash}),
        )
        .await,
        "comment",
    );
    assert_eq!(w["written"], true, "{w}");
    assert_eq!(w["applied"], true, "{w}");
    assert_eq!(w["waits"], false, "{w}");
    assert_eq!(approved(&r), commented);
    let hash = w["hash"].as_str().unwrap().to_string();

    // --- A stale base hash is a conflict; the file stays.
    let e = err(
        &r.rpc(
            "profile.write",
            json!({"file": "policy.toml", "text": before, "base_hash": rd["hash"]}),
        )
        .await,
        "stale",
    );
    assert_eq!(e["code"], "precondition", "{e}");
    assert_eq!(e["detail"]["reason"], "changed", "{e}");
    assert_eq!(e["detail"]["hash"], hash.as_str(), "{e}");
    assert_eq!(live(&r), commented);

    // --- A tightening through profile.set applies at once, comments kept.
    let t = ok(
        &r.rpc(
            "profile.set",
            json!({"file": "policy.toml", "path": ["levels", "session.start"], "value": "suggest", "base_hash": hash}),
        )
        .await,
        "tighten",
    );
    assert_eq!(t["class"], "tighten", "{t}");
    assert_eq!(t["applied"], true, "{t}");
    assert!(
        live(&r).starts_with("# The owner's note: keep merges at the click.\n"),
        "{}",
        live(&r)
    );
    assert!(
        live(&r).contains("\"session.start\" = \"suggest\""),
        "{}",
        live(&r)
    );
    assert_eq!(approved(&r), live(&r));
    r.until("session.start at suggest", T, || {
        let o = r.owner.clone().unwrap();
        async move {
            let v = tokio::task::spawn_blocking(move || o.rpc("policy.show", json!({})))
                .await
                .unwrap();
            v["result"]["levels"]["session.start"] == "suggest"
        }
    })
    .await;
    let hash = t["hash"].as_str().unwrap().to_string();

    // --- A loosening: the dry run says it waits and writes nothing.
    let loosen = json!({"file": "policy.toml", "path": ["levels", "session.start"], "value": "auto", "base_hash": hash});
    let mut dry = loosen.clone();
    dry["check"] = json!(true);
    let d = ok(&r.rpc("profile.set", dry).await, "dry run");
    assert_eq!(d["ok"], true, "{d}");
    assert_eq!(d["waits"], true, "{d}");
    assert_eq!(d["changes"][0]["waits"], true, "{d}");
    assert!(
        d["diff"]
            .as_str()
            .unwrap()
            .contains("+\"session.start\" = \"auto\""),
        "{d}"
    );
    assert!(
        live(&r).contains("\"session.start\" = \"suggest\""),
        "the dry run wrote nothing"
    );

    // Written, it waits for the owner: herd keeps the approved level.
    let l = ok(&r.rpc("profile.set", loosen).await, "loosen");
    assert_eq!(l["written"], true, "{l}");
    assert_eq!(l["applied"], false, "{l}");
    assert_eq!(l["waits"], true, "{l}");
    let ack = l["ack"].as_str().expect("the ack that waits").to_string();
    assert!(live(&r).contains("\"session.start\" = \"auto\""));
    assert!(approved(&r).contains("\"session.start\" = \"suggest\""));
    assert_eq!(level(&mut r, "session.start").await, "suggest");
    let rd = ok(
        &r.rpc("profile.read", json!({"file": "policy.toml"})).await,
        "read pending",
    );
    assert_eq!(rd["class"], "guarded", "{rd}");
    assert_eq!(rd["pending"]["command"], ack.as_str(), "{rd}");

    // The owner's approve is the approval.
    r.approve(&ack).await;
    r.until("session.start at auto", T, || {
        let o = r.owner.clone().unwrap();
        async move {
            let v = tokio::task::spawn_blocking(move || o.rpc("policy.show", json!({})))
                .await
                .unwrap();
            v["result"]["levels"]["session.start"] == "auto"
        }
    })
    .await;
    assert!(
        approved(&r).starts_with("# The owner's note"),
        "the approved copy keeps the comment"
    );

    // --- Turning a table on and off: [reviews] is a loosening, taking it out tightens.
    let hash = ok(&r.rpc("profile.read", json!({})).await, "read")["hash"].clone();
    let on = ok(
        &r.rpc("profile.set", json!({"file": "policy.toml", "path": ["reviews"], "value": {}, "base_hash": hash, "check": true})).await,
        "reviews on",
    );
    assert_eq!(on["ok"], true, "{on}");
    assert!(on["text"].as_str().unwrap().contains("[reviews]"), "{on}");
}
