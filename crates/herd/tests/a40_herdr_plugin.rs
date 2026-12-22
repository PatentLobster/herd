//! herd's herdr plugin (`extensions/herdr`, board.md "herd in herdr"), run with Bun the way
//! herdr runs it, against herdd in process and a fake herdr binary. It lists herd's attention
//! order, brings the next agent to the front through the herdr binary herdr names, takes over
//! the focused pane's session as the owner's shell (never as the agent in that pane), and for
//! an approval opens the board and approves nothing itself: only the owner on the web may.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use herd_testkit::{CleanCommand, Output};
use serde_json::{json, Value};

/// Bun, which runs the plugin, from `PATH` or Bun's own folder (developing.md lists it).
fn bun() -> PathBuf {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(h) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(h).join(".bun/bin"));
    }
    dirs.into_iter()
        .map(|d| d.join("bun"))
        .find(|p| p.is_file())
        .expect("a40 runs herd's herdr plugin with Bun: install Bun (docs/guide/developing.md)")
}

/// A fake herdr binary for the plugin: it writes each call's arguments to `calls`, one line
/// a call, and answers an empty result. herdd keeps talking to the fake herdr's socket.
fn fake_herdr_bin(dir: &Path) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let calls = dir.join("herdr.calls");
    let bin = dir.join("herdr");
    std::fs::write(
        &bin,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\necho '{{\"id\":\"a40\",\"result\":{{}}}}'\n",
            calls.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    (bin, calls)
}

fn herdr_calls(calls: &Path) -> Vec<String> {
    std::fs::read_to_string(calls)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Runs the plugin as herdr runs an action: `sh herd.sh MODE` in the plugin's folder, with the
/// herdr binary, the workspace and the focused pane in the environment, and the test's
/// `herd` and Bun on `PATH`.
async fn plugin(r: &Rig, herdr: &Path, focused: Option<&str>, args: &[&str]) -> Output {
    let dir = herd_testkit::workspace_root().join("extensions/herdr");
    let herd = herd_bin();
    let mut c = CleanCommand::new(Path::new("/bin/sh"), &r.home.home)
        .path_prepend(bun().parent().unwrap())
        .path_prepend(herd.parent().unwrap())
        .env("HERDR_BIN_PATH", herdr)
        .env("HERDR_PLUGIN_ID", "herd")
        .env("HERDR_WORKSPACE_ID", "w1")
        .cwd(&dir)
        .timeout(Duration::from_secs(30));
    if let Some(p) = focused {
        c = c.pane(p);
    }
    let mut a = vec!["herd.sh".to_string()];
    a.extend(args.iter().map(|s| s.to_string()));
    tokio::task::spawn_blocking(move || {
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        c.run(&a)
    })
    .await
    .unwrap()
}

/// The plugin's `list --json`: herd's attention order.
async fn order(r: &Rig, herdr: &Path) -> Vec<Value> {
    let out = plugin(r, herdr, None, &["list", "--json"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    json_of(&out).as_array().cloned().unwrap()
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a40_the_plugin_goes_to_the_next_takes_over_as_the_owner_and_leaves_approving_to_the_board()
{
    let mut r = Rig::ready().await;
    let (planner, ppane, worker, wpane, _) = r.worker().await;
    let name = r.session(&worker).await.name.unwrap();
    let (herdr, calls) = fake_herdr_bin(r.scratch.path());

    // The worker asks the owner a question: the next thing that needs the owner.
    let out = r
        .herd(
            Some(&wpane),
            Some(&worker),
            &["ask", "-m", "which database?"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let rows = order(&r, &herdr).await;
    assert_eq!(rows[0]["session"], worker.as_str(), "{rows:?}");
    assert_eq!(rows[0]["kind"], "left", "{rows:?}");
    assert_eq!(rows[0]["agent"], name.as_str(), "{rows:?}");
    assert_eq!(rows[0]["text"], "which database?", "{rows:?}");

    // `next` brings the worker's agent to the front, through the herdr binary herdr named,
    // and says what it waits for.
    let out = plugin(&r, &herdr, Some(&ppane), &["next"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        herdr_calls(&calls),
        [
            format!("agent focus {name}"),
            format!("notification show herd --body {name}: which database?"),
        ]
    );

    // An agent may not hold a session: `herd take-over` with the worker's own pane in the
    // environment is the worker asking, and herdd refuses it.
    let out = r.herd(Some(&wpane), None, &["take-over", &wpane]).await;
    assert_eq!(out.code, 3, "{out:?}");
    // herdr gives the plugin's action that same pane as the focused one. The plugin takes the
    // session over as the owner's shell.
    let out = plugin(&r, &herdr, Some(&wpane), &["take-over"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let s = listed(&mut r, &worker).await;
    assert_eq!(s["guard"]["mode"], "held", "{s}");
    assert_eq!(s["guard"]["by"]["kind"], "local", "{s}");
    assert_eq!(s["guard"]["reason"], "taken over in herdr", "{s}");
    assert!(
        herdr_calls(&calls)
            .last()
            .unwrap()
            .starts_with("notification show herd --body You hold this session"),
        "{:?}",
        herdr_calls(&calls)
    );

    // The planner asks to start another worker: an approval, now at the top.
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "item",
                "add",
                "demo",
                "4",
                "--title",
                "Add the docs",
                "--kind",
                "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r
        .herd(Some(&ppane), Some(&planner), &["--json", "spawn", "demo/4"])
        .await;
    assert_eq!(out.code, 8, "{out:?}");
    let id = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    let rows = order(&r, &herdr).await;
    assert_eq!(rows[0]["key"], format!("command:{id}"), "{rows:?}");
    assert_eq!(rows[0]["kind"], "approve", "{rows:?}");
    assert_eq!(rows[0]["card"]["kind"], "approval", "{rows:?}");

    // `approve` opens the board with a fresh sign-in, where the owner approves it. The plugin
    // approves nothing: the command still waits.
    let out = plugin(&r, &herdr, Some(&ppane), &["approve"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let rx = r.urls.take().expect("the opener's channel");
    let (url, rx) = tokio::task::spawn_blocking(move || {
        let u = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("web.open opened the board");
        (u, rx)
    })
    .await
    .unwrap();
    r.urls = Some(rx);
    assert!(url.contains("/auth#code="), "{url}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.command(&id).await.status.as_str(), "suggested");
}
