//! The hook dialects. Claude: payloads (shaped like captured Claude Code payloads, with
//! placeholder values), the SessionStart answer, the plugin files. Pi: the
//! payloads herd's own extension sends and the per-session files.

use std::path::Path;

use herd_profile::harness::dialect::{
    claude_plugin_files, parse, parse_gate, parse_stop, parse_wait, pi_extension_files,
    session_start_output, stop_block_output, wait_output, GateAsk, HookReport, StopAsk, WaitOutput,
    CLAUDE_WAIT_OWN_S, CLAUDE_WAIT_TIMEOUT_S, PI_EXTENSION,
};
use herd_profile::harness::{ArgvError, Deliver, Manifest, Manifests};
use herd_protocol::{BlockedKind, PermMode};
use serde_json::{json, Value};

#[test]
fn permission_request_is_blocked() {
    let ms = Manifests::builtin();
    let claude = ms.get("claude").unwrap();
    let payload = json!({
        "session_id": "0b5c1d2e-3f40-4a5b-8c6d-7e8f90a1b2c3",
        "transcript_path": "/home/user/.claude-data/projects/x/0b5c1d2e.jsonl",
        "cwd": "/home/user/repos/app",
        "hook_event_name": "PermissionRequest",
        "permission_mode": "default",
        "tool_name": "Bash",
        "tool_input": {"command": "touch b.txt", "description": "Create empty file b.txt"},
        "permission_suggestions": [{"type": "setMode", "mode": "acceptEdits", "destination": "session"}]
    });
    let r = parse(claude, "blocked", &payload).unwrap();
    assert_eq!(
        r,
        HookReport {
            event: "blocked".into(),
            harness_session: Some("0b5c1d2e-3f40-4a5b-8c6d-7e8f90a1b2c3".into()),
            source: None,
            blocked_kind: Some(BlockedKind::Permission),
            tool: Some("Bash".into()),
            perm: Some("default".into()),
            transcript: Some("/home/user/.claude-data/projects/x/0b5c1d2e.jsonl".into()),
            text: None,
            error: None,
        }
    );
    assert_eq!(
        claude.map_perm(r.perm.as_deref().unwrap()),
        Some(PermMode::Ask)
    );
    // The event must match the native one.
    assert_eq!(parse(claude, "session-start", &payload), None);
}

#[test]
fn session_start_reports_id_and_source() {
    let ms = Manifests::builtin();
    let claude = ms.get("claude").unwrap();
    let payload = json!({
        "session_id": "0b5c1d2e-3f40-4a5b-8c6d-7e8f90a1b2c3",
        "transcript_path": "/home/user/t.jsonl",
        "hook_event_name": "SessionStart",
        "source": "resume",
        "model": "example-model"
    });
    for arg in ["session-start", "session_start"] {
        let r = parse(claude, arg, &payload).unwrap();
        assert_eq!(r.event, "session_start");
        assert_eq!(r.source.as_deref(), Some("resume"));
        assert_eq!(r.blocked_kind, None);
        assert_eq!(r.tool, None);
        assert_eq!(r.perm, None);
    }
    // An unknown native event, an unknown herd event, a non-object: nothing.
    assert_eq!(
        parse(claude, "blocked", &json!({"hook_event_name": "Stop"})),
        None
    );
    assert_eq!(parse(claude, "turn-end", &payload), None);
    assert!(parse(claude, "session-start", &json!(7)).is_some_and(|r| r.harness_session.is_none()));
    // Dialect none (Codex): no hook payload is read. Pi reads only its own native names.
    assert_eq!(
        parse(ms.get("codex").unwrap(), "session-start", &payload),
        None
    );
    assert_eq!(
        parse(ms.get("pi").unwrap(), "session-start", &payload),
        None
    );
    assert_eq!(parse(claude, "turn-failed", &payload), None);
}

#[test]
fn claude_stop_failure_reports_the_error() {
    // Claude Code's `StopFailure` (a turn that ended on an API error), as its hooks reference
    // shows it: herd reads the error's name and the line the conversation shows. herd's
    // plugin registers it only for the usage-limit errors.
    let ms = Manifests::builtin();
    let claude = ms.get("claude").unwrap();
    let payload = json!({
        "session_id": "0b5c1d2e-3f40-4a5b-8c6d-7e8f90a1b2c3",
        "transcript_path": "/home/user/t.jsonl",
        "cwd": "/home/user/repos/app",
        "hook_event_name": "StopFailure",
        "error": "rate_limit",
        "error_details": "429 Too Many Requests",
        "last_assistant_message": "API Error: Rate limit reached"
    });
    for arg in ["turn-failed", "turn_failed"] {
        let r = parse(claude, arg, &payload).unwrap();
        assert_eq!(r.event, "turn_failed");
        assert_eq!(r.error.as_deref(), Some("rate_limit"));
        assert_eq!(r.text.as_deref(), Some("API Error: Rate limit reached"));
        assert_eq!(
            r.harness_session.as_deref(),
            Some("0b5c1d2e-3f40-4a5b-8c6d-7e8f90a1b2c3")
        );
        assert_eq!(r.blocked_kind, None);
    }
    // The event must match the native one.
    assert_eq!(parse(claude, "blocked", &payload), None);
    let on = claude.hook_on("StopFailure").unwrap();
    assert_eq!(on.match_, "rate_limit|billing_error");
}

#[test]
fn pi_extension_payloads() {
    let ms = Manifests::builtin();
    let pi = ms.get("pi").unwrap();
    let start = json!({"hook_event_name": "session_start", "session_id": "pi-sess-1",
        "source": "resume", "transcript_path": "/s/2026-11-29T10-00-00-000Z_pi-sess-1.jsonl"});
    let r = parse(pi, "session-start", &start).unwrap();
    assert_eq!(r.event, "session_start");
    assert_eq!(r.harness_session.as_deref(), Some("pi-sess-1"));
    assert_eq!(r.source.as_deref(), Some("resume"));
    assert!(r.transcript.unwrap().ends_with("_pi-sess-1.jsonl"));
    // The gate's dialog is a permission, any other dialog a question; both carry the title.
    let gate = json!({"hook_event_name": "tool_call", "session_id": "pi-sess-1",
        "tool_name": "bash", "text": "herd gate: allow bash? touch a.txt"});
    let r = parse(pi, "blocked", &gate).unwrap();
    assert_eq!(r.blocked_kind, Some(BlockedKind::Permission));
    assert_eq!(r.tool.as_deref(), Some("bash"));
    assert_eq!(
        r.text.as_deref(),
        Some("herd gate: allow bash? touch a.txt")
    );
    let other = json!({"hook_event_name": "ui_prompt_start", "session_id": "pi-sess-1", "text": "Overwrite?"});
    assert_eq!(
        parse(pi, "blocked", &other).unwrap().blocked_kind,
        Some(BlockedKind::Question)
    );
    // A failed model call and the next run.
    let failed = json!({"hook_event_name": "agent_settled", "session_id": "pi-sess-1",
        "text": "OpenAI API error (400)"});
    for arg in ["turn-failed", "turn_failed"] {
        let r = parse(pi, arg, &failed).unwrap();
        assert_eq!(r.event, "turn_failed");
        assert_eq!(r.text.as_deref(), Some("OpenAI API error (400)"));
        assert_eq!(r.harness_session.as_deref(), Some("pi-sess-1"));
    }
    assert_eq!(
        parse(pi, "turn-start", &failed).unwrap().event,
        "turn_start"
    );
    assert_eq!(parse(pi, "turn-end", &failed), None);
}

#[test]
fn pi_gate_payloads() {
    let ms = Manifests::builtin();
    let pi = ms.get("pi").unwrap();
    let p = json!({"session_id": "pi-sess-1", "tool_name": "bash", "gate": "ask", "builtin": true, "parent": false});
    assert_eq!(
        parse_gate(pi, &p),
        Some(GateAsk {
            tool: "bash".into(),
            gate: "ask".into(),
            harness_session: Some("pi-sess-1".into()),
            builtin: true,
            parent: false,
        })
    );
    // No tool or no mode: no question; another dialect: none.
    assert_eq!(parse_gate(pi, &json!({"gate": "ask"})), None);
    assert_eq!(parse_gate(pi, &json!({"tool_name": "bash"})), None);
    assert_eq!(parse_gate(ms.get("claude").unwrap(), &p), None);
    // `builtin` must be the boolean true.
    let q = json!({"tool_name": "read", "gate": "reviewed", "builtin": "true"});
    assert!(!parse_gate(pi, &q).unwrap().builtin);
}

#[test]
fn pi_files_are_the_shipped_extension_and_the_absolute_binary() {
    let files = pi_extension_files(Path::new("/home/user/bin dir/herd"), Deliver::Keys).unwrap();
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["herd.ts", "herd.json"]);
    let shipped =
        std::fs::read_to_string(herd_testkit::workspace_root().join("extensions/pi/herd.ts"))
            .unwrap();
    assert_eq!(files[0].1, shipped);
    assert_eq!(PI_EXTENSION, shipped);
    let j: Value = serde_json::from_str(&files[1].1).unwrap();
    assert_eq!(
        j,
        json!({"herd": "/home/user/bin dir/herd", "deliver": "keys"})
    );
    // With hook delivery herd.json tells the extension to run herd's waiter.
    let hook = pi_extension_files(Path::new("/home/user/bin/herd"), Deliver::Hook).unwrap();
    let j: Value = serde_json::from_str(&hook[1].1).unwrap();
    assert_eq!(j, json!({"herd": "/home/user/bin/herd", "deliver": "hook"}));
    for bad in ["herd", "bin/herd"] {
        assert!(matches!(
            pi_extension_files(Path::new(bad), Deliver::Hook),
            Err(ArgvError::BadValue { .. })
        ));
    }
    // What the extension promises, in its own words: every tool, fail closed, its own count.
    for needle in [
        "pi.on(\"tool_call\"",
        "herd did not answer; refused",
        "[\"Deny\", \"Allow\"]",
        "deliverAs: \"steer\"",
        "if (!herdSession) return;",
        "\"herdr:blocked\"",
        "[\"hook\", harness, \"wait\"]",
        "pi.sendUserMessage?.(text, { deliverAs: \"followUp\" })",
    ] {
        assert!(shipped.contains(needle), "the extension lost {needle}");
    }
}

#[test]
fn session_start_output_is_claudes_json_form() {
    let ms = Manifests::builtin();
    let out = session_start_output(ms.get("claude").unwrap(), "primer\n\ncontract \"text\"");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        v,
        json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": "primer\n\ncontract \"text\""}})
    );
    assert_eq!(
        session_start_output(ms.get("codex").unwrap(), "plain"),
        "plain"
    );
}

#[test]
fn plugin_files_hold_the_absolute_quoted_path() {
    let files = claude_plugin_files(Path::new("/home/user/bin dir/herd"), Deliver::Keys).unwrap();
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, [".claude-plugin/plugin.json", "hooks/hooks.json"]);
    let plugin: Value = serde_json::from_str(&files[0].1).unwrap();
    assert_eq!(plugin["name"], "herd");
    let hooks: Value = serde_json::from_str(&files[1].1).unwrap();
    let cmd = |ev: &str| {
        hooks["hooks"][ev][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(
        cmd("SessionStart"),
        "\"/home/user/bin dir/herd\" hook claude session-start"
    );
    assert_eq!(
        cmd("PermissionRequest"),
        "\"/home/user/bin dir/herd\" hook claude blocked"
    );
    assert_eq!(
        cmd("StopFailure"),
        "\"/home/user/bin dir/herd\" hook claude turn-failed"
    );
    // A failed turn reaches herd only for a usage limit, the manifest's matcher.
    assert_eq!(
        hooks["hooks"]["StopFailure"][0]["matcher"],
        "rate_limit|billing_error"
    );
    assert_eq!(
        hooks["hooks"]["SessionStart"][0]["hooks"][0]["type"],
        "command"
    );
    assert_eq!(hooks["hooks"].as_object().unwrap().len(), 3);
    for bad in [
        "herd",
        "bin/herd",
        "/home/user/$HOME/herd",
        "/home/user/`x`/herd",
        "/home/user/a\"b/herd",
        "/home/user/a\\b/herd",
        "/home/user/a\nb/herd",
    ] {
        assert!(
            matches!(
                claude_plugin_files(Path::new(bad), Deliver::Hook),
                Err(ArgvError::BadValue { .. })
            ),
            "{bad:?} must be refused"
        );
    }
}

#[test]
fn with_hook_delivery_the_plugin_registers_the_stop_hook_and_the_waiter() {
    let files = claude_plugin_files(Path::new("/home/user/bin/herd"), Deliver::Hook).unwrap();
    let hooks: Value = serde_json::from_str(&files[1].1).unwrap();
    assert_eq!(hooks["hooks"].as_object().unwrap().len(), 4);
    let stop = &hooks["hooks"]["Stop"][0];
    assert!(stop.get("matcher").is_none(), "Stop takes no matcher");
    // The stop hook runs at the end of every turn and may block the stop with a message.
    assert_eq!(
        stop["hooks"][0],
        json!({"type": "command", "command": "\"/home/user/bin/herd\" hook claude stop"})
    );
    // The waiter runs in the background; its exit 2 wakes the resting session.
    assert_eq!(
        stop["hooks"][1],
        json!({"type": "command", "command": "\"/home/user/bin/herd\" hook claude wait",
               "asyncRewake": true, "timeout": CLAUDE_WAIT_TIMEOUT_S})
    );
    const { assert!(CLAUDE_WAIT_OWN_S < CLAUDE_WAIT_TIMEOUT_S) };
    // Without it, nothing is registered on Stop.
    let keys = claude_plugin_files(Path::new("/home/user/bin/herd"), Deliver::Keys).unwrap();
    let hooks: Value = serde_json::from_str(&keys[1].1).unwrap();
    assert!(hooks["hooks"].get("Stop").is_none());
}

#[test]
fn a_stop_payload_and_the_block_answer() {
    let ms = Manifests::builtin();
    let claude = ms.get("claude").unwrap();
    // Shaped like the Stop input of Claude Code's hooks reference.
    let payload = json!({
        "session_id": "0b5c1d2e-3f40-4a5b-8c6d-7e8f90a1b2c3",
        "transcript_path": "/home/user/.claude/projects/x/t.jsonl",
        "cwd": "/home/user/app",
        "permission_mode": "default",
        "hook_event_name": "Stop",
        "stop_hook_active": false,
        "last_assistant_message": "Done.",
        "background_tasks": [],
        "session_crons": []
    });
    assert_eq!(
        parse_stop(claude, &payload),
        Some(StopAsk {
            harness_session: Some("0b5c1d2e-3f40-4a5b-8c6d-7e8f90a1b2c3".into()),
            stop_hook_active: false,
        })
    );
    let mut again = payload.clone();
    again["stop_hook_active"] = json!(true);
    assert!(parse_stop(claude, &again).unwrap().stop_hook_active);
    let mut other = payload.clone();
    other["hook_event_name"] = json!("SessionStart");
    assert_eq!(parse_stop(claude, &other), None);
    assert_eq!(parse_stop(ms.get("codex").unwrap(), &payload), None);
    let out: Value = serde_json::from_str(&stop_block_output("Run the tests \"again\".")).unwrap();
    assert_eq!(
        out,
        json!({"decision": "block", "reason": "Run the tests \"again\"."})
    );
}

#[test]
fn only_claude_and_pi_manifests_may_deliver_by_hook() {
    for id in ["claude", "pi"] {
        let text = herd_profile::harness::builtin_text(id).unwrap();
        assert_eq!(
            Manifest::parse(id, text).unwrap().wake.deliver,
            Deliver::Hook,
            "{id}"
        );
    }
    for id in ["codex", "cursor"] {
        let text = herd_profile::harness::builtin_text(id).unwrap();
        assert_eq!(
            Manifest::parse(id, text).unwrap().wake.deliver,
            Deliver::Keys,
            "{id}"
        );
        assert!(
            text.contains("\ndeliver = \"keys\""),
            "{id} says it is typed"
        );
        let hooked = text.replace("\ndeliver = \"keys\"", "\ndeliver = \"hook\"");
        let errs = Manifest::parse(id, &hooked).unwrap_err();
        assert!(
            format!("{errs:?}").contains("wake.deliver"),
            "{id}: {errs:?}"
        );
    }
}

#[test]
fn pis_waiter_payload_and_what_the_waiter_writes() {
    let ms = Manifests::builtin();
    let (claude, pi) = (ms.get("claude").unwrap(), ms.get("pi").unwrap());
    // What herd's Pi extension sends: the event and Pi's own session id.
    let payload = json!({"hook_event_name": "wait", "session_id": "pi-sess-1"});
    assert_eq!(
        parse_wait(pi, &payload),
        Some(StopAsk {
            harness_session: Some("pi-sess-1".into()),
            stop_hook_active: false,
        })
    );
    assert_eq!(
        parse_wait(pi, &json!({})),
        Some(StopAsk {
            harness_session: None,
            stop_hook_active: false,
        })
    );
    assert_eq!(
        parse_wait(pi, &json!({"hook_event_name": "tool_call"})),
        None
    );
    // Pi has no stop hook, and Codex and Cursor no waiter.
    assert_eq!(parse_stop(pi, &payload), None);
    for id in ["codex", "cursor"] {
        assert_eq!(parse_wait(ms.get(id).unwrap(), &payload), None, "{id}");
        assert_eq!(wait_output(ms.get(id).unwrap(), "x"), None, "{id}");
    }
    // Claude's waiter reads the Stop payload.
    let stop =
        json!({"session_id": "0b5c1d2e", "hook_event_name": "Stop", "stop_hook_active": true});
    assert_eq!(parse_wait(claude, &stop), parse_stop(claude, &stop));
    assert_eq!(parse_wait(claude, &payload), None);

    // The acknowledgement each harness takes: Claude wakes on exit 2 with the text on stderr;
    // the Pi extension reads one JSON line on stdout from a waiter that exits 0.
    let text = "Use the \"staging\" config.\nThen run the tests.";
    assert_eq!(
        wait_output(claude, text),
        Some(WaitOutput {
            stdout: String::new(),
            stderr: format!("{text}\n"),
            code: 2,
        })
    );
    let out = wait_output(pi, text).unwrap();
    assert_eq!((out.stderr.as_str(), out.code), ("", 0));
    assert_eq!(out.stdout.lines().count(), 1, "one line: {:?}", out.stdout);
    let v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(v, json!({"text": text}));
}
