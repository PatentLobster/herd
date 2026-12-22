//! `herd hook <harness> <event>` (cli.md section 5, rules H1 to H11): never slows a session
//! down or stops it. 150 ms of herd's own time, fail open, exit 0 always, one log line per
//! failure. `gate` (herd's Pi extension, H10) prints herdd's decision; printing nothing makes
//! the extension refuse the tool call, so a failure there is closed, not open. `stop` (Claude
//! Code) and `wait` (Claude Code and herd's Pi extension, H11) carry herd's messages: `stop`
//! may block a stop with one, and `wait` runs in the background and hands the resting
//! session one: Claude's exits 2 with it, Pi's prints it for the extension.

use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use herd_profile::harness::{dialect, Manifests};
use herd_profile::template::parse_contract_header;
use herd_protocol::types::{
    SessionDeliverParams, SessionDeliverResult, SessionGateParams, SessionGateResult,
    SessionReportParams, WhoamiResult,
};
use herd_protocol::{methods, Home, Request, Response};

use crate::{client, ctx};

/// H1: herd's own time budget.
pub const BUDGET: Duration = Duration::from_millis(150);
/// H11: the stop hook's budget. It may carry a message, which herd counts as delivered once
/// written to the hook, so it waits longer for herdd's answer than the other hooks.
pub const STOP_BUDGET: Duration = Duration::from_secs(1);
/// H11: how long herd's waiter waits before it asks again when herdd does not answer (a
/// restart, say).
const WAIT_RETRY: Duration = Duration::from_secs(5);
const STDIN_LIMIT: usize = 256 * 1024;
const LOG_CAP: u64 = 1 << 20;
const ID_CHANGING: &[&str] = &["resume", "clear", "compact", "fork", "new"];

fn log(home: Option<&Home>, start: Instant, harness: &str, event: &str, why: &str) {
    let Some(home) = home else { return };
    let path = home.hook_log();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if std::fs::metadata(&path)
        .map(|m| m.len() > LOG_CAP)
        .unwrap_or(false)
    {
        let _ = std::fs::remove_file(&path);
    }
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    let line = format!(
        "{} hook {harness} {event} elapsed_ms={elapsed:.1} {why}\n",
        herd_protocol::format_ms(now_ms())
    );
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn left(start: Instant) -> Duration {
    BUDGET.saturating_sub(start.elapsed())
}

/// Reads stdin on a helper thread, within the budget.
fn read_stdin(start: Instant) -> Option<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let r = std::io::stdin()
            .take(STDIN_LIMIT as u64 + 1)
            .read_to_end(&mut buf);
        let _ = tx.send(r.map(|_| buf));
    });
    match rx.recv_timeout(left(start).saturating_sub(Duration::from_millis(60))) {
        Ok(Ok(b)) if b.len() <= STDIN_LIMIT => Some(b),
        _ => None,
    }
}

/// Runs the hook; always exit 0. `start` is taken first thing by the caller.
pub fn run(start: Instant, home: Option<Home>, harness: &str, event: &str) -> u8 {
    let home_ref = home.as_ref();
    let fail = |why: &str| {
        log(home_ref, start, harness, event, why);
        0
    };
    let Some(home) = home_ref else {
        return 0;
    };
    let herd_event = match event {
        "session-start" => "session_start",
        "blocked" => "blocked",
        "turn-failed" => "turn_failed",
        "turn-start" => "turn_start",
        "gate" => "gate",
        "stop" => "stop",
        "wait" => "wait",
        _ => return fail("unknown event"),
    };
    let manifests = Manifests::with_dir(&home.acked_dir().join("harness"))
        .unwrap_or_else(|_| Manifests::builtin());
    let Some(manifest) = manifests.get(harness).cloned() else {
        return fail("unknown harness");
    };
    let Some(stdin) = read_stdin(start) else {
        return fail("stdin unreadable or too long");
    };
    let payload: serde_json::Value = match serde_json::from_slice(&stdin) {
        Ok(v) => v,
        Err(_) => return fail("stdin is not JSON"),
    };
    // H4: only for herd sessions.
    let c = ctx::from_env_in(Some(home));
    let socket = home.socket();
    if herd_event == "gate" {
        return gate(start, home, &c, harness, &manifest, &payload);
    }
    if herd_event == "stop" || herd_event == "wait" {
        return deliver(start, home, &c, harness, herd_event, &manifest, &payload);
    }
    let Some(report) = dialect::parse(&manifest, event, &payload) else {
        return fail("payload not understood");
    };
    let session = match ctx::herd_session() {
        Some(s) => Some(s),
        None => whoami_session(&socket, &c, start),
    };
    let Some(session) = session else {
        return fail("not a herd session");
    };
    // H5: only for the session's own agent.
    let contract_path = home.contract_file(&session);
    let contract = std::fs::read_to_string(&contract_path).ok();
    if let Some(text) = &contract {
        if let Some((_, h_harness, h_session)) = text.lines().next().and_then(parse_contract_header)
        {
            if h_harness != harness {
                return fail("another harness than the session's");
            }
            let id_ok = match (&h_session, &report.harness_session) {
                (None, _) => true,
                (Some(h), Some(p)) => h == p,
                (Some(_), None) => false,
            };
            let source_ok = report
                .source
                .as_deref()
                .is_some_and(|s| ID_CHANGING.contains(&s));
            if !id_ok && !source_ok {
                return fail("another harness session than the contract's");
            }
        }
    }
    if herd_event == "session_start" {
        // H6: primer and contract from files, never from the daemon.
        let primer = std::fs::read_to_string(home.acked_dir().join("templates/primer.md"))
            .unwrap_or_default();
        let mut text = primer;
        if let Some(c) = &contract {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(c);
        }
        if !text.is_empty() {
            let out = dialect::session_start_output(&manifest, &text);
            let mut so = std::io::stdout();
            let _ = so.write_all(out.as_bytes());
            let _ = so.flush();
        }
        // H3: the seen-sessions log.
        let line = format!(
            "{}\t{}\t{}\t{}\n",
            session,
            harness,
            report.harness_session.clone().unwrap_or_else(|| "-".into()),
            herd_protocol::format_ms(now_ms())
        );
        let path = home.seen_sessions_log();
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = f.write_all(line.as_bytes());
        }
    }
    let params = SessionReportParams {
        harness: harness.to_string(),
        event: herd_event.to_string(),
        harness_session: report.harness_session.clone(),
        source: report.source.clone(),
        blocked_kind: report.blocked_kind.map(|k| k.as_str().to_string()),
        text: report.text.clone(),
        tool: report.tool.clone(),
        perm: report.perm.clone(),
        transcript: report.transcript.clone(),
        error: report.error.clone(),
    };
    let mut c2 = c.clone();
    c2.session = Some(session);
    let req = Request::new(
        "hook-1",
        methods::SESSION_REPORT,
        match serde_json::to_value(&params) {
            Ok(serde_json::Value::Object(m)) => m,
            _ => Default::default(),
        },
    )
    .with_ctx(c2);
    let budget = left(start);
    if budget.is_zero() {
        return fail("budget spent before the report");
    }
    // H1: the connect is capped at 50 ms whatever the budget left.
    match client::call_capped(&socket, &req, budget.min(Duration::from_millis(50)), budget) {
        Ok(Response::Ok { .. }) => 0,
        Ok(Response::Err { error, .. }) => fail(&format!("herdd refused: {}", error.message)),
        Err(e) => fail(&format!("{:?}", e.to_error().message)),
    }
}

/// H10: the gate of herd's Pi extension. Prints herdd's `session.gate` answer as one JSON
/// line, and nothing at all on any failure (the extension then refuses the call). The session
/// is `HERD_SESSION` only: a pane without it gets no answer. The harness session is checked by
/// herdd against the row, not against the contract header, so a session Pi replaced (`/new`)
/// and reported is still asked about.
fn gate(
    start: Instant,
    home: &Home,
    c: &herd_protocol::Ctx,
    harness: &str,
    manifest: &herd_profile::harness::Manifest,
    payload: &serde_json::Value,
) -> u8 {
    let fail = |why: &str| {
        log(Some(home), start, harness, "gate", why);
        0
    };
    let Some(ask) = dialect::parse_gate(manifest, payload) else {
        return fail("payload not understood");
    };
    let Some(session) = ctx::herd_session() else {
        return fail("not a herd session");
    };
    let params = SessionGateParams {
        harness: harness.to_string(),
        tool: ask.tool,
        gate: ask.gate,
        harness_session: ask.harness_session,
        builtin: ask.builtin,
        parent: ask.parent,
    };
    let mut c2 = c.clone();
    c2.session = Some(session);
    let req = Request::new(
        "hook-g",
        methods::SESSION_GATE,
        match serde_json::to_value(&params) {
            Ok(serde_json::Value::Object(m)) => m,
            _ => Default::default(),
        },
    )
    .with_ctx(c2);
    let budget = left(start);
    if budget.is_zero() {
        return fail("budget spent before the gate");
    }
    match client::call_capped(
        &home.socket(),
        &req,
        budget.min(Duration::from_millis(50)),
        budget,
    ) {
        Ok(Response::Ok { result, .. }) => {
            match serde_json::from_value::<SessionGateResult>(result) {
                Ok(r) if matches!(r.decision.as_str(), "allow" | "ask" | "deny") => {
                    let mut so = std::io::stdout();
                    let _ = writeln!(
                        so,
                        "{}",
                        serde_json::json!({"decision": r.decision, "reason": r.reason})
                    );
                    let _ = so.flush();
                    0
                }
                _ => fail("herdd's answer is not a decision"),
            }
        }
        Ok(Response::Err { error, .. }) => fail(&format!("herdd refused: {}", error.message)),
        Err(e) => fail(&format!("{:?}", e.to_error().message)),
    }
}

/// H11: `stop` and `wait`, with `[wake] deliver = "hook"`. `stop`, Claude Code's `Stop`
/// hook, asks herdd for the session's next message and prints `{"decision":"block",
/// "reason":TEXT}` with it, so Claude Code takes it as its next instruction. It always asks,
/// with the payload's `stop_hook_active`: herdd gives nothing for a stop that follows one
/// herd blocked, so herd never keeps a session going stop after stop. The flag alone can't
/// say that, since Claude sets it too after the waiter woke the session. `wait` is herd's
/// waiter, run in the background (Claude Code's `asyncRewake`, or herd's Pi extension): it
/// waits for the next message and writes it as the harness takes it
/// ([`dialect::wait_output`]): Claude's prints it on stderr and exits 2, which wakes the
/// resting session with it; Pi's prints `{"text":…}` and exits 0, and the extension gives
/// it to Pi. It exits 0 with nothing when another waiter takes over, when herdd says there
/// is nothing to wait for, or after [`dialect::CLAUDE_WAIT_OWN_S`]. Like `gate`, the
/// harness session is checked by herdd against the row, which follows `/clear`.
fn deliver(
    start: Instant,
    home: &Home,
    c: &herd_protocol::Ctx,
    harness: &str,
    event: &str,
    manifest: &herd_profile::harness::Manifest,
    payload: &serde_json::Value,
) -> u8 {
    let fail = |why: &str| {
        log(Some(home), start, harness, event, why);
        0
    };
    let wait = event == "wait";
    let ask = if wait {
        dialect::parse_wait(manifest, payload)
    } else {
        dialect::parse_stop(manifest, payload)
    };
    let Some(ask) = ask else {
        return fail("payload not understood");
    };
    let socket = home.socket();
    let session = match ctx::herd_session() {
        Some(s) => Some(s),
        None => whoami_session(&socket, c, start),
    };
    let Some(session) = session else {
        return fail("not a herd session");
    };
    let params = SessionDeliverParams {
        harness: harness.to_string(),
        hook: event.to_string(),
        harness_session: ask.harness_session,
        stop_hook_active: ask.stop_hook_active,
    };
    let mut c2 = c.clone();
    c2.session = Some(session);
    let req = Request::new(
        "hook-d",
        methods::SESSION_DELIVER,
        match serde_json::to_value(&params) {
            Ok(serde_json::Value::Object(m)) => m,
            _ => Default::default(),
        },
    )
    .with_ctx(c2);
    let text_of = |result: serde_json::Value| {
        serde_json::from_value::<SessionDeliverResult>(result)
            .ok()
            .and_then(|r| r.text)
            .filter(|t| !t.is_empty())
    };
    let connect = Duration::from_millis(50);
    if !wait {
        let budget = STOP_BUDGET.saturating_sub(start.elapsed());
        if budget.is_zero() {
            return fail("budget spent before asking");
        }
        return match client::call_capped(&socket, &req, budget.min(connect), budget) {
            Ok(Response::Ok { result, .. }) => {
                if let Some(text) = text_of(result) {
                    let mut so = std::io::stdout();
                    let _ = writeln!(so, "{}", dialect::stop_block_output(&text));
                    let _ = so.flush();
                }
                0
            }
            Ok(Response::Err { error, .. }) => fail(&format!("herdd refused: {}", error.message)),
            Err(e) => fail(&format!("{:?}", e.to_error().message)),
        };
    }
    let deadline = start + Duration::from_secs(dialect::CLAUDE_WAIT_OWN_S);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return 0;
        }
        match client::call_capped(&socket, &req, connect, left) {
            Ok(Response::Ok { result, .. }) => {
                let Some(text) = text_of(result) else {
                    return 0;
                };
                let Some(out) = dialect::wait_output(manifest, &text) else {
                    return fail("no waiter for this dialect");
                };
                let mut so = std::io::stdout();
                let _ = so.write_all(out.stdout.as_bytes());
                let _ = so.flush();
                let mut se = std::io::stderr();
                let _ = se.write_all(out.stderr.as_bytes());
                let _ = se.flush();
                return out.code;
            }
            Ok(Response::Err { error, .. }) => {
                return fail(&format!("herdd refused: {}", error.message))
            }
            // herdd is down or restarting, or did not answer in time: ask again shortly.
            Err(_) if left > WAIT_RETRY => std::thread::sleep(WAIT_RETRY),
            Err(_) => return 0,
        }
    }
}

fn whoami_session(socket: &Path, c: &herd_protocol::Ctx, start: Instant) -> Option<String> {
    c.pane.as_ref()?;
    let budget = left(start).min(Duration::from_millis(50));
    let req = Request::new("hook-w", methods::WHOAMI, Default::default()).with_ctx(c.clone());
    // H1: the connect is capped too (a plain connect can wait on a full backlog).
    match client::call_capped(socket, &req, budget, budget) {
        Ok(Response::Ok { result, .. }) => {
            let w: WhoamiResult = serde_json::from_value(result).ok()?;
            (w.actor.kind == "session").then_some(w.actor.id)
        }
        _ => None,
    }
}
