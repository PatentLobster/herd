//! The owner's change from the board is kept apart from a change that already waits for the
//! owner's approve (profile.md section 4, "Editing from the board"; wire.md `profile.set`).
//!
//! - An agent's loosening waits in policy.toml. The owner turns auto-merge off in a lane from
//!   the board: the dry run says the owner's change applies at once (`yours`) and names the
//!   agent's change as already waiting, not from this change (`already_waiting`). Every change
//!   of the whole file waits with it, the tightening included, since herd installs a file whole.
//! - Saved, the owner's change applies at once: the approved copy has it and nothing of the
//!   agent's, herd runs on it (the lane no longer merges by itself), and the approved copy is
//!   still one herd vouches for. The agent's change still waits, in a new `ack`.
//! - A change of the owner's to what the waiting change touches can't be told apart from it:
//!   `yours` is null, it waits with the rest, and the approved copy stays as it was.
//! - A loosening of the owner's while another file waits: `yours` waits, nothing else waits in
//!   the same file, and the one `ack` lists both files.
//! - A `profile.set` write names the hash it starts from, as `profile.write` does.

mod common;

use std::time::Duration;

use common::*;
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);

fn ok(v: &Value, what: &str) -> Value {
    assert!(v.get("result").is_some(), "{what}: {v}");
    v["result"].clone()
}

fn live(r: &Rig, f: &str) -> String {
    std::fs::read_to_string(r.home.home.profile_dir().join(f)).unwrap()
}

fn approved(r: &Rig, f: &str) -> String {
    std::fs::read_to_string(r.home.home.acked_dir().join(f)).unwrap()
}

async fn hash(r: &mut Rig, f: &str) -> Value {
    ok(&r.rpc("profile.read", json!({"file": f})).await, "read")["hash"].clone()
}

fn words(v: &Value) -> String {
    v["changes"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|c| c["what"].as_array().unwrap().clone())
        .map(|w| w.as_str().unwrap().to_string())
        .collect::<Vec<_>>()
        .join("; ")
}

/// The ack that lists `file` once the watcher filed it: (its id, the files it lists).
async fn waiting(r: &mut Rig, file: &str) -> (String, Vec<String>) {
    let deadline = std::time::Instant::now() + T;
    loop {
        let show = r.rpc("policy.show", json!({})).await;
        let pending = show["result"]["pending"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let hit = pending
            .iter()
            .find(|p| p["file"] == file && p["command"].is_string());
        if let Some(p) = hit {
            let id = p["command"].as_str().unwrap().to_string();
            let files = pending
                .iter()
                .filter(|x| x["command"] == id.as_str())
                .map(|x| x["file"].as_str().unwrap().to_string())
                .collect();
            return (id, files);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{file} never waited: {show}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a75_the_owners_change_is_kept_apart_from_one_that_already_waits() {
    // The example profile with a lane that merges by itself while it is dark, approved.
    let mut r = Rig::prepared().await;
    let pfile = r.home.home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pfile).unwrap();
    std::fs::write(
        &pfile,
        format!(
            "{text}\n[[lane]]\nname = \"docs\"\nmatch = {{ repo = \"example-org/docs\" }}\n\
             dark = {{ \"pr.merge\" = \"auto\", \"nudge.ci\" = \"auto\" }}\nmax_hours = 8\n"
        ),
    )
    .unwrap();
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let before = approved(&r, "policy.toml");

    // --- An agent's loosening waits: a repository merged directly.
    let agents = format!("{before}\n[merge]\ndirect = [\"example-org/app\"]\n");
    std::fs::write(&pfile, &agents).unwrap();
    let (first_ack, _) = waiting(&mut r, "policy.toml").await;

    // --- The owner turns auto-merge off in lane docs: the dry run keeps the two apart.
    let h = hash(&mut r, "policy.toml").await;
    let off = json!({"file": "policy.toml", "path": ["lane", "docs", "dark", "pr.merge"],
                     "value": null, "base_hash": h});
    let mut dry = off.clone();
    dry["check"] = json!(true);
    let d = ok(&r.rpc("profile.set", dry).await, "dry run");
    assert_eq!(d["ok"], true, "{d}");
    // The file as a whole still waits, and so does every change in it.
    assert_eq!(d["waits"], true, "{d}");
    let changes = d["changes"].as_array().unwrap();
    assert!(changes.len() >= 2, "{d}");
    assert!(
        changes.iter().all(|c| c["waits"] == true),
        "nothing in a file that waits applies at once: {d}"
    );
    assert!(
        changes.iter().any(|c| c["loosens"] == false),
        "the tightening doesn't loosen: {d}"
    );
    // The owner's own change applies at once.
    let y = &d["yours"];
    assert_eq!(y["class"], "tighten", "{d}");
    assert_eq!(y["waits"], false, "{d}");
    assert!(words(y).contains("docs"), "{d}");
    assert!(
        !words(y).contains("merge.direct") && !y["diff"].as_str().unwrap().contains("direct"),
        "{d}"
    );
    // The agent's change is named apart: it waits, and this change didn't make it.
    let w = &d["already_waiting"];
    assert_eq!(w["waits"], true, "{d}");
    assert!(
        w["diff"]
            .as_str()
            .unwrap()
            .contains("+direct = [\"example-org/app\"]"),
        "{d}"
    );
    assert!(!w["diff"].as_str().unwrap().contains("pr.merge"), "{d}");
    assert_eq!(live(&r, "policy.toml"), agents, "the dry run wrote nothing");

    // --- Saved: the owner's change applies at once, the agent's still waits.
    let s = ok(&r.rpc("profile.set", off).await, "save");
    assert_eq!(s["written"], true, "{s}");
    assert_eq!(s["applied"], false, "the whole file still waits: {s}");
    assert_eq!(s["yours"]["applied"], true, "{s}");
    let a = approved(&r, "policy.toml");
    assert!(
        !a.contains("\"pr.merge\" = \"auto\""),
        "the approved copy has the change: {a}"
    );
    assert!(!a.contains("[merge]"), "and nothing of the agent's: {a}");
    let l = live(&r, "policy.toml");
    assert!(
        l.contains("direct = [\"example-org/app\"]") && !l.contains("\"pr.merge\" = \"auto\""),
        "{l}"
    );
    r.until("lane docs no longer merges by itself", T, || {
        let o = r.owner.clone().unwrap();
        async move {
            let v = tokio::task::spawn_blocking(move || o.rpc("policy.show", json!({})))
                .await
                .unwrap();
            let docs = &v["result"]["lanes"][0];
            docs["name"] == "docs"
                && docs["dark"]["nudge.ci"] == "auto"
                && docs["dark"].get("pr.merge").is_none()
        }
    })
    .await;
    // herd vouches for the copy it runs on: its own install, recorded over the recorded copy.
    let ah = ok(
        &r.rpc("profile.read", json!({"file": "policy.toml"})).await,
        "read",
    )["approved_hash"]
        .clone();
    let events = r.events().await;
    assert!(
        events.iter().any(|e| e.kind == "policy.tightened"
            && e.actor_kind == "herdd"
            && e.payload.to_value()["detail"]["content_hash"] == ah),
        "herdd's install is recorded"
    );
    assert!(
        !events.iter().any(|e| e.kind == "notice.raised"
            && e.payload.to_value()["text"]
                .as_str()
                .is_some_and(|t| t.contains("not one the owner acknowledged"))),
        "the approved copy is still one herd trusts"
    );
    // The agent's change waits in a new ack, with the file as it is now.
    let ack = s["ack"]
        .as_str()
        .expect("the agent's change still waits")
        .to_string();
    assert_ne!(ack, first_ack, "the ack was filed again for the new copy");
    assert_eq!(r.command(&first_ack).await.status.as_str(), "dismissed");
    r.approve(&ack).await;
    r.until("the agent's change approved", T, || {
        let path = r.home.home.acked_dir().join("policy.toml");
        let want = live(&r, "policy.toml");
        async move { std::fs::read_to_string(path).unwrap() == want }
    })
    .await;

    // --- A write names the hash it starts from; a dry run may leave it out.
    let set = json!({"file": "policy.toml", "path": ["reviews"], "value": {}});
    let e = r.rpc("profile.set", set.clone()).await;
    assert_eq!(e["error"]["code"], "bad_request", "{e}");
    assert_eq!(e["error"]["detail"]["param"], "base_hash", "{e}");
    assert!(
        !live(&r, "policy.toml").contains("[reviews]"),
        "nothing written"
    );
    let mut dry = set.clone();
    dry["check"] = json!(true);
    ok(
        &r.rpc("profile.set", dry).await,
        "a dry run without base_hash",
    );

    // --- A loosening of the owner's while rules.toml waits: one ack lists both files, and
    // nothing else waits in policy.toml.
    let rules = r.home.home.profile_dir().join("rules.toml");
    let rtext = std::fs::read_to_string(&rules).unwrap();
    std::fs::write(&rules, format!("# An agent's note.\n{rtext}")).unwrap();
    waiting(&mut r, "rules.toml").await;
    let mut on = set.clone();
    on["base_hash"] = hash(&mut r, "policy.toml").await;
    let s = ok(&r.rpc("profile.set", on).await, "reviews on");
    assert_eq!(s["yours"]["waits"], true, "{s}");
    assert_eq!(s["yours"]["applied"], false, "{s}");
    assert!(s["already_waiting"].is_null(), "{s}");
    let (ack, mut files) = waiting(&mut r, "policy.toml").await;
    files.sort();
    assert_eq!(files, vec!["policy.toml", "rules.toml"]);
    assert_eq!(s["ack"], ack.as_str(), "{s}");
    r.approve(&ack).await;
    r.until("both approved", T, || {
        let path = r.home.home.acked_dir().join("rules.toml");
        async move {
            std::fs::read_to_string(path)
                .unwrap()
                .starts_with("# An agent's note.")
        }
    })
    .await;

    // --- What the waiting change touches can't be told apart from it: an agent's new lane,
    // and the owner's hours for it. Nothing of either goes to the approved copy.
    let base = approved(&r, "policy.toml");
    std::fs::write(
        &pfile,
        format!("{base}\n[[lane]]\nname = \"web\"\nmatch = {{ repo = \"example-org/web\" }}\nmax_hours = 8\n"),
    )
    .unwrap();
    waiting(&mut r, "policy.toml").await;
    let h = hash(&mut r, "policy.toml").await;
    let s = ok(
        &r.rpc(
            "profile.set",
            json!({"file": "policy.toml", "path": ["lane", "web", "max_hours"], "value": 2, "base_hash": h}),
        )
        .await,
        "hours of the agent's lane",
    );
    assert!(s["yours"].is_null(), "{s}");
    assert_eq!(s["waits"], true, "{s}");
    assert!(
        s["already_waiting"]["diff"]
            .as_str()
            .unwrap()
            .contains("name = \"web\""),
        "{s}"
    );
    assert!(s["ack"].is_string(), "{s}");
    assert!(live(&r, "policy.toml").contains("max_hours = 2"));
    assert_eq!(approved(&r, "policy.toml"), base, "the approved copy stays");
}
