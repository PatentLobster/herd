//! A profile from before herd took `[phone]` out (profile.md section 2, "`[notices]`"): on the
//! fake herdr with herdd in process. The profile still has a `[phone]` table with a server, a
//! topic and a tailnet listen address. It loads and is acknowledged as it is, herd ignores
//! the table, and herdd raises one notice per start that says to delete it. Deleting it
//! applies at once, and the next start says nothing.

mod common;

use std::time::Duration;

use common::*;
use serde_json::json;

const T: Duration = Duration::from_secs(15);

/// The `profile` notices that name `[phone]`.
async fn phone_notices(r: &Rig) -> Vec<String> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == "profile")
        .filter_map(|p| p["text"].as_str().map(str::to_string))
        .filter(|t| t.contains("[phone]"))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a72_an_old_phone_table_loads_is_ignored_and_herd_says_once_per_start_to_delete_it() {
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        b.set("policy.toml", "levels.\"session.start\"", "click".into())
            .set(
                "profile.toml",
                "phone.server",
                "https://ntfy.example.org".into(),
            )
            .set("profile.toml", "phone.topic", "herd-cards-0123".into())
            .set(
                "profile.toml",
                "phone.listen",
                "100.101.102.103:4850".into(),
            )
            .set("profile.toml", "phone.full_text", true.into())
    })
    .await;
    let pfile = r.home.home.profile_dir().join("profile.toml");
    let old = std::fs::read_to_string(&pfile).unwrap();
    assert!(old.contains("[phone]"), "{old}");

    // It loads and is acknowledged as it is: no error, and one notice that says what to do.
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let loaded = r
        .events()
        .await
        .into_iter()
        .find(|e| e.kind == "config.loaded")
        .unwrap()
        .payload
        .to_value();
    assert_eq!(loaded["errors"], json!([]), "{loaded}");
    r.until("the notice", T, || async {
        !phone_notices(&r).await.is_empty()
    })
    .await;
    let said = phone_notices(&r).await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].starts_with("profile.toml: herd no longer has [phone]"),
        "{said:?}"
    );
    assert!(said[0].contains("delete the table"), "{said:?}");
    assert!(said[0].contains("[notices]"), "{said:?}");

    // herd ignores the table: nothing about a phone on the board.
    let b = r.rpc("board.get", json!({})).await;
    assert!(b["result"].get("phone").is_none(), "{b}");
    tokio::time::sleep(r.timings.rules_tick * 4).await;
    assert_eq!(phone_notices(&r).await.len(), 1, "once while herdd runs");

    // Each start says it once more.
    r.shutdown().await;
    r.start().await;
    r.until("the notice again", T, || async {
        phone_notices(&r).await.len() == 2
    })
    .await;

    // Deleting the table applies at once: nothing waits for the owner, and the next start
    // says nothing.
    let cut = old.find("[phone]").unwrap();
    let rest = &old[cut + "[phone]".len()..];
    let end = rest
        .find("\n[")
        .map_or(old.len(), |i| cut + "[phone]".len() + i + 1);
    let new = format!("{}{}", &old[..cut], &old[end..]);
    assert!(!new.contains("[phone]") && !new.contains("ntfy"), "{new}");
    std::fs::write(&pfile, &new).unwrap();
    let acked = r.home.home.acked_dir().join("profile.toml");
    r.until("the change installed", T, || async {
        std::fs::read_to_string(&acked).is_ok_and(|a| a == new)
    })
    .await;
    let show = r.rpc("policy.show", json!({})).await;
    assert_eq!(show["result"]["pending"], json!([]), "{show}");
    r.shutdown().await;
    r.start().await;
    r.wait_connected().await;
    tokio::time::sleep(r.timings.rules_tick * 4).await;
    assert_eq!(
        phone_notices(&r).await.len(),
        2,
        "nothing more once it is gone"
    );
    r.shutdown().await;
}
