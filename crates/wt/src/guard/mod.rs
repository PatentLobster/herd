//! `wt guard [--cursor]`: the agent hook.
//!
//! Reads one JSON object on stdin and answers whether a shell command may run. It is cheap
//! (no git, no network, no lock) and fails open on its own errors: stdin that is not JSON, a
//! parse error, a panic and a config that cannot be loaded allow the command and leave one line
//! in `<state>/guard.jsonl`. The log never holds the payload or the command text.
//!
//! The deadline (`guard.deadline_ms`) is not an error, and it fails closed for the commands the
//! guard exists to judge: a command that names `worktree`, `checkout`, `switch` or `gh co`
//! (the prefilter) and has no decision by then is denied, with a text that says the guard ran
//! out of time. Allowing it would let a busy machine switch a parent checkout. A payload that
//! has not arrived by the deadline (stdin still open) is allowed: there is no command to judge.
//! Both leave a `deadline` line.
//!
//! `<state>` is `roots.state` from the config. When the answer is given before the config was
//! read (broken input, the deadline while stdin is still open or while the config is read), the
//! config is read after the answer, only to find that folder (`late_state_dir`). When it cannot
//! be loaded in time the line goes to the default location (`WT_STATE`, else
//! `$XDG_STATE_HOME/wt`, else `~/.local/state/wt`), and `wt doctor` looks there too.

pub mod input;
pub mod rules;
pub mod shell;

#[cfg(test)]
mod tests;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};

use crate::config::{Config, Env};
use crate::git::fsprobe::FsProbe;
use crate::guard::input::CommandInput;
use crate::guard::rules::Deny;
use crate::paths;
use crate::state::{epoch, local_iso};

/// Largest payload that is read.
pub const MAX_PAYLOAD: usize = 1024 * 1024;
const MAX_LOG: u64 = 1024 * 1024;
const DEFAULT_DEADLINE_MS: u64 = 50;

/// The answer to a command the guard may have to block and could not judge in time.
pub const DENY_DEADLINE: &str =
    "wt guard ran out of time ({ms} ms) before it could check this command, so it blocked it. \
Run the command again; if this keeps happening, see `wt doctor`.";

/// A deny for a command that had no decision within `ms`.
pub fn out_of_time(ms: u64) -> Deny {
    Deny {
        rule: "deadline",
        message: DENY_DEADLINE.replace("{ms}", &ms.to_string()),
        repo: String::new(),
    }
}

fn deadline_line(detail: String) -> LogLine {
    LogLine {
        kind: "deadline",
        rule: String::new(),
        detail,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// Claude Code and Codex: exit 0 allows, exit 2 with the reason on stderr denies.
    Hook,
    /// Cursor: always exit 0, the decision is a JSON object on stdout.
    Cursor,
}

impl Dialect {
    fn as_str(self) -> &'static str {
        match self {
            Dialect::Hook => "hook",
            Dialect::Cursor => "cursor",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Deny(Deny),
}

/// One line for `guard.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    /// `error`, `deadline` or `deny`.
    pub kind: &'static str,
    pub rule: String,
    pub detail: String,
}

/// What a decision leaves behind besides the verdict.
#[derive(Debug, Clone, Default)]
pub struct Trace {
    pub lines: Vec<LogLine>,
    /// The state folder from the config, once it loaded.
    pub state: Option<PathBuf>,
    /// The deadline from the config, once it loaded.
    pub deadline_ms: Option<u64>,
}

impl Trace {
    fn error(&mut self, rule: &str, detail: impl Into<String>) {
        let detail: String = detail.into().chars().take(160).collect();
        self.lines.push(LogLine {
            kind: "error",
            rule: rule.to_string(),
            detail,
        });
    }
}

/// A command without one of the three words is allowed at once. Quotes and backslashes
/// are taken out first, so `git "checkout"` is still seen. `gh co` (gh's built-in alias for
/// `gh pr checkout`) has none of the words and is looked for by itself.
pub fn prefilter(command: &CommandInput) -> bool {
    const WORDS: [&str; 3] = ["worktree", "checkout", "switch"];
    fn has(s: &str) -> bool {
        WORDS.iter().any(|w| s.contains(w))
            || (s.contains("gh")
                && s.split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|t| t == "co"))
    }
    match command {
        CommandInput::Argv(argv) => argv.iter().any(|a| has(a)) || has(&argv.join(" ")),
        CommandInput::Script(s) => {
            if has(s) {
                return true;
            }
            if !s.contains(['\'', '"', '\\']) {
                return false;
            }
            let mut plain = String::with_capacity(s.len());
            let mut chars = s.chars().peekable();
            while let Some(c) = chars.next() {
                match c {
                    '\'' | '"' => {}
                    '\\' => {
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                    }
                    _ => plain.push(c),
                }
            }
            has(&plain)
        }
    }
}

/// Decide about one payload. Never panics on bad input by design; the binary still wraps it
/// in `catch_unwind`.
pub fn decide(payload: &[u8], env: &Env, trace: &mut Trace) -> Verdict {
    if payload.len() > MAX_PAYLOAD {
        trace.error("input", "the payload is larger than 1 MiB");
        return Verdict::Allow;
    }
    let value: Value = match serde_json::from_slice(payload) {
        Ok(v) => v,
        Err(_) => {
            trace.error("input", "stdin is not JSON");
            return Verdict::Allow;
        }
    };
    let request = match input::parse(&value) {
        Ok(Some(r)) => r,
        Ok(None) => return Verdict::Allow,
        Err(why) => {
            trace.error("input", why);
            return Verdict::Allow;
        }
    };
    // Up to here no file has been read.
    if !prefilter(&request.command) {
        return Verdict::Allow;
    }
    // From here on the command may be one to block: the deadline denies it (see `run`).
    STAGE.store(JUDGING, Ordering::SeqCst);
    let loaded = Config::load(env);
    // Tried, whatever came of it: nobody needs to read the config again to place the log.
    CONFIG_TRIED.store(true, Ordering::SeqCst);
    let cfg = match loaded {
        Ok(c) => c,
        Err(e) => {
            trace.error(
                "config",
                format!("the config cannot be loaded: {}", e.message),
            );
            return Verdict::Allow;
        }
    };
    trace.state = cfg.state.clone();
    trace.deadline_ms = Some(cfg.guard.deadline_ms);
    DEADLINE_MS.store(cfg.guard.deadline_ms, Ordering::Relaxed);
    if let (Some(s), Ok(mut dir)) = (&cfg.state, LOG_DIR.lock()) {
        *dir = Some(s.clone());
    }
    // Nothing to enforce without both roots.
    if !cfg.guard.enabled || cfg.repos.is_none() || cfg.worktrees.is_none() {
        return Verdict::Allow;
    }
    // Only shell tools are looked at; a patch that contains `git switch` is not a command.
    if let Some(tool) = &request.tool {
        if !cfg.guard.shell_tools.iter().any(|t| t == tool) {
            return Verdict::Allow;
        }
    }
    let mut probe = FsProbe::new();
    // The git calls a reftable repository needs get what is left of the deadline.
    let budget = Duration::from_millis(cfg.guard.deadline_ms);
    probe.git_timeout =
        budget.saturating_sub(STARTED.get().map_or(Duration::ZERO, Instant::elapsed));
    let eval = rules::evaluate(&cfg, &probe, &request.command, request.cwd.as_deref());
    for note in eval.notes {
        trace.error("parse", note);
    }
    if eval.deny.is_none() && probe.ran_out_of_time() {
        // A ref the answer depends on could not be read in time: no decision, so no allow.
        trace.lines.push(deadline_line(format!(
            "no decision after {} ms",
            cfg.guard.deadline_ms
        )));
        return Verdict::Deny(out_of_time(cfg.guard.deadline_ms));
    }
    match eval.deny {
        Some(d) => {
            trace.lines.push(LogLine {
                kind: "deny",
                rule: d.rule.to_string(),
                detail: d.repo.clone(),
            });
            Verdict::Deny(d)
        }
        None => Verdict::Allow,
    }
}

/// The exact bytes of an answer: (stdout, stderr, exit code). v1's spacing is kept.
pub fn render(dialect: Dialect, verdict: &Verdict) -> (String, String, i32) {
    match (dialect, verdict) {
        (Dialect::Hook, Verdict::Allow) => (String::new(), String::new(), 0),
        (Dialect::Hook, Verdict::Deny(d)) => (String::new(), format!("{}\n", d.message), 2),
        (Dialect::Cursor, Verdict::Allow) => (
            "{\"permission\": \"allow\"}\n".to_string(),
            String::new(),
            0,
        ),
        (Dialect::Cursor, Verdict::Deny(d)) => {
            let m = Value::String(d.message.clone()).to_string();
            (
                format!(
                    "{{\"permission\": \"deny\", \"user_message\": {m}, \"agent_message\": {m}}}\n"
                ),
                String::new(),
                0,
            )
        }
    }
}

/// The state folder before the config is read: `WT_STATE`, else the XDG default.
pub fn early_state_dir(env: &Env) -> Option<PathBuf> {
    if let Some(s) = env.non_empty("WT_STATE") {
        return Some(PathBuf::from(s));
    }
    if let Some(x) = env.non_empty("XDG_STATE_HOME") {
        return Some(PathBuf::from(x).join("wt"));
    }
    env.non_empty("HOME")
        .map(|h| PathBuf::from(h).join(".local/state/wt"))
}

/// Append lines to `<state>/guard.jsonl`. The file is cut when it passes 1 MiB. Every failure
/// is ignored: logging must never change the answer.
pub fn write_log(state: &Path, sandbox: Option<&str>, dialect: Dialect, lines: &[LogLine]) {
    if lines.is_empty() {
        return;
    }
    if let Some(sb) = sandbox {
        if !paths::under(&paths::canon(state), &paths::canon(Path::new(sb)), false) {
            return;
        }
    }
    let _ = std::fs::create_dir_all(state);
    let file = state.join("guard.jsonl");
    if std::fs::metadata(&file)
        .map(|m| m.len() > MAX_LOG)
        .unwrap_or(false)
    {
        if let Ok(old) = std::fs::read(&file) {
            let keep_from = old.len() - (MAX_LOG as usize / 2);
            let start = old[keep_from..]
                .iter()
                .position(|b| *b == b'\n')
                .map(|n| keep_from + n + 1)
                .unwrap_or(old.len());
            let _ = std::fs::write(&file, &old[start..]);
        }
    }
    let at = local_iso(epoch(SystemTime::now()));
    let mut text = String::new();
    for l in lines {
        text.push_str(&json!({"at": at, "kind": l.kind, "dialect": dialect.as_str(), "rule": l.rule, "detail": l.detail}).to_string());
        text.push('\n');
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
    {
        let _ = f.write_all(text.as_bytes());
    }
}

/// How long the answer-less paths wait for the config when they only need the state folder.
const LATE_CONFIG_MS: u64 = 50;

/// The state folder from the config, for a log line that is written before the decision ever
/// read the config. Runs after the answer went out. The load happens on its own thread with a
/// bounded wait: whatever kept the decision from finishing (a slow disk) must not keep the
/// process from ending.
fn late_state_dir() -> Option<PathBuf> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let state =
            std::panic::catch_unwind(|| Config::load(&Env::Process).ok().and_then(|c| c.state))
                .ok()
                .flatten();
        let _ = tx.send(state);
    });
    rx.recv_timeout(Duration::from_millis(LATE_CONFIG_MS))
        .ok()
        .flatten()
}

static DECIDED: AtomicBool = AtomicBool::new(false);
/// `decide` got as far as loading the config (it may have failed).
static CONFIG_TRIED: AtomicBool = AtomicBool::new(false);
static DEADLINE_MS: AtomicU64 = AtomicU64::new(DEFAULT_DEADLINE_MS);
static LOG_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

fn log_dir() -> Option<PathBuf> {
    LOG_DIR.lock().ok().and_then(|d| d.clone())
}

/// When `run` started; the deadline counts from here.
static STARTED: OnceLock<Instant> = OnceLock::new();
/// How far the main thread got, for the deadline.
static STAGE: AtomicU8 = AtomicU8::new(READING);
/// stdin is still being read.
const READING: u8 = 0;
/// The payload is in and is being sorted, which reads no file.
const SORTING: u8 = 1;
/// The command passed the prefilter: it may be one to block.
const JUDGING: u8 = 2;

/// stdin is still open and nothing waits in it: the harness has not sent the whole payload.
/// Data or an end of file that this process has not read yet is not silence.
fn stdin_is_silent() -> bool {
    let mut fd = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one pollfd that lives on this stack frame, and a zero timeout.
    unsafe { libc::poll(&mut fd, 1, 0) == 0 }
}

/// Print the answer and end the process. Only the first caller gets to answer; a second one
/// (the deadline thread racing the main thread) waits for the process to end.
fn finish(dialect: Dialect, verdict: &Verdict, lines: &[LogLine], sandbox: Option<&str>) -> ! {
    if DECIDED.swap(true, Ordering::SeqCst) {
        loop {
            std::thread::park();
        }
    }
    let (out, err, code) = render(dialect, verdict);
    if !out.is_empty() {
        let mut so = std::io::stdout().lock();
        let _ = so.write_all(out.as_bytes());
        let _ = so.flush();
    }
    if !err.is_empty() {
        let _ = std::io::stderr().lock().write_all(err.as_bytes());
    }
    if !lines.is_empty() {
        // The answer is out. When the config was never read, read it now to learn where the
        // state folder is; when that fails, the default location stands.
        if !CONFIG_TRIED.load(Ordering::SeqCst) {
            if let (Some(s), Ok(mut dir)) = (late_state_dir(), LOG_DIR.lock()) {
                *dir = Some(s);
            }
        }
        if let Some(dir) = log_dir() {
            write_log(&dir, sandbox, dialect, lines);
        }
    }
    std::process::exit(code)
}

/// Entry point of `wt guard`. Runs before the argument parser on purpose: a usage error exits
/// with 2, which Claude Code and Codex read as "deny", and a mistyped hook entry must not block
/// every shell command. Unknown flags are ignored and logged.
pub fn run(args: &[String]) -> ! {
    let started = Instant::now();
    let _ = STARTED.set(started);
    let env = Env::Process;
    let dialect = if args.iter().any(|a| a == "--cursor") {
        Dialect::Cursor
    } else {
        Dialect::Hook
    };
    let sandbox = env.non_empty("WT_SANDBOX");
    if let Ok(mut dir) = LOG_DIR.lock() {
        *dir = early_state_dir(&env);
    }
    if let Some(ms) = env
        .non_empty("WT_GUARD_DEADLINE_MS")
        .and_then(|v| v.trim().parse::<u64>().ok())
    {
        DEADLINE_MS.store(ms.max(1), Ordering::Relaxed);
    }

    // The deadline. A command that may be one to block and has no decision by then is denied.
    // A payload that has not arrived (stdin open, nothing waiting in it) is allowed: there is
    // nothing to judge. In between, the payload is in or waits in the pipe while this process
    // was not run; the main thread sorts it without reading a file and answers, or starts to
    // judge it, which the next look here catches.
    let sb = sandbox.clone();
    std::thread::spawn(move || loop {
        let ms = DEADLINE_MS.load(Ordering::Relaxed);
        let limit = Duration::from_millis(ms);
        let elapsed = started.elapsed();
        if elapsed < limit {
            std::thread::sleep((limit - elapsed).min(Duration::from_millis(5)));
            continue;
        }
        match STAGE.load(Ordering::SeqCst) {
            JUDGING => {
                let line = deadline_line(format!("no decision after {ms} ms"));
                finish(
                    dialect,
                    &Verdict::Deny(out_of_time(ms)),
                    &[line],
                    sb.as_deref(),
                )
            }
            READING if stdin_is_silent() => {
                let line = deadline_line(format!("stdin still open after {ms} ms"));
                finish(dialect, &Verdict::Allow, &[line], sb.as_deref())
            }
            _ => std::thread::sleep(Duration::from_millis(1)),
        }
    });

    std::panic::set_hook(Box::new(|_| {}));
    let mut trace = Trace::default();
    for a in args {
        if a != "--cursor" {
            trace.error("usage", "unknown argument to wt guard (ignored)");
        }
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut payload = Vec::new();
        let read = std::io::stdin()
            .lock()
            .take(MAX_PAYLOAD as u64 + 1)
            .read_to_end(&mut payload);
        if read.is_err() {
            trace.error("input", "stdin could not be read");
            return Verdict::Allow;
        }
        STAGE.store(SORTING, Ordering::SeqCst);
        decide(&payload, &env, &mut trace)
    }));
    let verdict = match result {
        Ok(v) => v,
        Err(_) => {
            trace.error("panic", "the guard panicked");
            Verdict::Allow
        }
    };
    finish(dialect, &verdict, &trace.lines, sandbox.as_deref())
}
