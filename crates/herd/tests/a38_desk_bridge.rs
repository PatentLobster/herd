//! The desk bridge (cli.md section 6, profile.md sections 2 and 5): what an assistant of the
//! owner's can read of herd, with nothing to write with; each notice given to a program the
//! owner names in `[notices]`, off until the owner approves it; and the desk brief beside the
//! digest. On the fake herdr with herdd in process. The notice program is a script in the
//! test's own folder: nothing leaves the test.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::*;
use herd_protocol::{format_ms, EventKind};
use herd_store::model::{EventDraft, Origin, Subject};
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(15);
const MIN: i64 = 60_000;

/// The notice program: appends its standard input as one line to `out`, after sleeping 30 s
/// when the notice says "slow".
fn program(dir: &Path, out: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let p = bin.join("to-inbox.sh");
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\nin=$(cat)\ncase \"$in\" in *slow*) sleep 30 ;; esac\nprintf '%s\\n' \"$in\" >> '{}'\n",
            out.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// What the program was given, one notice per entry.
fn given(out: &Path) -> Vec<Value> {
    std::fs::read_to_string(out)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect()
}

/// A started rig with its profile approved, whose example profile `edit` changes.
async fn rig(
    edit: impl FnOnce(herd_testkit::ProfileBuilder) -> herd_testkit::ProfileBuilder,
) -> Rig {
    let fake = herdr_client::fake::FakeHerdr::start().await.unwrap();
    fake.on_agent_start(ready_plan());
    fake.on_agent_prompt(turn_plan());
    let mut r = Rig::prepared_profile(fake, |b| {
        edit(b.set("policy.toml", "levels.\"session.start\"", "click".into()))
    })
    .await;
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    r
}

/// Raises a notice as herdd does.
async fn raise(r: &Rig, text: &str, subject: Subject) {
    let text = text.to_string();
    r.d()
        .store()
        .write(Origin::herdd(), move |tx| {
            tx.append_event(
                EventDraft::new(EventKind::NoticeRaised)
                    .subject(subject)
                    .field("kind", "test")
                    .field("text", text),
            )
            .map(drop)
        })
        .await
        .unwrap();
}

async fn ticks(r: &Rig) {
    tokio::time::sleep(r.timings.rules_tick * 5).await;
}

/// herdd's place for the notice program, once it has one.
async fn place(r: &Rig) -> Option<String> {
    r.d()
        .store()
        .read(|v| v.consumer("herdd:notices"))
        .await
        .unwrap()
        .map(|c| format!("{}:{}", c.epoch, c.seq))
}

async fn pending(r: &mut Rig) -> Vec<Value> {
    let show = r.rpc("policy.show", json!({})).await;
    show["result"]["pending"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

async fn notices_of_kind(r: &Rig, kind: &str) -> Vec<Value> {
    r.events()
        .await
        .into_iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == kind)
        .collect()
}

fn profile_toml(r: &Rig) -> PathBuf {
    r.home.home.profile_dir().join("profile.toml")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a38_the_board_and_the_notices_carry_the_bridge_schema() {
    let mut r = rig(|b| b).await;
    // The board: version 1, and every field cli.md section 6 lists.
    let out = r.herd(None, None, &["--json", "board"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let board = json_of(&out);
    assert_eq!(board["schema"], 1, "{board}");
    for key in [
        "cursor",
        "profile",
        "paused",
        "away_until",
        "sections",
        "plans",
        "unseen",
    ] {
        assert!(board.get(key).is_some(), "board has no {key}: {board}");
    }
    for section in ["needs_you", "notices"] {
        assert!(board["sections"][section].is_array(), "{board}");
    }
    let from = board["cursor"].as_str().unwrap().to_string();
    // From the newest event by default: nothing yet, and the cursor to go on from.
    let out = r.herd(None, None, &["notices"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.starts_with("next: "), "{out:?}");
    assert_eq!(out.stdout.lines().count(), 1, "{out:?}");

    raise(&r, "the first", Subject::none()).await;
    raise(
        &r,
        "the second",
        Subject {
            plan: Some("demo".into()),
            item: Some("demo/3b".into()),
            ..Default::default()
        },
    )
    .await;
    let out = r
        .herd(None, None, &["--json", "notices", "--since", &from])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["schema"], 1, "{v}");
    let list = v["notices"].as_array().unwrap();
    let ours: Vec<&Value> = list.iter().filter(|n| n["kind"] == "test").collect();
    assert_eq!(ours.len(), 2, "{v}");
    for n in &ours {
        for key in [
            "schema", "id", "cursor", "at", "profile", "kind", "text", "plan", "item", "session",
        ] {
            assert!(n.get(key).is_some(), "a notice has no {key}: {n}");
        }
        assert_eq!(n["schema"], 1);
        assert_eq!(n["profile"], "example");
        assert!(
            herd_protocol::parse_ms(n["at"].as_str().unwrap()).is_ok(),
            "{n}"
        );
    }
    assert_eq!(ours[0]["text"], "the first");
    assert_eq!(ours[0]["plan"], Value::Null);
    assert_eq!(ours[1]["text"], "the second");
    assert_eq!(ours[1]["plan"], "demo");
    assert_eq!(ours[1]["item"], "demo/3b");
    assert_eq!(ours[1]["session"], Value::Null);
    assert_ne!(ours[0]["id"], ours[1]["id"]);
    let next = v["next"].as_str().unwrap().to_string();
    assert_eq!(next, list.last().unwrap()["cursor"].as_str().unwrap());
    // Only notices: no other kind of event comes through.
    assert!(
        list.iter().all(|n| n["schema"] == 1 && n["kind"] != ""),
        "{v}"
    );

    // One notice per line, the same shape, and the cursor on stderr.
    let out = r
        .herd(None, None, &["--jsonl", "notices", "--since", &from])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let lines: Vec<Value> = out
        .stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines, *list);
    assert!(out.stderr.contains(&format!("next: {next}")), "{out:?}");
    // In text, one line each, and the cursor last.
    let out = r.herd(None, None, &["notices", "--since", &from]).await;
    assert!(out.stdout.contains(" test the first\n"), "{out:?}");
    assert!(
        out.stdout.contains(" test [demo demo/3b] the second\n"),
        "{out:?}"
    );
    assert!(out.stdout.ends_with(&format!("next: {next}\n")), "{out:?}");
    // From where it stopped: nothing new.
    let out = r
        .herd(None, None, &["--json", "notices", "--since", &next])
        .await;
    assert_eq!(json_of(&out)["notices"], json!([]), "{out:?}");
    // A cursor from another epoch is a gap: exit 9, and where to go on from.
    let out = r
        .herd(None, None, &["notices", "--since", "ffffffff:1"])
        .await;
    assert_eq!(out.code, 9, "{out:?}");
    assert!(out.stderr.contains("continue from:"), "{out:?}");

    // Followed: each notice as it is raised, until herdd goes away.
    let follow = r.herd_bg(
        None,
        None,
        &["--jsonl", "notices", "--since", &next, "--follow"],
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    raise(&r, "the third", Subject::none()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    r.shutdown().await;
    let out = follow.await.unwrap();
    assert_eq!(out.code, 4, "{out:?}");
    let streamed: Vec<Value> = out
        .stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(streamed.len(), 1, "{out:?}");
    assert_eq!(streamed[0]["text"], "the third");
    assert_eq!(streamed[0]["schema"], 1);
    assert!(
        out.stderr.contains(&format!(
            "next: {}",
            streamed[0]["cursor"].as_str().unwrap()
        )),
        "{out:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a38_the_bridge_has_no_write_path() {
    let mut r = rig(|b| b).await;
    let (sid, pane) = r.planner().await;
    raise(&r, "something happened", Subject::none()).await;
    let store = r.d().store().clone();
    let consumers = |names: Vec<String>| {
        let store = store.clone();
        async move {
            store
                .read(move |v| {
                    names
                        .iter()
                        .map(|n| v.consumer(n).map(|c| c.map(|c| (c.epoch, c.seq))))
                        .collect::<Result<Vec<_>, _>>()
                })
                .await
                .unwrap()
        }
    };
    let names: Vec<String> = ["inbox", "local:default", sid.as_str(), "herdd:notices"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let before = consumers(names.clone()).await;
    let head = r.d().store().head();
    let commands = r
        .d()
        .store()
        .read(|v| v.commands(&Default::default()))
        .await
        .unwrap()
        .len();
    // Every way to read the bridge, from a shell and from a session's pane.
    for (p, s) in [(None, None), (Some(pane.as_str()), Some(sid.as_str()))] {
        for args in [
            &["--json", "board"][..],
            &["--json", "notices", "--all"],
            &["--jsonl", "notices", "--all"],
            &["notices", "--all", "--limit", "1"],
            &["notices"],
        ] {
            let out = r.herd(p, s, args).await;
            assert_eq!(out.code, 0, "{args:?}: {out:?}");
        }
        // Nothing that would move a cursor or pick other events is taken.
        for args in [
            &["notices", "--ack", "b4e10c55:1"][..],
            &["notices", "--consumer", "local:assistant"],
            &["notices", "--kinds", "item.*"],
            &["notices", "--all", "--since", "0"],
            &["notices", "mark-seen"],
        ] {
            let out = r.herd(p, s, args).await;
            assert_eq!(out.code, 2, "{args:?}: {out:?}");
            assert!(out.stderr.contains("usage: herd notices"), "{out:?}");
        }
    }
    // No saved cursor moved, no command was filed, and the readers left no event.
    assert_eq!(consumers(names).await, before);
    let after = r
        .d()
        .store()
        .read(|v| v.commands(&Default::default()))
        .await
        .unwrap()
        .len();
    assert_eq!(after, commands);
    let since: Vec<_> = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.seq > head.seq)
        .filter(|e| e.actor_kind == "local" || e.actor_kind == "session")
        .collect();
    assert!(since.is_empty(), "{since:?}");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a38_the_notice_program_is_off_until_approved_and_gets_each_notice_once() {
    let mut r = rig(|b| b).await;
    let out = r.scratch.path().join("inbox.jsonl");
    let prog = program(r.scratch.path(), &out);
    let log = r.home.home.log_dir().join("notices.log");
    // Off by default: nothing is run, and herdd keeps no place.
    raise(&r, "while off", Subject::none()).await;
    ticks(&r).await;
    assert!(given(&out).is_empty());
    assert!(!log.exists());
    assert_eq!(place(&r).await, None);

    // Naming the program is a loosening: it waits for the owner, and nothing goes out.
    let file = profile_toml(&r);
    let text = std::fs::read_to_string(&file).unwrap();
    let on = text.replace(
        "[notices]\nargv = []\n",
        &format!("[notices]\nargv = [\"{}\"]\n", prog.display()),
    );
    assert_ne!(on, text);
    std::fs::write(&file, &on).unwrap();
    r.until("the approval waits", T, || async {
        let show = r
            .d()
            .store()
            .read(|v| v.commands(&Default::default()))
            .await;
        show.unwrap()
            .iter()
            .any(|c| c.kind == "ack" && c.status.as_str() == "suggested")
    })
    .await;
    raise(&r, "while waiting", Subject::none()).await;
    ticks(&r).await;
    assert!(given(&out).is_empty());
    assert_eq!(place(&r).await, None);

    // Approved: from then on, each notice once, oldest first, in the bridge's shape.
    r.ack_all().await;
    r.until("herdd takes its place", T, || async {
        place(&r).await.is_some()
    })
    .await;
    raise(&r, "one", Subject::none()).await;
    raise(
        &r,
        "two",
        Subject {
            plan: Some("demo".into()),
            ..Default::default()
        },
    )
    .await;
    r.until("both given", T, || async { given(&out).len() == 2 })
        .await;
    ticks(&r).await;
    let got = given(&out);
    assert_eq!(got.len(), 2, "each notice once: {got:?}");
    assert_eq!(got[0]["text"], "one");
    assert_eq!(got[1]["text"], "two");
    assert_eq!(got[1]["plan"], "demo");
    for n in &got {
        assert_eq!(n["schema"], 1);
        assert_eq!(n["kind"], "test");
    }
    // The same notice, as the bridge reads it.
    let read = r.herd(None, None, &["--json", "notices", "--all"]).await;
    let listed = json_of(&read)["notices"].as_array().cloned().unwrap();
    assert!(
        listed.contains(&got[0]) && listed.contains(&got[1]),
        "{listed:?}"
    );
    let shown = std::fs::read_to_string(&log).unwrap();
    assert!(
        shown.contains(&format!("notice {}", got[0]["id"].as_str().unwrap())),
        "{shown}"
    );

    // A restart gives nothing again.
    r.shutdown().await;
    r.start().await;
    r.wait_connected().await;
    ticks(&r).await;
    assert_eq!(given(&out).len(), 2);

    // Taking the program out applies at once: no approval, and nothing more goes out.
    std::fs::write(&file, &text).unwrap();
    r.until("the profile is installed", T, || async {
        r.events().await.iter().any(|e| {
            let p = e.payload.to_value();
            e.kind == "policy.tightened"
                && p["detail"]["file"] == "profile.toml"
                && p["detail"]["class"] == "tighten"
        })
    })
    .await;
    assert_eq!(pending(&mut r).await, Vec::<Value>::new());
    raise(&r, "after off", Subject::none()).await;
    ticks(&r).await;
    assert_eq!(given(&out).len(), 2);
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a38_a_slow_notice_program_never_blocks_herd() {
    let scratch = herd_testkit::test_dir();
    let out = scratch.path().join("inbox.jsonl");
    let prog = program(scratch.path(), &out);
    let p = prog.display().to_string();
    let mut r = rig(|b| {
        b.set("profile.toml", "notices.argv", vec![p.clone()].into())
            .set("profile.toml", "notices.timeout_s", 1i64.into())
    })
    .await;
    r.until("herdd takes its place", T, || async {
        place(&r).await.is_some()
    })
    .await;
    raise(&r, "slow one", Subject::none()).await;
    raise(&r, "slow two", Subject::none()).await;
    raise(&r, "after them", Subject::none()).await;
    // herd answers while the program runs.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let t0 = Instant::now();
    let board = r.herd(None, None, &["--json", "board"]).await;
    assert_eq!(board.code, 0, "{board:?}");
    assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
    let paused = r.herd(None, None, &["pause", "--reason", "a test"]).await;
    assert_eq!(paused.code, 0, "{paused:?}");
    // Each slow run is killed at its timeout, the next notice still goes out, and the owner
    // hears of it once.
    r.until("the next notice", T, || async { !given(&out).is_empty() })
        .await;
    let got = given(&out);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0]["text"], "after them");
    let said = notices_of_kind(&r, "notices").await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0]["text"]
            .as_str()
            .unwrap()
            .contains("killed after 1 s (timeout_s)"),
        "{said:?}"
    );
    // herd's notice about the program is never given to it.
    ticks(&r).await;
    assert_eq!(given(&out).len(), 1);
    // Paused, herd acts on nothing, and the notices still go out.
    raise(&r, "while paused", Subject::none()).await;
    r.until("the notice while paused", T, || async {
        given(&out).len() == 2
    })
    .await;
    assert_eq!(given(&out)[1]["text"], "while paused");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a38_the_desk_brief_is_the_template_with_the_digest_in_it() {
    let at_ms = herd_store::inject::Clock::now_ms(&herd_store::inject::SystemClock) + 2 * MIN;
    let hhmm = format_ms(at_ms)[11..16].to_string();
    let r = rig(|b| b.set("profile.toml", "digest.at", hhmm.clone().into())).await;
    let digest = r.home.home.generated_dir().join("digest.md");
    let brief = r.home.home.generated_dir().join("brief.md");
    r.clock.advance(2 * MIN);
    r.until("the brief", T, || async { brief.exists() }).await;
    let d = std::fs::read_to_string(&digest).unwrap();
    let b = std::fs::read_to_string(&brief).unwrap();
    let day = d
        .lines()
        .nth(1)
        .and_then(|l| l.strip_prefix("# herd digest, "))
        .unwrap();
    // herd's own header, then the profile's template with the digest in it.
    let first = b.lines().next().unwrap();
    assert!(first.starts_with("<!-- herd generated file"), "{b}");
    assert!(first.contains("the desk brief"), "{b}");
    assert!(b.contains(&format!("\n# Desk brief, {day}\n")), "{b}");
    let body = d.split_once(&format!("# herd digest, {day}\n")).unwrap().1;
    assert!(b.contains(body.trim_matches('\n')), "{b}");
    assert!(b.contains("## Needs you"), "{b}");
    assert!(
        b.contains(&format!("The digest itself is at {}.", digest.display())),
        "{b}"
    );
    assert!(b.contains("## What your connectors know"), "{b}");
    // The digest's own header and title stay in the digest.
    assert!(!b.contains("# herd digest,"), "{b}");
    assert_eq!(b.matches("<!-- herd generated file").count(), 1, "{b}");
    r.until("its event", T, || async {
        r.events().await.iter().any(|e| {
            let p = e.payload.to_value();
            e.kind == "file.written" && p["what"] == "brief"
        })
    })
    .await;
}
