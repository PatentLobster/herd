//! The `herdr-probe` binary, run against the fake server only.
//!
//! Every run gets an empty environment plus the variables a test sets, so
//! nothing of the developer's shell (a `HERDR_SOCKET_PATH`, a real `HOME`)
//! reaches the binary.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use herdr_client::fake::FakeHerdr;
use herdr_client::*;
use serde_json::Value;

const READ_ONLY_METHODS: &[&str] = &["ping", PROBE_METHOD, "session.snapshot", "agent.list"];

async fn probe(args: &[&str], env: &[(&str, &str)]) -> Output {
    tokio::process::Command::new(env!("CARGO_BIN_EXE_herdr-probe"))
        .args(args)
        .env_clear()
        .envs(env.iter().copied())
        .kill_on_drop(true)
        .output()
        .await
        .expect("herdr-probe runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn code(output: &Output) -> i32 {
    output.status.code().expect("an exit code")
}

fn path(path: &Path) -> &str {
    path.to_str().expect("utf-8 path")
}

/// A fresh, short directory under the system temp dir, removed on drop.
struct TempHome(PathBuf);

impl TempHome {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hp-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).expect("create temp home");
        Self(dir)
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        // Only ever the directory created above.
        if self.0.starts_with(std::env::temp_dir()) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// A fake with a few tabs, panes and agents, like a small working session.
async fn busy_fake() -> FakeHerdr {
    let fake = FakeHerdr::start().await.unwrap();
    fake.with_model(|model| {
        for (n, status) in [
            AgentStatus::Working,
            AgentStatus::Idle,
            AgentStatus::Blocked,
        ]
        .into_iter()
        .enumerate()
        {
            let (_, pane) = model.add_tab("w1", Some(&format!("item-{n}"))).unwrap();
            model.add_agent(&pane, Some(&format!("worker-{n}")), "claude", status);
        }
    });
    fake
}

fn checks(report: &Value) -> Vec<(String, String)> {
    report["checks"]
        .as_array()
        .expect("checks array")
        .iter()
        .map(|check| {
            (
                check["name"].as_str().unwrap().to_owned(),
                check["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn status_of(report: &Value, name: &str) -> String {
    checks(report)
        .into_iter()
        .find(|(check, _)| check == name)
        .map(|(_, status)| status)
        .unwrap_or_else(|| panic!("no check named {name:?} in {report}"))
}

#[tokio::test]
async fn refuses_to_run_without_a_socket() {
    for args in [
        &[][..],
        &["--write-checks"][..],
        &["--json", "--polls", "3"][..],
    ] {
        let output = probe(args, &[]).await;
        assert_eq!(code(&output), 2, "{args:?}");
        assert!(
            stderr(&output).contains("--socket <path> is required"),
            "{}",
            stderr(&output)
        );
        assert!(stdout(&output).is_empty());
    }
    let output = probe(&["--socket"], &[]).await;
    assert_eq!(code(&output), 2);
    let output = probe(&["--socket", "/tmp/x.sock", "--frobnicate"], &[]).await;
    assert_eq!(code(&output), 2);
    assert!(stderr(&output).contains("unknown argument"));
    let output = probe(&["--help"], &[]).await;
    assert_eq!(code(&output), 0);
    assert!(stdout(&output).contains("--allow-default-session"));
}

#[tokio::test]
async fn refuses_the_default_herdr_socket() {
    let home = TempHome::new();
    let config = home.0.join(".config").join("herdr");
    std::fs::create_dir_all(&config).unwrap();
    let socket = config.join("herdr.sock");
    // A fake stands where the default session's socket would be, to prove
    // that a refused run does not even connect.
    let fake = FakeHerdr::start_at(&socket).await.unwrap();
    let env = [("HOME", path(&home.0))];

    let output = probe(&["--socket", path(&socket)], &env).await;
    assert_eq!(code(&output), 2, "{}", stderr(&output));
    assert!(
        stderr(&output).contains("refusing to probe"),
        "{}",
        stderr(&output)
    );
    assert!(stderr(&output).contains("the default herdr socket"));
    assert!(stderr(&output).contains("--allow-default-session"));
    assert!(fake.requests().is_empty());

    // The same socket through other spellings is refused too.
    let dotted = format!("{}/.config/herdr/../herdr/herdr.sock", path(&home.0));
    let link = home.0.join("link.sock");
    std::os::unix::fs::symlink(&socket, &link).unwrap();
    for spelling in [dotted.as_str(), path(&link)] {
        let output = probe(&["--socket", spelling, "--write-checks"], &env).await;
        assert_eq!(code(&output), 2, "{spelling}: {}", stderr(&output));
    }
    let xdg_dir = home.0.join(".config");
    let xdg = [("XDG_CONFIG_HOME", path(&xdg_dir))];
    let output = probe(&["--socket", path(&socket)], &xdg).await;
    assert_eq!(code(&output), 2);
    assert!(fake.requests().is_empty());

    // With the explicit flag the probe runs.
    let output = probe(
        &[
            "--socket",
            path(&socket),
            "--allow-default-session",
            "--polls",
            "2",
        ],
        &env,
    )
    .await;
    assert_eq!(code(&output), 0, "{}{}", stdout(&output), stderr(&output));
    assert!(!fake.requests().is_empty());
}

#[tokio::test]
async fn refuses_a_default_socket_when_the_environment_does_not_name_it() {
    // The guard must not depend on the probe's HOME: under `env -i`, sudo,
    // launchd or cron it is unset or points somewhere else, while the
    // server's default socket is where it always is.
    let home = TempHome::new();
    for app in ["herdr", "herdr-dev"] {
        let config = home.0.join(".config").join(app);
        std::fs::create_dir_all(&config).unwrap();
        let socket = config.join("herdr.sock");
        // A fake stands at the default path: a refused run must not connect.
        let fake = FakeHerdr::start_at(&socket).await.unwrap();
        let elsewhere = home.0.join("another-home");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let link = home.0.join(format!("{app}-link.sock"));
        std::os::unix::fs::symlink(&socket, &link).unwrap();

        let environments: [&[(&str, &str)]; 3] = [
            // No environment at all.
            &[],
            // A HOME and XDG_CONFIG_HOME that are not the server's.
            &[
                ("HOME", path(&elsewhere)),
                ("XDG_CONFIG_HOME", path(&elsewhere)),
            ],
            // Variables of some other session.
            &[
                ("HERDR_SESSION", "other"),
                ("HERDR_SOCKET_PATH", "/nonexistent/x.sock"),
            ],
        ];
        for env in environments {
            for spelling in [path(&socket), path(&link)] {
                for extra in [&[][..], &["--write-checks"][..]] {
                    let mut args = vec!["--socket", spelling];
                    args.extend_from_slice(extra);
                    let output = probe(&args, env).await;
                    assert_eq!(
                        code(&output),
                        2,
                        "{spelling} with {env:?}: {}{}",
                        stdout(&output),
                        stderr(&output)
                    );
                    assert!(
                        stderr(&output).contains("the place of a default herdr socket"),
                        "{}",
                        stderr(&output)
                    );
                    assert!(stdout(&output).is_empty());
                }
            }
        }
        assert!(fake.requests().is_empty(), "a refused run connected");

        // The explicit flag still allows it.
        let output = probe(
            &[
                "--socket",
                path(&socket),
                "--allow-default-session",
                "--polls",
                "1",
            ],
            &[],
        )
        .await;
        assert_eq!(code(&output), 0, "{}{}", stdout(&output), stderr(&output));
        assert!(!fake.requests().is_empty());
    }
}

#[tokio::test]
async fn refuses_the_session_this_shell_runs_in() {
    let fake = FakeHerdr::start().await.unwrap();
    let socket = path(fake.socket_path()).to_owned();
    // Inside a herdr pane these variables name the surrounding session.
    let output = probe(&["--socket", &socket], &[("HERDR_SOCKET_PATH", &socket)]).await;
    assert_eq!(code(&output), 2);
    assert!(
        stderr(&output).contains("HERDR_SOCKET_PATH"),
        "{}",
        stderr(&output)
    );
    assert!(fake.requests().is_empty());

    let home = TempHome::new();
    let session = home.0.join(".config/herdr/sessions/work");
    std::fs::create_dir_all(&session).unwrap();
    let named = session.join("herdr.sock");
    let named_fake = FakeHerdr::start_at(&named).await.unwrap();
    let env = [("HOME", path(&home.0)), ("HERDR_SESSION", "work")];
    let output = probe(&["--socket", path(&named)], &env).await;
    assert_eq!(code(&output), 2);
    assert!(
        stderr(&output).contains("HERDR_SESSION"),
        "{}",
        stderr(&output)
    );
    assert!(named_fake.requests().is_empty());

    // A named session that is not this shell's session is fine.
    let output = probe(
        &["--socket", path(&named), "--polls", "1"],
        &[("HOME", path(&home.0)), ("HERDR_SESSION", "other")],
    )
    .await;
    assert_eq!(code(&output), 0, "{}{}", stdout(&output), stderr(&output));
}

#[tokio::test]
async fn a_read_only_run_sends_only_read_only_requests() {
    let fake = busy_fake().await;
    let before = fake.with_model(|model| model.snapshot());

    let output = probe(&["--socket", path(fake.socket_path()), "--polls", "7"], &[]).await;
    let text = stdout(&output);
    assert_eq!(code(&output), 0, "{text}{}", stderr(&output));
    assert!(text.contains("ok   ping: herdr 0.9.5"), "{text}");
    assert!(
        text.contains("all 35 methods of this client are supported"),
        "{text}"
    );
    assert!(text.contains("server lists 102 methods"), "{text}");
    assert!(
        text.contains("ok   session.snapshot: 1 workspaces, 4 tabs, 4 panes, 3 agents"),
        "{text}"
    );
    let poll = text
        .lines()
        .find(|line| line.contains("agent.list poll"))
        .expect("poll line");
    for part in [
        "7 polls",
        "mean ",
        "p50 ",
        "p99 ",
        "max ",
        "3 agents",
        "result bytes",
    ] {
        assert!(poll.contains(part), "{poll}");
    }
    for status in ["working", "idle", "blocked"] {
        assert!(poll.contains(status), "{poll}");
    }
    // One line per agent with the fields herdd reads.
    assert!(
        text.contains(
            "agent pane w1:p2 terminal term_2 kind claude status working name worker-0 session -"
        ),
        "{text}"
    );
    let agent_lines = text
        .lines()
        .filter(|line| line.trim_start().starts_with("agent pane "))
        .count();
    assert_eq!(agent_lines, 3);
    let snapshots = text
        .lines()
        .find(|line| line.contains("session.snapshot poll"))
        .unwrap();
    assert!(snapshots.contains("4 panes"), "{snapshots}");
    assert!(text.trim_end().ends_with("0 failed"), "{text}");
    assert!(!text.contains("write checks"));

    // Nothing but read-only requests reached the server.
    let sent: BTreeSet<String> = fake.request_methods().into_iter().collect();
    let allowed: BTreeSet<String> = READ_ONLY_METHODS
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    assert!(sent.is_subset(&allowed), "unexpected requests: {sent:?}");
    for method in fake.request_methods() {
        if let Some(method) = Method::from_wire(&method) {
            assert!(!method.is_mutating(), "{method} is mutating");
        }
    }
    assert_eq!(
        fake.request_methods()
            .iter()
            .filter(|name| *name == "agent.list")
            .count(),
        8,
        "7 timed polls plus one for the result size"
    );
    assert_eq!(fake.with_model(|model| model.snapshot()), before);
}

#[tokio::test]
async fn the_json_report_carries_the_measurements() {
    let fake = busy_fake().await;
    let output = probe(
        &[
            "--socket",
            path(fake.socket_path()),
            "--polls",
            "5",
            "--json",
        ],
        &[],
    )
    .await;
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    let report: Value = serde_json::from_str(stdout(&output).trim()).expect("one JSON document");
    assert_eq!(report["ok"], true);
    assert_eq!(report["version"], "0.9.5");
    assert_eq!(report["protocol"], 22);
    assert_eq!(report["write_checks"], false);
    assert_eq!(report["server_method_count"], 102);
    assert_eq!(report["counts"]["panes"], 4);
    assert_eq!(report["counts"]["agents"], 3);
    let methods = report["methods"].as_object().unwrap();
    assert_eq!(methods.len(), Method::ALL.len());
    assert!(methods.values().all(|state| state == "supported"));
    for poll in ["agent_list_poll", "session_snapshot_poll"] {
        let stats = &report[poll];
        assert_eq!(stats["n"], 5, "{poll}");
        for field in ["mean_ms", "p50_ms", "p99_ms", "min_ms", "max_ms"] {
            let value = stats[field]
                .as_f64()
                .unwrap_or_else(|| panic!("{poll}.{field} is not a number"));
            assert!(value >= 0.0);
        }
        assert!(stats["p99_ms"].as_f64() >= stats["p50_ms"].as_f64());
        assert!(stats["result_bytes"].as_u64().unwrap() > 0);
    }
    assert_eq!(report["agent_list_poll"]["agents"], 3);
    let agents = report["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 3);
    assert_eq!(agents[2]["pane_id"], "w1:p4");
    assert_eq!(agents[2]["terminal_id"], "term_4");
    assert_eq!(agents[2]["agent"], "claude");
    assert_eq!(agents[2]["agent_status"], "blocked");
    assert_eq!(agents[2]["agent_status_known"], true);
    assert_eq!(report["session_snapshot_poll"]["panes"], 4);
    assert_eq!(status_of(&report, "ping"), "pass");
    assert_eq!(status_of(&report, "capability probe"), "pass");
}

#[tokio::test]
async fn write_checks_stay_on_a_scratch_tab_and_clean_up() {
    let fake = busy_fake().await;
    let before = fake.with_model(|model| model.snapshot());
    let existing_tabs: BTreeSet<String> =
        before.tabs.iter().map(|tab| tab.tab_id.clone()).collect();
    let existing_panes: BTreeSet<String> = before
        .panes
        .iter()
        .map(|pane| pane.pane_id.clone())
        .collect();

    let output = probe(
        &[
            "--socket",
            path(fake.socket_path()),
            "--polls",
            "1",
            "--write-checks",
            "--json",
        ],
        &[],
    )
    .await;
    assert_eq!(code(&output), 0, "{}{}", stdout(&output), stderr(&output));
    let report: Value = serde_json::from_str(stdout(&output).trim()).unwrap();
    assert_eq!(report["ok"], true);
    let failed: Vec<_> = checks(&report)
        .into_iter()
        .filter(|(_, status)| status == "fail")
        .collect();
    assert!(failed.is_empty(), "{failed:?}");
    for name in [
        "events.subscribe",
        "tab.create",
        "focus kept",
        "pane.split",
        "layout.export",
        "layout.set_split_ratio",
        "layout.set_split_ratio clamp",
        "layout.set_split_ratio bad path",
        "pane.rename",
        "pane.rename clear",
        "pane.read visible",
        "pane.read recent",
        "tab.move",
        "tab.move back",
        "tab.move out of bounds",
        "pane.swap",
        "pane.resize",
        "pane.move new_tab",
        "pane.move tab",
        "event tab_created",
        "event pane_created",
        "event tab_moved",
        "event layout_updated",
        "event pane_moved",
        "cleanup",
        "tabs restored",
        "event tab_closed",
        "events typed",
    ] {
        assert_eq!(status_of(&report, name), "pass", "{name}");
    }

    // The session is exactly as before.
    assert_eq!(fake.with_model(|model| model.snapshot()), before);

    // Every mutating request addressed something the probe created itself.
    let mut mutating = BTreeSet::new();
    for request in fake.requests() {
        let Some(method) = Method::from_wire(&request.method) else {
            continue;
        };
        if !method.is_mutating() {
            continue;
        }
        mutating.insert(request.method.clone());
        if request.method == "tab.create" {
            assert_eq!(request.params["focus"], false);
            continue;
        }
        for key in ["tab_id", "pane_id", "target_pane_id", "source_pane_id"] {
            for value in [&request.params[key], &request.params["destination"][key]] {
                if let Some(id) = value.as_str() {
                    assert!(
                        !existing_tabs.contains(id) && !existing_panes.contains(id),
                        "{} touched {id}, which existed before the probe: {}",
                        request.method,
                        request.params
                    );
                }
            }
        }
    }
    let expected: BTreeSet<String> = [
        "tab.create",
        "pane.split",
        "layout.set_split_ratio",
        "pane.rename",
        "tab.move",
        "pane.swap",
        "pane.resize",
        "pane.move",
        "tab.close",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    // Nothing was typed, started or shown without the extra flags.
    assert_eq!(mutating, expected);
}

#[tokio::test]
async fn the_extra_checks_type_start_notify_and_recover() {
    let fake = busy_fake().await;
    let before = fake.with_model(|model| model.snapshot());
    // A history of 50 events drained every 100 ms (herdr's interval): the
    // probe's flood of 4000 renames puts a subscriber more than 50 behind.
    fake.set_event_history_limit(Some(50));
    fake.set_drain_interval(Duration::from_millis(100));
    // The test plays herdr's agent detection below, so the start stays
    // pending until it does (the fake's default makes agents ready at once).
    fake.on_agent_start(herdr_client::fake::LaunchPlan {
        delay: Duration::from_secs(600),
        ..Default::default()
    });

    let socket = path(fake.socket_path()).to_owned();
    let run = tokio::spawn(async move {
        probe(
            &[
                "--socket",
                &socket,
                "--polls",
                "1",
                "--write-checks",
                "--input-checks",
                "--notify-check",
                "--agent-check",
                "claude",
                "--agent-prompt",
                "say hello",
                "--events-lost-check",
                "--workspace-move-check",
                "--json",
            ],
            &[],
        )
        .await
    });
    // Play herdr's agent detection: once the probe has started its agent,
    // the agent becomes idle and ready for input.
    let started = async {
        loop {
            let pending = fake
                .with_model(|model| model.snapshot())
                .agents
                .into_iter()
                .find(|agent| agent.launch_pending);
            if let Some(agent) = pending {
                return agent;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let agent = tokio::time::timeout(Duration::from_secs(30), started)
        .await
        .expect("the probe starts an agent");
    assert_eq!(agent.agent.as_deref(), Some("claude"));
    assert!(!before
        .panes
        .iter()
        .any(|pane| pane.pane_id == agent.pane_id));
    fake.set_agent_status(&agent.pane_id, AgentStatus::Idle);

    let output = tokio::time::timeout(Duration::from_secs(60), run)
        .await
        .expect("herdr-probe finishes")
        .unwrap();
    assert_eq!(code(&output), 0, "{}{}", stdout(&output), stderr(&output));
    let report: Value = serde_json::from_str(stdout(&output).trim()).unwrap();
    let failed: Vec<_> = checks(&report)
        .into_iter()
        .filter(|(_, status)| status == "fail")
        .collect();
    assert!(failed.is_empty(), "{failed:?}");
    for name in [
        "pane.send_text/keys/input",
        "pane.report_metadata",
        "agent.start",
        "events.subscribe per pane",
        "agent.list",
        "agent.prompt",
        "event pane.agent_status_changed",
        "notification.show",
        "events_lost",
        "resubscribe after events_lost",
        "pane.move new_workspace",
        "tab.close new workspace",
        "workspaces restored",
        "tabs restored",
        "event tab_closed",
    ] {
        assert_eq!(status_of(&report, name), "pass", "{name}");
    }
    assert_eq!(status_of(&report, "pane.report_agent_session"), "info");

    // What the probe typed went into its scratch pane, which is gone again.
    let after = fake.with_model(|model| model.snapshot());
    assert_eq!(after, before);
    assert_eq!(fake.with_model(|model| model.notifications().len()), 1);
    for request in fake.requests() {
        if [
            "pane.send_text",
            "pane.send_keys",
            "pane.send_input",
            "agent.start",
        ]
        .contains(&request.method.as_str())
        {
            let pane = request.params["pane_id"].as_str().unwrap();
            assert!(
                !before.panes.iter().any(|existing| existing.pane_id == pane),
                "{}",
                request.params
            );
        }
    }
}

#[tokio::test]
async fn the_probe_fallback_names_no_mutating_method() {
    // A server that does not list its methods in the unknown-method error.
    let fake = busy_fake().await;
    let before = fake.with_model(|model| model.snapshot());
    fake.set_unknown_method_style(herdr_client::fake::UnknownMethodStyle::UnknownMethodCode);
    fake.remove_method("pane.read");
    let socket = path(fake.socket_path());

    // Without the flag the probe says so and asks nothing further.
    let output = probe(&["--socket", socket, "--polls", "0"], &[]).await;
    let text = stdout(&output);
    assert_eq!(code(&output), 1, "{text}");
    assert!(
        text.contains("FAIL capability probe") && text.contains("--probe-fallback"),
        "{text}"
    );
    // (The first ping is the probe's check that a server is there at all.)
    assert_eq!(
        fake.request_methods(),
        ["ping", "ping", PROBE_METHOD, "session.snapshot"]
    );
    fake.clear_requests();

    // With the flag it asks about read-only methods only.
    let output = probe(
        &[
            "--socket",
            socket,
            "--polls",
            "0",
            "--probe-fallback",
            "--json",
        ],
        &[],
    )
    .await;
    assert_eq!(code(&output), 0, "{}{}", stdout(&output), stderr(&output));
    let report: Value = serde_json::from_str(stdout(&output).trim()).unwrap();
    assert_eq!(status_of(&report, "capability probe"), "info");
    assert_eq!(report["methods"]["pane.read"], "unsupported");
    assert_eq!(report["methods"]["agent.list"], "supported");
    for method in Method::ALL {
        let state = report["methods"][method.as_str()].as_str().unwrap();
        if method.is_mutating() {
            assert_eq!(state, "unknown", "{method}");
        } else {
            assert_ne!(state, "unknown", "{method}");
        }
    }
    for request in fake.requests() {
        let method = Method::from_wire(&request.method);
        assert!(
            !method.is_some_and(Method::is_mutating),
            "the probe named {}",
            request.method
        );
    }
    assert_eq!(fake.with_model(|model| model.snapshot()), before);
}

#[tokio::test]
async fn an_older_server_is_reported_not_failed() {
    let fake = busy_fake().await;
    let before = fake.with_model(|model| model.snapshot());
    for method in ["tab.move", "pane.move", "layout.set_split_ratio"] {
        fake.remove_method(method);
    }
    let output = probe(
        &[
            "--socket",
            path(fake.socket_path()),
            "--polls",
            "1",
            "--write-checks",
        ],
        &[],
    )
    .await;
    let text = stdout(&output);
    assert_eq!(code(&output), 0, "{text}{}", stderr(&output));
    assert!(
        text.contains("unsupported: [tab.move, pane.move, layout.set_split_ratio]"),
        "{text}"
    );
    for method in ["tab.move", "pane.move new_tab", "layout.set_split_ratio"] {
        assert!(
            text.contains(&format!("info {method}: server does not have this method")),
            "{method}: {text}"
        );
    }
    assert!(text.contains("ok   pane.swap"), "{text}");
    assert!(text.contains("ok   tabs restored"), "{text}");
    assert!(!text.contains("FAIL"), "{text}");
    assert_eq!(fake.with_model(|model| model.snapshot()), before);
}

#[tokio::test]
async fn a_failed_check_sets_the_exit_code() {
    let fake = busy_fake().await;
    // This server ignores the requested ratio.
    let result = fake
        .client()
        .call_raw("layout.export", serde_json::json!({}))
        .await
        .unwrap();
    let wrong = serde_json::json!({
        "type": "layout_split_ratio_set",
        "layout": result["layout"],
    });
    fake.script(
        "layout.set_split_ratio",
        herdr_client::fake::Reply::Result(wrong),
    );
    let output = probe(
        &[
            "--socket",
            path(fake.socket_path()),
            "--polls",
            "1",
            "--write-checks",
        ],
        &[],
    )
    .await;
    let text = stdout(&output);
    assert_eq!(code(&output), 1, "{text}");
    assert!(text.contains("FAIL layout.set_split_ratio"), "{text}");
    // The scratch tab is still closed after a failed check.
    assert!(text.contains("ok   tabs restored"), "{text}");
    assert_eq!(fake.with_model(|model| model.tab_order("w1")).len(), 4);
}

#[tokio::test]
async fn a_row_the_client_cannot_decode_fails_the_snapshot_check() {
    // The client tolerates such a row (it leaves it out); the probe must
    // not: its job is to show that the types fit the server.
    let fake = busy_fake().await;
    let result = fake
        .client()
        .call_raw("session.snapshot", serde_json::json!({}))
        .await
        .unwrap();
    // The probe reads the snapshot once for the check (`--polls 0`).
    fake.script(
        "session.snapshot",
        herdr_client::fake::Reply::Result(serde_json::json!({
            "type": "session_snapshot",
            "snapshot": result["snapshot"].clone(),
        })),
    );
    let mut odd = result["snapshot"].clone();
    odd["panes"][1]["focused"] = serde_json::json!("yes");
    fake.script(
        "session.snapshot",
        herdr_client::fake::Reply::Result(
            serde_json::json!({ "type": "session_snapshot", "snapshot": odd }),
        ),
    );
    let socket = path(fake.socket_path());
    // First run: the untouched snapshot passes.
    let output = probe(&["--socket", socket, "--polls", "0"], &[]).await;
    assert_eq!(code(&output), 0, "{}", stdout(&output));
    // Second run: one pane row has a field of the wrong type.
    let output = probe(&["--socket", socket, "--polls", "0", "--json"], &[]).await;
    assert_eq!(code(&output), 1, "{}", stdout(&output));
    let report: Value = serde_json::from_str(stdout(&output).trim()).unwrap();
    assert_eq!(status_of(&report, "session.snapshot"), "fail");
    assert_eq!(report["counts"]["panes"], 3);
    let skipped = report["skipped_rows"].as_array().unwrap();
    assert_eq!(skipped.len(), 1);
    assert!(
        skipped[0].as_str().unwrap().starts_with("panes[1]: "),
        "{skipped:?}"
    );
}

#[tokio::test]
async fn no_server_is_exit_code_3() {
    let mut fake = FakeHerdr::start().await.unwrap();
    let socket = path(fake.socket_path()).to_owned();
    fake.stop().await;
    let output = probe(&["--socket", &socket, "--write-checks"], &[]).await;
    assert_eq!(code(&output), 3);
    assert!(
        stderr(&output).contains("cannot reach a herdr server"),
        "{}",
        stderr(&output)
    );
}

#[tokio::test]
async fn watch_follows_events_and_resubscribes() {
    let fake = busy_fake().await;
    let socket = path(fake.socket_path()).to_owned();
    let run = tokio::spawn(async move {
        probe(
            &[
                "--socket",
                &socket,
                "--polls",
                "0",
                "--watch-seconds",
                "2",
                "--json",
            ],
            &[],
        )
        .await
    });
    let soon = Duration::from_secs(20);
    tokio::time::timeout(soon, fake.wait_for_subscribers(1))
        .await
        .expect("the probe subscribes");
    fake.client().tab_rename("w1:t1", "watched").await.unwrap();
    // The subscription is lost; the probe subscribes again by itself.
    while fake.send_events_lost() == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let resubscribed = async {
        loop {
            let subscribes = fake
                .request_methods()
                .iter()
                .filter(|method| *method == "events.subscribe")
                .count();
            if subscribes >= 2 && fake.subscriber_count() == 1 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(soon, resubscribed)
        .await
        .expect("the probe resubscribes");
    fake.client().tab_rename("w1:t1", "again").await.unwrap();

    let output = tokio::time::timeout(soon, run)
        .await
        .expect("herdr-probe finishes")
        .unwrap();
    assert_eq!(code(&output), 0, "{}{}", stdout(&output), stderr(&output));
    let report: Value = serde_json::from_str(stdout(&output).trim()).unwrap();
    assert_eq!(status_of(&report, "watch"), "pass");
    assert_eq!(report["watch"]["subscribed"], 2);
    assert_eq!(report["watch"]["lost"], 1);
    assert_eq!(report["watch"]["events"], 2);
    assert_eq!(
        report["watch"]["event_names"],
        serde_json::json!(["tab_renamed"])
    );
    // Watching only subscribes: no mutating request came from the probe.
    for request in fake.requests() {
        if request.method == "tab.rename" {
            continue; // sent by this test
        }
        let method = Method::from_wire(&request.method);
        assert!(
            !method.is_some_and(Method::is_mutating),
            "{}",
            request.method
        );
    }
}
