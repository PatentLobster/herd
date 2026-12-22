//! The compiled hook adapters (harness.md section 8, cli.md section 5): read a native hook
//! payload, write the native answer, and generate what registers the hooks.
//!
//! Two exist: `claude_json` (Claude Code's hooks) and `pi_extension` (herd's own Pi
//! extension, `extensions/pi/herd.ts`). Codex and Cursor have none, so [`parse`] answers
//! `None` for them.

use std::path::Path;

use herd_protocol::BlockedKind;
use serde_json::{json, Value};

use super::{ArgvError, Deliver, Dialect, HookEvent, Manifest};

/// What a hook reports to herdd (`session.report`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookReport {
    /// `session_start` | `blocked`.
    pub event: String,
    /// The harness's own session id.
    pub harness_session: Option<String>,
    /// `startup`, `resume`, `clear`, `compact`, …
    pub source: Option<String>,
    /// With `blocked`: from the manifest's `[[hooks.on]]`.
    pub blocked_kind: Option<BlockedKind>,
    /// The tool asking for permission.
    pub tool: Option<String>,
    /// The native permission mode (map it with [`Manifest::map_perm`]).
    pub perm: Option<String>,
    /// The transcript path.
    pub transcript: Option<String>,
    /// A dialog's title (`blocked`) or the error of a failed model call (`turn_failed`).
    pub text: Option<String>,
    /// With `turn_failed`: the harness's own name for the error, such as Claude Code's
    /// `rate_limit`.
    pub error: Option<String>,
}

/// The Pi extension herd ships (`extensions/pi/herd.ts`), copied word for word to
/// `{integration_dir}/herd.ts` at every start.
pub const PI_EXTENSION: &str = include_str!("../../../../extensions/pi/herd.ts");

/// The Pi extension's events beyond `session_start` and `blocked`: the herd event
/// (`turn_failed`, `turn_start`) of a `herd hook` argument.
fn pi_turn_event(arg: &str) -> Option<&'static str> {
    match arg {
        "turn-failed" | "turn_failed" => Some("turn_failed"),
        "turn-start" | "turn_start" => Some("turn_start"),
        _ => None,
    }
}

/// The herd event of a `herd hook` argument: `session-start` and `session_start` both
/// give `session_start`.
fn herd_event(arg: &str) -> Option<HookEvent> {
    match arg {
        "session-start" | "session_start" => Some(HookEvent::SessionStart),
        "blocked" => Some(HookEvent::Blocked),
        "turn-failed" | "turn_failed" => Some(HookEvent::TurnFailed),
        _ => None,
    }
}

fn text(payload: &Value, field: &str) -> Option<String> {
    if field.is_empty() {
        return None;
    }
    payload
        .get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Reads a native hook payload into a report. `None` when the manifest's dialect is `none`,
/// the event is not one herd installs, or the payload's native event does not map to
/// `herd_event` through `[[hooks.on]]`. The Pi extension also sends `turn-failed` and
/// `turn-start`, which no `[[hooks.on]]` names.
pub fn parse(manifest: &Manifest, herd_event_arg: &str, payload: &Value) -> Option<HookReport> {
    let f = &manifest.hooks.fields;
    match manifest.hooks.dialect {
        Dialect::None => return None,
        Dialect::ClaudeJson => {}
        Dialect::PiExtension => {
            if let Some(event) = pi_turn_event(herd_event_arg) {
                return Some(HookReport {
                    event: event.to_string(),
                    harness_session: text(payload, &f.session),
                    source: None,
                    blocked_kind: None,
                    tool: None,
                    perm: None,
                    transcript: None,
                    text: text(payload, "text"),
                    error: None,
                });
            }
        }
    }
    let event = herd_event(herd_event_arg)?;
    let on = match payload.get("hook_event_name").and_then(Value::as_str) {
        Some(native) => manifest.hook_on(native)?,
        None => manifest.hooks.on.iter().find(|h| h.event == event)?,
    };
    if on.event != event {
        return None;
    }
    let (blocked_kind, tool) = match event {
        HookEvent::Blocked => (on.blocked_kind, text(payload, "tool_name")),
        HookEvent::SessionStart | HookEvent::TurnFailed => (None, None),
    };
    Some(HookReport {
        event: event.as_str().to_string(),
        harness_session: text(payload, &f.session),
        source: text(payload, &f.source),
        blocked_kind,
        tool,
        perm: text(payload, &f.perm),
        transcript: text(payload, &f.transcript),
        text: match event {
            HookEvent::Blocked if manifest.hooks.dialect == Dialect::PiExtension => {
                text(payload, "text")
            }
            // Claude Code's `StopFailure` puts the error as the conversation shows it here.
            HookEvent::TurnFailed => text(payload, "last_assistant_message"),
            _ => None,
        },
        error: match event {
            HookEvent::TurnFailed => text(payload, "error"),
            _ => None,
        },
    })
}

/// What a `gate` payload of herd's Pi extension says: the tool, the extension's own mode,
/// the harness session, whether the tool is Pi's built-in one and whether another tool
/// called it. `None` for another dialect or a payload without a tool or a mode.
pub fn parse_gate(manifest: &Manifest, payload: &Value) -> Option<GateAsk> {
    if manifest.hooks.dialect != Dialect::PiExtension {
        return None;
    }
    Some(GateAsk {
        tool: text(payload, "tool_name")?,
        gate: text(payload, "gate")?,
        harness_session: text(payload, &manifest.hooks.fields.session),
        builtin: payload.get("builtin").and_then(Value::as_bool) == Some(true),
        parent: payload.get("parent").and_then(Value::as_bool) == Some(true),
    })
}

/// A gate question of herd's Pi extension (see [`parse_gate`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateAsk {
    /// The tool the model called.
    pub tool: String,
    /// `--herd-gate`: `ask`, `reviewed` or `off` (herdd checks the value).
    pub gate: String,
    /// The harness's own session id.
    pub harness_session: Option<String>,
    /// Pi's own built-in tool of that name.
    pub builtin: bool,
    /// Called by another tool (a `codemode` script).
    pub parent: bool,
}

/// What the session-start hook prints. Claude: the JSON
/// `{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":TEXT}}`;
/// other dialects: the text itself.
pub fn session_start_output(manifest: &Manifest, text: &str) -> String {
    match manifest.hooks.dialect {
        Dialect::ClaudeJson => json!({
            "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": text,
            }
        })
        .to_string(),
        Dialect::PiExtension | Dialect::None => text.to_string(),
    }
}

/// The per-session Pi files (harness.md section 8): `herd.ts`, the shipped
/// extension word for word, and `herd.json` naming the absolute `herd` binary the extension
/// asks (never through `PATH`) and the manifest's `deliver`: with `hook` the extension runs
/// herd's waiter (harness.md section 5). Refuses a relative path and one that is not UTF-8.
pub fn pi_extension_files(
    herd_exe: &Path,
    deliver: Deliver,
) -> Result<Vec<(String, String)>, ArgvError> {
    let bad = |why: &str| ArgvError::BadValue {
        var: "herd_exe".into(),
        why: why.to_string(),
    };
    let exe = herd_exe.to_str().ok_or_else(|| bad("not UTF-8"))?;
    if !herd_exe.is_absolute() || !exe.starts_with('/') {
        return Err(bad("the herd binary's path must be absolute"));
    }
    let mut j = serde_json::to_string_pretty(&json!({ "herd": exe, "deliver": deliver.as_str() }))
        .unwrap_or_default();
    j.push('\n');
    Ok(vec![
        ("herd.ts".to_string(), PI_EXTENSION.to_string()),
        ("herd.json".to_string(), j),
    ])
}

/// What a Claude Code `Stop` payload says (`herd hook claude stop` and `… wait`), or the
/// payload of the waiter herd's Pi extension runs (`herd hook pi wait`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopAsk {
    /// The harness's own session id.
    pub harness_session: Option<String>,
    /// `stop_hook_active`: Claude Code continues because of a `Stop` hook, one that blocked
    /// the last stop or herd's waiter that woke the session. Always false from Pi.
    pub stop_hook_active: bool,
}

/// Reads a `Stop` payload of Claude Code's hooks. `None` for another dialect, or a payload
/// that names another event.
pub fn parse_stop(manifest: &Manifest, payload: &Value) -> Option<StopAsk> {
    if manifest.hooks.dialect != Dialect::ClaudeJson {
        return None;
    }
    match payload.get("hook_event_name").and_then(Value::as_str) {
        Some("Stop") | None => {}
        Some(_) => return None,
    }
    Some(StopAsk {
        harness_session: text(payload, &manifest.hooks.fields.session),
        stop_hook_active: payload.get("stop_hook_active").and_then(Value::as_bool) == Some(true),
    })
}

/// Reads the payload of herd's waiter (`herd hook <id> wait`): Claude Code's `Stop` payload
/// (its waiter is a `Stop` hook, [`parse_stop`]), or the one herd's Pi extension sends,
/// `{"hook_event_name":"wait","session_id":…}`. `None` for another dialect, or a payload
/// that names another event.
pub fn parse_wait(manifest: &Manifest, payload: &Value) -> Option<StopAsk> {
    match manifest.hooks.dialect {
        Dialect::ClaudeJson => parse_stop(manifest, payload),
        Dialect::PiExtension => {
            match payload.get("hook_event_name").and_then(Value::as_str) {
                Some("wait") | None => {}
                Some(_) => return None,
            }
            Some(StopAsk {
                harness_session: text(payload, &manifest.hooks.fields.session),
                stop_hook_active: false,
            })
        }
        Dialect::None => None,
    }
}

/// What herd's waiter writes when herdd hands it a message, and its exit code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitOutput {
    /// Written to standard output.
    pub stdout: String,
    /// Written to standard error.
    pub stderr: String,
    /// The exit code.
    pub code: u8,
}

/// How herd's waiter gives a message to the harness. Claude Code: the text on standard error
/// and exit 2, which wakes the resting session with it (`asyncRewake`). herd's Pi extension:
/// `{"text":TEXT}` on standard output and exit 0; the extension gives the text to Pi as a
/// user message. `None` for a dialect without a waiter.
pub fn wait_output(manifest: &Manifest, text: &str) -> Option<WaitOutput> {
    match manifest.hooks.dialect {
        Dialect::ClaudeJson => Some(WaitOutput {
            stdout: String::new(),
            stderr: format!("{text}\n"),
            code: 2,
        }),
        Dialect::PiExtension => Some(WaitOutput {
            stdout: format!("{}\n", json!({ "text": text })),
            stderr: String::new(),
            code: 0,
        }),
        Dialect::None => None,
    }
}

/// What the stop hook prints to give Claude Code a message as its next instruction: the
/// stop is blocked and `reason` is what Claude reads
/// (<https://code.claude.com/docs/en/hooks#stop-decision-control>).
pub fn stop_block_output(text: &str) -> String {
    json!({ "decision": "block", "reason": text }).to_string()
}

/// How long herd's waiter may run, in seconds: the `timeout` Claude Code enforces on the
/// `asyncRewake` hook. The waiter itself gives up a minute earlier
/// ([`CLAUDE_WAIT_OWN_S`]), so it ends on its own rather than being killed.
pub const CLAUDE_WAIT_TIMEOUT_S: u64 = 86_400;

/// How long the waiter waits for a message before it exits 0, in seconds. herd's Pi
/// extension gives its waiter [`CLAUDE_WAIT_TIMEOUT_S`] too, and runs the next one.
pub const CLAUDE_WAIT_OWN_S: u64 = CLAUDE_WAIT_TIMEOUT_S - 60;

/// The hook command for one event (H7): the absolute `herd` binary, quoted.
fn hook_command(exe: &str, event: &str) -> String {
    format!("\"{exe}\" hook claude {event}")
}

/// The errors of Claude Code's `StopFailure` hook that are a usage limit, as its matcher.
pub const CLAUDE_LIMIT_ERRORS: &str = "rate_limit|billing_error";

/// The per-session Claude plugin (harness.md section 8): `.claude-plugin/plugin.json` and
/// `hooks/hooks.json` registering `SessionStart`, `PermissionRequest` and `StopFailure` (only
/// for [`CLAUDE_LIMIT_ERRORS`]) with the command `"<absolute herd_exe>" hook claude
/// session-start`, `… blocked` and `… turn-failed`. With `deliver` [`Deliver::Hook`] it also
/// registers two `Stop` hooks: `… stop`, which may block the stop with a message, and
/// `… wait`, herd's waiter, run in the background with `asyncRewake` so that its exit 2
/// wakes the resting session with a message (harness.md section 5).
///
/// Refuses a relative path, and one holding `"`, `\`, `$`, a backquote or a control
/// character (the command runs through a shell).
pub fn claude_plugin_files(
    herd_exe: &Path,
    deliver: Deliver,
) -> Result<Vec<(String, String)>, ArgvError> {
    let bad = |why: &str| ArgvError::BadValue {
        var: "herd_exe".into(),
        why: why.to_string(),
    };
    let exe = herd_exe.to_str().ok_or_else(|| bad("not UTF-8"))?;
    if !herd_exe.is_absolute() || !exe.starts_with('/') {
        return Err(bad("the herd binary's path must be absolute"));
    }
    if let Some(c) = exe
        .chars()
        .find(|c| matches!(c, '"' | '\\' | '$' | '`') || c.is_control())
    {
        return Err(bad(&format!("the path holds {c:?}")));
    }
    let entry = |event: &str| json!([{ "hooks": [{ "type": "command", "command": hook_command(exe, event) }] }]);
    let plugin = json!({
        "name": "herd",
        "version": env!("CARGO_PKG_VERSION"),
        "description": "herd's session hooks: session start, permission requests, usage limits and herd's messages",
    });
    let mut hooks = json!({
        "hooks": {
            "SessionStart": entry("session-start"),
            "PermissionRequest": entry("blocked"),
            "StopFailure": [{
                "matcher": CLAUDE_LIMIT_ERRORS,
                "hooks": [{ "type": "command", "command": hook_command(exe, "turn-failed") }],
            }],
        }
    });
    if deliver == Deliver::Hook {
        hooks["hooks"]["Stop"] = json!([{ "hooks": [
            { "type": "command", "command": hook_command(exe, "stop") },
            { "type": "command", "command": hook_command(exe, "wait"),
              "asyncRewake": true, "timeout": CLAUDE_WAIT_TIMEOUT_S },
        ] }]);
    }
    let pretty = |v: &Value| {
        let mut s = serde_json::to_string_pretty(v).unwrap_or_default();
        s.push('\n');
        s
    };
    Ok(vec![
        (".claude-plugin/plugin.json".to_string(), pretty(&plugin)),
        ("hooks/hooks.json".to_string(), pretty(&hooks)),
    ])
}
