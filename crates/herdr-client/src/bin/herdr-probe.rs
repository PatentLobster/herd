//! herdr-probe: checks a herdr server through its socket.
//!
//! Read-only by default. Anything that changes the session needs
//! `--write-checks` and happens on a scratch tab the probe creates and closes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::result::Result;
use std::time::{Duration, Instant};

use herdr_client::*;
use serde_json::{json, Value};

const USAGE: &str = "\
herdr-probe --socket <path> [options]

Checks a herdr server over its socket API. Without --write-checks only
read-only requests are sent.

Required:
  --socket <path>            herdr API socket. There is no default.

Safety:
  --allow-default-session    allow a default herdr socket (any herdr.sock
                             directly inside a directory named herdr or
                             herdr-dev), or the socket of the session this
                             shell runs in. Refused otherwise. The sockets of
                             other named sessions are not guarded.

Read-only options:
  --polls <n>                agent.list and session.snapshot polls to time
                             (default 50)
  --poll-interval-ms <ms>    pause between polls (default 0)
  --probe-fallback           if the server does not list its methods, probe
                             each read-only method with params that cannot
                             decode; methods that change state are never
                             probed and stay unknown
  --watch-seconds <n>        subscribe to lifecycle events for n seconds with
                             the reconnecting subscriber and print every
                             signal (subscribed, event, lost)
  --json                     print a JSON report instead of text

Write checks (all on a scratch tab that is closed at the end):
  --write-checks             create a scratch tab; exercise pane.split,
                             layout.set_split_ratio, pane.rename, pane.read,
                             tab.move, pane.swap, pane.resize, pane.move and
                             events.subscribe; close the tab
  --workspace <id>           workspace for the scratch tab (default: focused)
  --input-checks             also type into the scratch pane's shell
                             (pane.send_text/keys/input) and report metadata
                             and a session reference for it
  --agent-check <kind>       also start an agent of this kind in the scratch
                             pane (agent.start) and watch its status
  --agent-prompt <text>      with --agent-check: prompt that agent
  --notify-check             also show one notification (notification.show)
  --events-lost-check        also flood the scratch tab with renames to force
                             the events_lost error, then resubscribe
  --workspace-move-check     also move the scratch pane into a new workspace
                             and close that workspace again

Exit codes: 0 all checks passed, 1 a check failed, 2 usage or refused,
3 the server could not be reached.
";

#[derive(Debug, Default)]
struct Args {
    socket: Option<PathBuf>,
    allow_default: bool,
    polls: usize,
    poll_interval: Duration,
    probe_fallback: bool,
    json: bool,
    write_checks: bool,
    workspace: Option<String>,
    input_checks: bool,
    agent_check: Option<String>,
    agent_prompt: Option<String>,
    notify_check: bool,
    events_lost_check: bool,
    workspace_move_check: bool,
    watch: Option<Duration>,
}

fn parse_args(raw: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut args = Args {
        polls: 50,
        ..Args::default()
    };
    let mut raw = raw.peekable();
    let value = |name: &str, raw: &mut std::iter::Peekable<_>| -> Result<String, String> {
        raw.next().ok_or_else(|| format!("{name} needs a value"))
    };
    while let Some(arg) = raw.next() {
        match arg.as_str() {
            "--socket" => args.socket = Some(PathBuf::from(value("--socket", &mut raw)?)),
            "--allow-default-session" => args.allow_default = true,
            "--polls" => {
                args.polls = value("--polls", &mut raw)?
                    .parse()
                    .map_err(|_| "--polls needs a number".to_owned())?
            }
            "--poll-interval-ms" => {
                let ms: u64 = value("--poll-interval-ms", &mut raw)?
                    .parse()
                    .map_err(|_| "--poll-interval-ms needs a number".to_owned())?;
                args.poll_interval = Duration::from_millis(ms);
            }
            "--probe-fallback" => args.probe_fallback = true,
            "--json" => args.json = true,
            "--write-checks" => args.write_checks = true,
            "--workspace" => args.workspace = Some(value("--workspace", &mut raw)?),
            "--input-checks" => args.input_checks = true,
            "--agent-check" => args.agent_check = Some(value("--agent-check", &mut raw)?),
            "--agent-prompt" => args.agent_prompt = Some(value("--agent-prompt", &mut raw)?),
            "--notify-check" => args.notify_check = true,
            "--events-lost-check" => args.events_lost_check = true,
            "--workspace-move-check" => args.workspace_move_check = true,
            "--watch-seconds" => {
                let seconds: u64 = value("--watch-seconds", &mut raw)?
                    .parse()
                    .map_err(|_| "--watch-seconds needs a number".to_owned())?;
                args.watch = Some(Duration::from_secs(seconds));
            }
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    if args.socket.is_none() {
        return Err("--socket <path> is required; herdr-probe has no default socket".to_owned());
    }
    let needs_write = [
        (args.input_checks, "--input-checks"),
        (args.agent_check.is_some(), "--agent-check"),
        (args.notify_check, "--notify-check"),
        (args.events_lost_check, "--events-lost-check"),
        (args.workspace_move_check, "--workspace-move-check"),
        (args.workspace.is_some(), "--workspace"),
    ];
    for (set, name) in needs_write {
        if set && !args.write_checks {
            return Err(format!("{name} needs --write-checks"));
        }
    }
    if args.agent_prompt.is_some() && args.agent_check.is_none() {
        return Err("--agent-prompt needs --agent-check <kind>".to_owned());
    }
    Ok(args)
}

// ---------------------------------------------------------------------------
// Default-session guard
// ---------------------------------------------------------------------------

/// Sockets herdr-probe refuses without `--allow-default-session` because
/// the environment of this process names them.
///
/// herdr's default API socket is `<config dir>/herdr.sock`, where the config
/// dir is `$XDG_CONFIG_HOME/herdr` or `$HOME/.config/herdr` (`herdr-dev` for
/// debug builds); `HERDR_SOCKET_PATH` overrides it and `HERDR_SESSION=<name>`
/// selects `<config dir>/sessions/<name>/herdr.sock`
/// (herdr `src/session.rs:163-183`, `src/config/io.rs:22-66`). The last two
/// are set inside a herdr pane, so they name the session this shell lives in.
///
/// The environment of the probe need not be the environment of the server
/// (`env -i`, `sudo`, launchd, cron, another `HOME`), so the default socket
/// is ALSO recognised by its shape, see [`looks_like_default_socket`].
fn protected_sockets(env: &dyn Fn(&str) -> Option<String>) -> Vec<(PathBuf, &'static str)> {
    let mut config_dirs = Vec::new();
    for app in ["herdr", "herdr-dev"] {
        if let Some(xdg) = env("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
            config_dirs.push(PathBuf::from(xdg).join(app));
        }
        if let Some(home) = env("HOME").filter(|value| !value.is_empty()) {
            config_dirs.push(PathBuf::from(home).join(".config").join(app));
        }
    }
    let mut out = Vec::new();
    for dir in &config_dirs {
        out.push((dir.join("herdr.sock"), "the default herdr socket"));
        if let Some(session) = env("HERDR_SESSION").filter(|value| !value.is_empty()) {
            out.push((
                dir.join("sessions").join(session).join("herdr.sock"),
                "the socket of the herdr session named by HERDR_SESSION",
            ));
        }
    }
    if let Some(path) = env("HERDR_SOCKET_PATH").filter(|value| !value.is_empty()) {
        out.push((PathBuf::from(path), "the socket named by HERDR_SOCKET_PATH"));
    }
    out
}

/// True for a file named `herdr.sock` directly inside a directory named
/// `herdr` or `herdr-dev`: the place of a default herdr socket under any
/// home or config directory. This rule reads no environment variable.
///
/// It does not match the socket of a named session
/// (`.../herdr/sessions/<name>/herdr.sock`); those are what the probe is
/// meant to be pointed at.
fn looks_like_default_socket(path: &Path) -> bool {
    let named = |part: Option<&std::ffi::OsStr>, names: &[&str]| {
        part.and_then(std::ffi::OsStr::to_str)
            .is_some_and(|name| names.contains(&name))
    };
    named(path.file_name(), &["herdr.sock"])
        && named(
            path.parent().and_then(Path::file_name),
            &["herdr", "herdr-dev"],
        )
}

/// Absolute path with `.` and `..` folded away, without touching the file
/// system (so a symlinked directory keeps the name it was addressed by).
fn lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Absolute path with symlinks resolved as far as the path exists.
fn normalize(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    if let Ok(real) = std::fs::canonicalize(&absolute) {
        return real;
    }
    // The file may not exist: resolve the deepest existing ancestor.
    let mut tail = Vec::new();
    let mut head = absolute.as_path();
    loop {
        match (head.parent(), head.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_owned());
                if let Ok(real) = std::fs::canonicalize(parent) {
                    return tail.iter().rev().fold(real, |path, part| path.join(part));
                }
                head = parent;
            }
            _ => return absolute,
        }
    }
}

fn default_session_refusal(socket: &Path, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let advice = "Start a separate named herdr session for probing, or pass \
                  --allow-default-session if you really mean this one.";
    let wanted = normalize(socket);
    if let Some((path, why)) = protected_sockets(env)
        .into_iter()
        .find(|(path, _)| normalize(path) == wanted)
    {
        return Some(format!(
            "refusing to probe {}: it is {why} ({}).\n{advice}",
            socket.display(),
            path.display()
        ));
    }
    // Independent of the environment: both the path as it was given and the
    // path it resolves to (symlinks followed).
    [lexical(socket), wanted]
        .iter()
        .find(|path| looks_like_default_socket(path))
        .map(|path| {
            format!(
                "refusing to probe {}: {} has the place of a default herdr socket \
                 (herdr.sock directly inside a directory named herdr or herdr-dev).\n{advice}",
                socket.display(),
                path.display()
            )
        })
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Pass,
    Fail,
    /// Not a failure: the server lacks the method, or the result is only
    /// reported.
    Info,
}

struct Report {
    json: bool,
    checks: Vec<(String, Status, String)>,
    data: serde_json::Map<String, Value>,
}

impl Report {
    fn new(json: bool) -> Self {
        Self {
            json,
            checks: Vec::new(),
            data: serde_json::Map::new(),
        }
    }

    fn line(&self, text: &str) {
        if !self.json {
            println!("{text}");
        }
    }

    fn record(&mut self, name: &str, status: Status, detail: impl Into<String>) {
        let detail = detail.into();
        let tag = match status {
            Status::Pass => "ok  ",
            Status::Fail => "FAIL",
            Status::Info => "info",
        };
        self.line(&format!("{tag} {name}: {detail}"));
        self.checks.push((name.to_owned(), status, detail));
    }

    fn pass(&mut self, name: &str, detail: impl Into<String>) {
        self.record(name, Status::Pass, detail);
    }

    fn fail(&mut self, name: &str, detail: impl Into<String>) {
        self.record(name, Status::Fail, detail);
    }

    fn info(&mut self, name: &str, detail: impl Into<String>) {
        self.record(name, Status::Info, detail);
    }

    /// Records a check from a condition.
    fn check(&mut self, name: &str, passed: bool, detail: impl Into<String>) -> bool {
        self.record(
            name,
            if passed { Status::Pass } else { Status::Fail },
            detail,
        );
        passed
    }

    /// Records the outcome of a call. A method the server does not have is
    /// reported, not counted as a failure.
    fn call<T>(&mut self, name: &str, result: herdr_client::Result<T>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) if error.is_unsupported_method() => {
                self.info(name, format!("server does not have this method ({error})"));
                None
            }
            Err(error) => {
                self.fail(name, error.to_string());
                None
            }
        }
    }

    fn failed(&self) -> bool {
        self.checks
            .iter()
            .any(|(_, status, _)| *status == Status::Fail)
    }

    fn finish(mut self) -> ExitCode {
        let failed = self.failed();
        if self.json {
            let checks: Vec<Value> = self
                .checks
                .iter()
                .map(|(name, status, detail)| {
                    json!({
                        "name": name,
                        "status": match status {
                            Status::Pass => "pass",
                            Status::Fail => "fail",
                            Status::Info => "info",
                        },
                        "detail": detail,
                    })
                })
                .collect();
            self.data.insert("checks".into(), Value::Array(checks));
            self.data.insert("ok".into(), Value::Bool(!failed));
            println!("{}", Value::Object(self.data));
        } else {
            let passed = self
                .checks
                .iter()
                .filter(|(_, s, _)| *s == Status::Pass)
                .count();
            let failures = self
                .checks
                .iter()
                .filter(|(_, s, _)| *s == Status::Fail)
                .count();
            println!("\n{passed} passed, {failures} failed");
        }
        if failed {
            ExitCode::from(1)
        } else {
            ExitCode::SUCCESS
        }
    }
}

fn latency_stats(mut samples: Vec<Duration>) -> Value {
    if samples.is_empty() {
        return json!({ "n": 0 });
    }
    samples.sort();
    let ms = |duration: Duration| (duration.as_secs_f64() * 1_000_000.0).round() / 1000.0;
    let rank = |quantile: f64| {
        let index = ((samples.len() as f64) * quantile).ceil() as usize;
        samples[index.clamp(1, samples.len()) - 1]
    };
    let total: Duration = samples.iter().sum();
    json!({
        "n": samples.len(),
        "mean_ms": ms(total / samples.len() as u32),
        "p50_ms": ms(rank(0.50)),
        "p99_ms": ms(rank(0.99)),
        "min_ms": ms(samples[0]),
        "max_ms": ms(samples[samples.len() - 1]),
    })
}

// ---------------------------------------------------------------------------
// Read-only checks
// ---------------------------------------------------------------------------

async fn read_only(client: &Client, args: &Args, report: &mut Report) -> Option<SessionSnapshot> {
    let capabilities = match client
        .probe_with(ProbeOptions {
            per_method_fallback: args.probe_fallback,
        })
        .await
    {
        Ok(capabilities) => capabilities,
        Err(error) => {
            report.fail("ping", error.to_string());
            return None;
        }
    };
    report.pass(
        "ping",
        format!(
            "herdr {} (binary protocol {}, not used to gate the JSON API)",
            capabilities.version, capabilities.protocol
        ),
    );
    report
        .data
        .insert("version".into(), json!(capabilities.version));
    report
        .data
        .insert("protocol".into(), json!(capabilities.protocol));
    report
        .data
        .insert("server_capabilities".into(), json!(capabilities.server));

    let source = match capabilities.source {
        ProbeSource::MethodListing => "method listing in the unknown-method error",
        ProbeSource::PerMethod => {
            "one undecodable request per read-only method; mutating methods are not probed"
        }
        ProbeSource::PingOnly => "none: the server did not list its methods",
    };
    let state = |support: Support| match support {
        Support::Supported => "supported",
        Support::Unsupported => "unsupported",
        Support::Unknown => "unknown",
    };
    let methods: serde_json::Map<String, Value> = capabilities
        .methods()
        .map(|(method, support)| (method.as_str().to_owned(), json!(state(support))))
        .collect();
    report.data.insert("methods".into(), Value::Object(methods));
    report.data.insert("probe_source".into(), json!(source));
    if let Some(listed) = &capabilities.server_methods {
        report
            .data
            .insert("server_method_count".into(), json!(listed.len()));
    }
    let unsupported = capabilities.unsupported();
    let unknown = capabilities.unknown();
    let names = |methods: &[Method]| {
        methods
            .iter()
            .map(|method| method.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let supported = Method::ALL.len() - unsupported.len() - unknown.len();
    if capabilities.source == ProbeSource::PingOnly {
        report.fail(
            "capability probe",
            "the server did not answer the unknown-method request with a method list; \
             rerun with --probe-fallback",
        );
    } else if unsupported.is_empty() && unknown.is_empty() {
        report.pass(
            "capability probe",
            format!(
                "all {supported} methods of this client are supported (source: {source}; server lists {} methods)",
                capabilities.server_methods.as_ref().map_or(0, Vec::len)
            ),
        );
    } else {
        report.info(
            "capability probe",
            format!(
                "{supported} supported; unsupported: [{}]; unknown: [{}] (source: {source})",
                names(&unsupported),
                names(&unknown)
            ),
        );
    }

    let snapshot = report.call("session.snapshot", client.session_snapshot().await);
    if let Some(snapshot) = &snapshot {
        let counts = json!({
            "workspaces": snapshot.workspaces.len(),
            "tabs": snapshot.tabs.len(),
            "panes": snapshot.panes.len(),
            "agents": snapshot.agents.len(),
        });
        // The client leaves out a row it cannot decode instead of failing
        // the call. For this check such a row is a failure: it means the
        // crate's types do not fit what this server sends.
        let skipped: Vec<String> = [
            ("workspaces", &snapshot.workspaces.skipped),
            ("tabs", &snapshot.tabs.skipped),
            ("panes", &snapshot.panes.skipped),
            ("layouts", &snapshot.layouts.skipped),
            ("agents", &snapshot.agents.skipped),
        ]
        .iter()
        .flat_map(|(list, rows)| {
            rows.iter()
                .map(move |row| format!("{list}[{}]: {}", row.index, row.error))
        })
        .collect();
        report.check(
            "session.snapshot",
            skipped.is_empty(),
            format!(
                "{} workspaces, {} tabs, {} panes, {} agents{}",
                snapshot.workspaces.len(),
                snapshot.tabs.len(),
                snapshot.panes.len(),
                snapshot.agents.len(),
                if skipped.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; {} rows could not be decoded and were left out: {}",
                        skipped.len(),
                        skipped.join("; ")
                    )
                }
            ),
        );
        report.data.insert("skipped_rows".into(), json!(skipped));
        report.data.insert("counts".into(), counts);
        // One line per agent: the fields herdd reads from the agent list.
        let agents: Vec<Value> = snapshot
            .agents
            .iter()
            .map(|agent| {
                json!({
                    "pane_id": agent.pane_id,
                    "terminal_id": agent.terminal_id,
                    "name": agent.name,
                    "agent": agent.agent,
                    "agent_status": agent.agent_status,
                    "agent_status_known": agent.agent_status.is_known(),
                    "agent_session_kind": agent.agent_session.as_ref().map(|session| session.kind.to_string()),
                })
            })
            .collect();
        for agent in &snapshot.agents {
            report.line(&format!(
                "     agent pane {} terminal {} kind {} status {} name {} session {}",
                agent.pane_id,
                agent.terminal_id,
                agent.agent.as_deref().unwrap_or("-"),
                agent.agent_status,
                agent.name.as_deref().unwrap_or("-"),
                agent
                    .agent_session
                    .as_ref()
                    .map_or("-".to_owned(), |session| session.kind.to_string()),
            ));
        }
        report.data.insert("agents".into(), Value::Array(agents));
    }

    if args.polls > 0 {
        poll_cost(client, args, report).await;
    }
    snapshot
}

/// Times `agent.list` and `session.snapshot`, the two candidates for herdd's
/// status poll.
async fn poll_cost(client: &Client, args: &Args, report: &mut Report) {
    let mut agent_times = Vec::with_capacity(args.polls);
    let mut agents = 0;
    let mut skipped = 0;
    let mut statuses = BTreeSet::new();
    for _ in 0..args.polls {
        let started = Instant::now();
        match client.agent_list().await {
            Ok(list) => {
                agent_times.push(started.elapsed());
                agents = list.len();
                skipped = skipped.max(list.skipped.len());
                statuses.extend(list.iter().map(|agent| agent.agent_status.to_string()));
            }
            Err(error) => {
                report.call::<()>("agent.list poll", Err(error));
                break;
            }
        }
        if !args.poll_interval.is_zero() {
            tokio::time::sleep(args.poll_interval).await;
        }
    }
    if !agent_times.is_empty() {
        let stats = latency_stats(agent_times);
        let bytes = client
            .call_raw("agent.list", json!({}))
            .await
            .map(|result| result.to_string().len())
            .unwrap_or(0);
        report.check(
            "agent.list poll",
            skipped == 0,
            format!(
                "{} polls: mean {} ms, p50 {} ms, p99 {} ms, max {} ms; {agents} agents, {bytes} result bytes; statuses seen: {:?}{}",
                stats["n"], stats["mean_ms"], stats["p50_ms"], stats["p99_ms"], stats["max_ms"], statuses,
                if skipped == 0 {
                    String::new()
                } else {
                    format!("; {skipped} rows could not be decoded and were left out")
                }
            ),
        );
        let mut stats = stats;
        stats["agents"] = json!(agents);
        stats["skipped_rows"] = json!(skipped);
        stats["result_bytes"] = json!(bytes);
        report.data.insert("agent_list_poll".into(), stats);
    }

    let mut snapshot_times = Vec::with_capacity(args.polls);
    let mut panes = 0;
    for _ in 0..args.polls {
        let started = Instant::now();
        match client.session_snapshot().await {
            Ok(snapshot) => {
                snapshot_times.push(started.elapsed());
                panes = snapshot.panes.len();
            }
            Err(error) => {
                report.call::<()>("session.snapshot poll", Err(error));
                break;
            }
        }
        if !args.poll_interval.is_zero() {
            tokio::time::sleep(args.poll_interval).await;
        }
    }
    if !snapshot_times.is_empty() {
        let stats = latency_stats(snapshot_times);
        let bytes = client
            .call_raw("session.snapshot", json!({}))
            .await
            .map(|result| result.to_string().len())
            .unwrap_or(0);
        report.pass(
            "session.snapshot poll",
            format!(
                "{} polls: mean {} ms, p50 {} ms, p99 {} ms, max {} ms; {panes} panes, {bytes} result bytes",
                stats["n"], stats["mean_ms"], stats["p50_ms"], stats["p99_ms"], stats["max_ms"]
            ),
        );
        let mut stats = stats;
        stats["panes"] = json!(panes);
        stats["result_bytes"] = json!(bytes);
        report.data.insert("session_snapshot_poll".into(), stats);
    }
}

// ---------------------------------------------------------------------------
// Write checks
// ---------------------------------------------------------------------------

/// Collects events of a subscription in the background.
struct EventLog {
    rx: tokio::sync::mpsc::UnboundedReceiver<herdr_client::Result<Event>>,
    seen: Vec<Event>,
    ended: Option<String>,
}

impl EventLog {
    fn start(mut stream: EventStream) -> Self {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let next = stream.next_event().await;
                let fatal = matches!(&next, Err(error) if !matches!(error, Error::Protocol { .. }));
                if tx.send(next).is_err() || fatal {
                    break;
                }
            }
        });
        Self {
            rx,
            seen: Vec::new(),
            ended: None,
        }
    }

    fn drain(&mut self) {
        while let Ok(next) = self.rx.try_recv() {
            match next {
                Ok(event) => self.seen.push(event),
                Err(error) => self.ended = Some(error.to_string()),
            }
        }
    }

    /// Waits until `wanted` matches a collected event, at most `limit`.
    async fn wait_for(&mut self, limit: Duration, wanted: impl Fn(&Event) -> bool) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            self.drain();
            if self.seen.iter().any(&wanted) {
                return true;
            }
            if self.ended.is_some() || Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn names(&self) -> BTreeSet<String> {
        self.seen.iter().map(Event::name).collect()
    }
}

type EventMatcher = Box<dyn Fn(&Event) -> bool>;

/// Tabs the probe created and still has to close.
#[derive(Default)]
struct Scratch {
    tabs: Vec<String>,
}

fn root_split_ratio(layout: &LayoutDescription) -> Option<f64> {
    match &layout.root {
        LayoutNode::Split { ratio, .. } => Some(*ratio),
        _ => None,
    }
}

async fn write_checks(client: &Client, args: &Args, before: &SessionSnapshot, report: &mut Report) {
    let mut scratch = Scratch::default();
    let workspace_id = args
        .workspace
        .clone()
        .or_else(|| before.focused_workspace_id.clone())
        .or_else(|| before.workspaces.first().map(|ws| ws.workspace_id.clone()));
    let Some(workspace_id) = workspace_id else {
        report.fail(
            "scratch tab",
            "the session has no workspace to put a scratch tab in",
        );
        return;
    };
    let tabs_before: Vec<String> = match client.tab_list(Some(&workspace_id)).await {
        Ok(tabs) => tabs.into_iter().map(|tab| tab.tab_id).collect(),
        Err(error) => {
            report.fail("tab.list", error.to_string());
            return;
        }
    };

    let mut events = match client.events_subscribe(Subscription::all_lifecycle()).await {
        Ok(stream) => {
            report.pass(
                "events.subscribe",
                "all lifecycle subscriptions acknowledged",
            );
            Some(EventLog::start(stream))
        }
        Err(error) => {
            report.call::<()>("events.subscribe", Err(error));
            None
        }
    };

    scratch_tab_checks(
        client,
        args,
        before,
        &workspace_id,
        &mut scratch,
        &mut events,
        report,
    )
    .await;

    // Always close what was created, also after a failed check.
    for tab_id in scratch.tabs.drain(..) {
        match client.tab_close(&tab_id).await {
            Ok(()) => report.pass("cleanup", format!("closed scratch tab {tab_id}")),
            Err(error) if error.is_not_found() => {}
            Err(error) => report.fail(
                "cleanup",
                format!("could not close scratch tab {tab_id}: {error}. Close it by hand."),
            ),
        }
    }
    match client.tab_list(Some(&workspace_id)).await {
        Ok(tabs) => {
            let after: Vec<String> = tabs.into_iter().map(|tab| tab.tab_id).collect();
            report.check(
                "tabs restored",
                after == tabs_before,
                format!("workspace {workspace_id} tabs before {tabs_before:?}, after {after:?}"),
            );
        }
        Err(error) => report.fail("tabs restored", error.to_string()),
    }
    if let Some(log) = events.as_mut() {
        let closed = log
            .wait_for(Duration::from_secs(2), |event| {
                matches!(event, Event::TabClosed { .. })
            })
            .await;
        report.check(
            "event tab_closed",
            closed,
            format!("events seen: {:?}", log.names()),
        );
        let untyped: Vec<String> = log
            .seen
            .iter()
            .filter(|event| !event.is_typed())
            .map(Event::name)
            .collect();
        if untyped.is_empty() {
            report.pass(
                "events typed",
                format!("{} events, all decoded into typed events", log.seen.len()),
            );
        } else {
            report.info(
                "events typed",
                format!("events this client has no type for: {untyped:?}"),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn scratch_tab_checks(
    client: &Client,
    args: &Args,
    before: &SessionSnapshot,
    workspace_id: &str,
    scratch: &mut Scratch,
    events: &mut Option<EventLog>,
    report: &mut Report,
) {
    let label = format!("herdr-probe-{}", std::process::id());
    let created = report.call(
        "tab.create",
        client
            .tab_create(&TabCreateParams {
                workspace_id: Some(workspace_id.to_owned()),
                label: Some(label.clone()),
                focus: false,
                ..TabCreateParams::default()
            })
            .await,
    );
    let Some(created) = created else {
        return;
    };
    let tab_id = created.tab.tab_id.clone();
    let root = created.root_pane.pane_id.clone();
    scratch.tabs.push(tab_id.clone());
    report.pass(
        "tab.create",
        format!(
            "scratch tab {tab_id} (label {label:?}) with pane {root}, terminal {}",
            created.root_pane.terminal_id
        ),
    );
    report.line(&format!(
        "     if this program is interrupted, close tab {tab_id} ({label}) by hand"
    ));
    if let Ok(now) = client.session_snapshot().await {
        report.check(
            "focus kept",
            now.focused_tab_id == before.focused_tab_id
                && now.focused_pane_id == before.focused_pane_id,
            format!(
                "focused tab {:?} -> {:?}, pane {:?} -> {:?} (focus: false must not move focus)",
                before.focused_tab_id,
                now.focused_tab_id,
                before.focused_pane_id,
                now.focused_pane_id
            ),
        );
    }

    // pane.split
    let second = report.call(
        "pane.split",
        client
            .pane_split(&PaneSplitParams::new(&root, SplitDirection::Right))
            .await,
    );
    let second = match second {
        Some(pane) => {
            report.check(
                "pane.split",
                pane.tab_id == tab_id && pane.pane_id != root,
                format!("new pane {} in tab {}", pane.pane_id, pane.tab_id),
            );
            Some(pane.pane_id)
        }
        None => None,
    };

    // layout.export + layout.set_split_ratio
    let export = LayoutExportParams {
        tab_id: Some(tab_id.clone()),
        pane_id: None,
    };
    if let Some(layout) = report.call("layout.export", client.layout_export(&export).await) {
        let panes = layout.root.pane_ids().len();
        report.check(
            "layout.export",
            layout.tab_id == tab_id && panes == 1 + usize::from(second.is_some()),
            format!("{panes} panes, {} splits", layout.root.splits().len()),
        );
    }
    if second.is_some() {
        let set = |ratio: f64| LayoutSetSplitRatioParams {
            tab_id: Some(tab_id.clone()),
            pane_id: None,
            path: Vec::new(),
            ratio,
        };
        if let Some(layout) = report.call(
            "layout.set_split_ratio",
            client.layout_set_split_ratio(&set(0.3)).await,
        ) {
            let ratio = root_split_ratio(&layout);
            report.check(
                "layout.set_split_ratio",
                ratio.is_some_and(|ratio| (ratio - 0.3).abs() < 0.01),
                format!("root split ratio after setting 0.3: {ratio:?}"),
            );
        }
        if let Some(layout) = report.call(
            "layout.set_split_ratio clamp",
            client.layout_set_split_ratio(&set(0.97)).await,
        ) {
            let ratio = root_split_ratio(&layout);
            report.check(
                "layout.set_split_ratio clamp",
                ratio.is_some_and(|ratio| (ratio - 0.9).abs() < 0.01),
                format!(
                    "root split ratio after setting 0.97: {ratio:?} (herdr clamps to 0.1..=0.9)"
                ),
            );
        }
        let bad_path = LayoutSetSplitRatioParams {
            path: vec![true, true, true],
            ..set(0.5)
        };
        match client.layout_set_split_ratio(&bad_path).await {
            Err(error) if error.code() == Some(&ErrorCode::SplitNotFound) => {
                report.pass("layout.set_split_ratio bad path", "split_not_found")
            }
            Err(error) if error.is_unsupported_method() => {}
            other => report.fail(
                "layout.set_split_ratio bad path",
                format!("expected split_not_found, got {other:?}"),
            ),
        }
    }

    // pane.rename
    if let Some(pane) = report.call(
        "pane.rename",
        client.pane_rename(&root, Some("herdr-probe")).await,
    ) {
        let read_back = client
            .pane_get(&root)
            .await
            .ok()
            .and_then(|pane| pane.label);
        report.check(
            "pane.rename",
            pane.label.as_deref() == Some("herdr-probe")
                && read_back.as_deref() == Some("herdr-probe"),
            format!(
                "label in the answer {:?}, in pane.get {read_back:?}",
                pane.label
            ),
        );
        if let Some(pane) = report.call("pane.rename clear", client.pane_rename(&root, None).await)
        {
            report.check(
                "pane.rename clear",
                pane.label.is_none(),
                format!("label {:?}", pane.label),
            );
        }
    }

    // pane.read
    for (name, params) in [
        ("pane.read visible", PaneReadParams::visible(&root)),
        (
            "pane.read recent",
            PaneReadParams::new(&root, ReadSource::Recent).lines(5),
        ),
    ] {
        if let Some(read) = report.call(name, client.pane_read(&params).await) {
            report.check(
                name,
                read.pane_id == root && read.source == params.source,
                format!(
                    "{} bytes of text, truncated: {}",
                    read.text.len(),
                    read.truncated
                ),
            );
        }
    }

    // tab.move: to the front, then back to the end.
    let mut tab_moved = false;
    let mut pane_moved = false;
    if let Some(tabs) = report.call("tab.move", client.tab_move(&tab_id, 0).await) {
        tab_moved = true;
        let order: Vec<&str> = tabs.iter().map(|tab| tab.tab_id.as_str()).collect();
        report.check(
            "tab.move",
            order.first() == Some(&tab_id.as_str()),
            format!(
                "order after moving {tab_id} to index 0: {order:?} (the tab id must not change)"
            ),
        );
        let count = tabs.len() as u64;
        if let Some(tabs) = report.call("tab.move back", client.tab_move(&tab_id, count).await) {
            let order: Vec<&str> = tabs.iter().map(|tab| tab.tab_id.as_str()).collect();
            report.check(
                "tab.move back",
                order.last() == Some(&tab_id.as_str()),
                format!("order after insert_index {count}: {order:?}"),
            );
        }
        match client.tab_move(&tab_id, count + 5).await {
            Err(error) if error.code() == Some(&ErrorCode::TabMoveFailed) => {
                report.pass("tab.move out of bounds", "tab_move_failed")
            }
            other => report.fail(
                "tab.move out of bounds",
                format!("expected tab_move_failed, got {other:?}"),
            ),
        }
    }

    if let Some(second) = &second {
        // pane.swap
        if let Some(swap) = report.call(
            "pane.swap",
            client
                .pane_swap(&PaneSwapParams::explicit(&root, second))
                .await,
        ) {
            let order = client
                .layout_export(&export)
                .await
                .map(|layout| {
                    layout
                        .root
                        .pane_ids()
                        .into_iter()
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            report.check(
                "pane.swap",
                swap.changed && order.first() == Some(second),
                format!(
                    "changed {}, reason {:?}, pane order now {order:?}",
                    swap.changed, swap.reason
                ),
            );
        }
        // pane.resize
        let resize = PaneResizeParams {
            pane_id: Some(root.clone()),
            direction: PaneDirection::Left,
            amount: Some(0.05),
        };
        if let Some(resize) = report.call("pane.resize", client.pane_resize(&resize).await) {
            report.check(
                "pane.resize",
                resize.pane_id == root && (resize.changed || resize.reason.is_some()),
                format!("changed {}, reason {:?}", resize.changed, resize.reason),
            );
        }
        // pane.move: out to a new tab, then back in.
        let terminal_before = client
            .pane_get(second)
            .await
            .map(|pane| pane.terminal_id)
            .unwrap_or_default();
        let out = PaneMoveParams {
            pane_id: second.clone(),
            destination: PaneMoveDestination::NewTab {
                workspace_id: Some(workspace_id.to_owned()),
                label: Some(format!("{label}-2")),
            },
            focus: false,
        };
        if let Some(moved) = report.call("pane.move new_tab", client.pane_move(&out).await) {
            pane_moved = moved.changed;
            let new_tab = moved.created_tab.as_ref().map(|tab| tab.tab_id.clone());
            if let Some(new_tab) = &new_tab {
                scratch.tabs.push(new_tab.clone());
            }
            report.check(
                "pane.move new_tab",
                moved.changed && new_tab.is_some() && moved.pane.terminal_id == terminal_before,
                format!(
                    "changed {}, new tab {new_tab:?}, pane {} -> {}, terminal {} -> {}",
                    moved.changed,
                    moved.previous_pane_id,
                    moved.pane.pane_id,
                    terminal_before,
                    moved.pane.terminal_id
                ),
            );
            let back = PaneMoveParams {
                pane_id: moved.pane.pane_id.clone(),
                destination: PaneMoveDestination::Tab {
                    tab_id: tab_id.clone(),
                    target_pane_id: Some(root.clone()),
                    split: SplitDirection::Down,
                    ratio: Some(0.5),
                },
                focus: false,
            };
            if let Some(moved) = report.call("pane.move tab", client.pane_move(&back).await) {
                if moved.closed_tab_id.is_some() && moved.closed_tab_id == new_tab {
                    scratch.tabs.retain(|tab| Some(tab) != new_tab.as_ref());
                }
                report.check(
                    "pane.move tab",
                    moved.changed && moved.pane.tab_id == tab_id && moved.closed_tab_id == new_tab,
                    format!(
                        "changed {}, pane now in {}, closed tab {:?}",
                        moved.changed, moved.pane.tab_id, moved.closed_tab_id
                    ),
                );
            }
        }
    }

    if args.workspace_move_check {
        if let Some(second) = &second {
            workspace_move_check(client, second, &label, scratch, report).await;
        }
    }

    // Events caused by the steps above. An event is only expected when its
    // step ran (an older server may lack the method).
    if let Some(log) = events.as_mut() {
        let mut wanted: Vec<(&str, EventMatcher)> = vec![
            ("tab_created", {
                let tab_id = tab_id.clone();
                Box::new(
                    move |event| matches!(event, Event::TabCreated { tab } if tab.tab_id == tab_id),
                )
            }),
            ("pane_created", {
                let root = root.clone();
                Box::new(
                    move |event| matches!(event, Event::PaneCreated { pane } if pane.pane_id == root),
                )
            }),
        ];
        if tab_moved {
            let tab_id = tab_id.clone();
            wanted.push((
                "tab_moved",
                Box::new(
                    move |event| matches!(event, Event::TabMoved { tab_id: moved, .. } if *moved == tab_id),
                ),
            ));
        }
        if second.is_some() {
            let tab_id = tab_id.clone();
            wanted.push((
                "layout_updated",
                Box::new(
                    move |event| matches!(event, Event::LayoutUpdated { layout } if layout.tab_id == tab_id),
                ),
            ));
        }
        if pane_moved {
            wanted.push((
                "pane_moved",
                Box::new(|event| matches!(event, Event::PaneMoved { .. })),
            ));
        }
        for (name, matcher) in wanted {
            let seen = log.wait_for(Duration::from_secs(2), matcher).await;
            report.check(
                &format!("event {name}"),
                seen,
                format!("events seen so far: {:?}", log.names()),
            );
        }
    }

    if args.input_checks {
        input_checks(client, &root, report).await;
    }
    if let Some(kind) = &args.agent_check {
        agent_check(client, kind, args.agent_prompt.as_deref(), &root, report).await;
    }
    if args.notify_check {
        let params = NotificationShowParams {
            title: "herdr-probe".to_owned(),
            body: Some("notification.show check".to_owned()),
            ..NotificationShowParams::default()
        };
        if let Some(shown) =
            report.call("notification.show", client.notification_show(&params).await)
        {
            report.check(
                "notification.show",
                shown.reason.is_known(),
                format!("shown {}, reason {}", shown.shown, shown.reason),
            );
        }
    }
    if args.events_lost_check {
        events_lost_check(client, &tab_id, &label, events, report).await;
    }
}

/// Types into the scratch pane's shell and reports metadata for it.
async fn input_checks(client: &Client, pane_id: &str, report: &mut Report) {
    let marker = format!("herdr-probe-{}", std::process::id());
    let typed = async {
        client
            .pane_send_text(pane_id, &format!("echo {marker}-text"))
            .await?;
        client.pane_send_keys(pane_id, &["enter"]).await?;
        client
            .pane_send_input(&PaneSendInputParams {
                pane_id: pane_id.to_owned(),
                text: format!("echo {marker}-input"),
                keys: vec!["enter".to_owned()],
            })
            .await
    };
    if report
        .call("pane.send_text/keys/input", typed.await)
        .is_some()
    {
        let mut text = String::new();
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            text = client
                .pane_read(&PaneReadParams::new(pane_id, ReadSource::Recent).lines(40))
                .await
                .map(|read| read.text)
                .unwrap_or_default();
            if text.contains(&format!("{marker}-text")) && text.contains(&format!("{marker}-input"))
            {
                break;
            }
        }
        report.check(
            "pane.send_text/keys/input",
            text.contains(&format!("{marker}-text")) && text.contains(&format!("{marker}-input")),
            format!(
                "typed two echo commands; pane.read shows {} bytes",
                text.len()
            ),
        );
    }
    match client.pane_send_keys(pane_id, &["not-a-key-name"]).await {
        Err(error) if error.code() == Some(&ErrorCode::InvalidKey) => {
            report.pass("pane.send_keys invalid key", "invalid_key")
        }
        Err(error) if error.is_unsupported_method() => {}
        other => report.info(
            "pane.send_keys invalid key",
            format!("expected invalid_key, got {other:?}"),
        ),
    }

    let metadata = PaneReportMetadataParams {
        pane_id: pane_id.to_owned(),
        source: "user:herdr-probe".to_owned(),
        title: Some("herdr-probe title".to_owned()),
        tokens: [("probe".to_owned(), Some("yes".to_owned()))].into(),
        ttl_ms: Some(60_000),
        ..PaneReportMetadataParams::default()
    };
    if report
        .call(
            "pane.report_metadata",
            client.pane_report_metadata(&metadata).await,
        )
        .is_some()
    {
        let pane = client.pane_get(pane_id).await.ok();
        let title = pane.as_ref().and_then(|pane| pane.title.clone());
        let token = pane
            .as_ref()
            .and_then(|pane| pane.tokens.get("probe").cloned());
        report.check(
            "pane.report_metadata",
            token.as_deref() == Some("yes"),
            format!("pane.get shows token probe={token:?}, title {title:?}"),
        );
    }
    let session = PaneReportAgentSessionParams {
        pane_id: pane_id.to_owned(),
        source: "custom:herdr-probe".to_owned(),
        agent: "herdr-probe".to_owned(),
        agent_session_id: Some(marker),
        ..PaneReportAgentSessionParams::default()
    };
    if report
        .call(
            "pane.report_agent_session",
            client.pane_report_agent_session(&session).await,
        )
        .is_some()
    {
        let stored = client
            .pane_get(pane_id)
            .await
            .ok()
            .and_then(|pane| pane.agent_session);
        report.info(
            "pane.report_agent_session",
            format!("accepted; pane.get agent_session is {stored:?}"),
        );
    }
}

/// Starts an agent in the scratch pane and follows its status.
async fn agent_check(
    client: &Client,
    kind: &str,
    prompt: Option<&str>,
    pane_id: &str,
    report: &mut Report,
) {
    let name = format!("herdr-probe-{}", std::process::id());
    let params = AgentStartParams {
        name: name.clone(),
        kind: kind.to_owned(),
        pane_id: pane_id.to_owned(),
        args: Vec::new(),
        timeout_ms: Some(60_000),
    };
    let Some(started) = report.call("agent.start", client.agent_start(&params).await) else {
        return;
    };
    report.check(
        "agent.start",
        started.agent.pane_id == pane_id && !started.agent.terminal_id.is_empty(),
        format!(
            "argv {:?}, pane {}, terminal {}, status {}, launch_pending {}",
            started.argv,
            started.agent.pane_id,
            started.agent.terminal_id,
            started.agent.agent_status,
            started.agent.launch_pending
        ),
    );
    let mut status_events = match client
        .events_subscribe(vec![Subscription::PaneAgentStatusChanged {
            pane_id: pane_id.to_owned(),
            agent_status: None,
        }])
        .await
    {
        Ok(stream) => {
            report.pass(
                "events.subscribe per pane",
                "pane.agent_status_changed acknowledged",
            );
            Some(EventLog::start(stream))
        }
        Err(error) => {
            report.call::<()>("events.subscribe per pane", Err(error));
            None
        }
    };

    // Wait until herdr has detected the agent and it can take input.
    let mut listed = None;
    for _ in 0..600 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        listed = client
            .agent_list()
            .await
            .ok()
            .and_then(|agents| agents.into_iter().find(|agent| agent.pane_id == pane_id));
        if listed.as_ref().is_some_and(|agent| !agent.launch_pending) {
            break;
        }
    }
    match &listed {
        Some(agent) => {
            report.check(
                "agent.list",
                agent.name.as_deref() == Some(name.as_str()) && agent.agent.is_some() && !agent.launch_pending,
                format!(
                    "name {:?}, kind {:?}, status {}, session {:?}, launch_pending {}, interactive_ready {}",
                    agent.name,
                    agent.agent,
                    agent.agent_status,
                    agent.agent_session,
                    agent.launch_pending,
                    agent.interactive_ready
                ),
            );
        }
        None => report.fail(
            "agent.list",
            "the started agent never appeared in agent.list",
        ),
    }

    if let Some(text) = prompt {
        let params = AgentPromptParams {
            target: name.clone(),
            text: text.to_owned(),
            wait: None,
        };
        if let Some(agent) = report.call("agent.prompt", client.agent_prompt(&params).await) {
            report.pass(
                "agent.prompt",
                format!("accepted; status in the answer {}", agent.agent_status),
            );
            if let Some(log) = status_events.as_mut() {
                let working = log
                    .wait_for(Duration::from_secs(30), |event| {
                        matches!(event, Event::PaneAgentStatusChanged(change) if change.agent_status == AgentStatus::Working)
                    })
                    .await;
                report.check(
                    "event pane.agent_status_changed",
                    working,
                    format!("status events seen: {:?}", log.seen.len()),
                );
            }
        }
    }
}

/// Floods the event history to force `events_lost` on a subscription.
async fn events_lost_check(
    client: &Client,
    tab_id: &str,
    label: &str,
    events: &mut Option<EventLog>,
    report: &mut Report,
) {
    const RENAMES: usize = 4000;
    const PARALLEL: usize = 64;
    let mut stream = match client
        .events_subscribe(vec![Subscription::Lifecycle(LifecycleKind::TabRenamed)])
        .await
    {
        Ok(stream) => stream,
        Err(error) => {
            report.call::<()>("events_lost", Err(error));
            return;
        }
    };
    let flood = async {
        let mut tasks = tokio::task::JoinSet::new();
        for worker in 0..PARALLEL {
            let client = client.clone();
            let tab_id = tab_id.to_owned();
            let label = label.to_owned();
            tasks.spawn(async move {
                for n in 0..RENAMES / PARALLEL {
                    let _ = client
                        .tab_rename(&tab_id, &format!("{label}-{worker}-{n}"))
                        .await;
                }
            });
        }
        while tasks.join_next().await.is_some() {}
    };
    let watch = async {
        let mut delivered = 0usize;
        loop {
            match stream.next_event().await {
                Ok(_) => delivered += 1,
                Err(error) => return (delivered, error),
            }
        }
    };
    let outcome = tokio::select! {
        outcome = watch => Some(outcome),
        _ = async { flood.await; tokio::time::sleep(Duration::from_secs(2)).await } => None,
    };
    let _ = client.tab_rename(tab_id, label).await;
    match outcome {
        Some((delivered, error)) if error.is_events_lost() => {
            report.pass("events_lost", format!("herdr sent events_lost after {delivered} delivered events and closed the stream"));
        }
        Some((delivered, error)) => {
            report.fail(
                "events_lost",
                format!(
                    "the stream ended after {delivered} events with {error} instead of events_lost"
                ),
            );
        }
        None => {
            report.info(
                "events_lost",
                format!(
                    "not triggered by {RENAMES} renames: the subscriber kept up (inconclusive)"
                ),
            );
        }
    }
    // Recovery as herdr documents it: subscribe again, then read the
    // snapshot. The flood overran every subscription, so the probe's own
    // event log is replaced by the new one.
    let again = client.events_subscribe(Subscription::all_lifecycle()).await;
    let snapshot = client.session_snapshot().await;
    report.check(
        "resubscribe after events_lost",
        again.is_ok() && snapshot.is_ok(),
        format!(
            "resubscribe: {}, snapshot: {}",
            outcome_text(&again),
            outcome_text(&snapshot)
        ),
    );
    if let Ok(stream) = again {
        *events = Some(EventLog::start(stream));
    }
}

/// Follows lifecycle events with the reconnecting subscriber and prints
/// every signal. Read-only.
async fn watch(client: &Client, duration: Duration, report: &mut Report) {
    report.line(&format!(
        "\nwatching lifecycle events for {} s:",
        duration.as_secs()
    ));
    let mut subscriber = Subscriber::new(client.clone(), Subscription::all_lifecycle());
    let deadline = tokio::time::Instant::now() + duration;
    let (mut subscribed, mut lost, mut events) = (0u64, 0u64, 0u64);
    let mut names = BTreeSet::new();
    let mut fatal = None;
    loop {
        match tokio::time::timeout_at(deadline, subscriber.next()).await {
            Err(_) => break,
            Ok(Ok(Signal::Subscribed { generation })) => {
                subscribed += 1;
                report.line(&format!(
                    "     subscribed (generation {generation}): read session.snapshot now"
                ));
            }
            Ok(Ok(Signal::Event(event))) => {
                events += 1;
                let name = event.name();
                report.line(&format!(
                    "     event {name}{}",
                    if event.is_typed() { "" } else { " (untyped)" }
                ));
                names.insert(name);
            }
            Ok(Ok(Signal::Lost(error))) => {
                lost += 1;
                report.line(&format!("     lost: {error}"));
            }
            Ok(Err(error)) => {
                fatal = Some(error.to_string());
                break;
            }
        }
    }
    report.data.insert(
        "watch".into(),
        json!({
            "seconds": duration.as_secs(),
            "subscribed": subscribed,
            "lost": lost,
            "events": events,
            "event_names": names,
            "skipped_lines": subscriber.skipped_lines(),
        }),
    );
    match fatal {
        Some(error) => report.fail("watch", format!("subscribing failed: {error}")),
        None => {
            report.check(
                "watch",
                subscribed > 0,
                format!("{subscribed} subscriptions, {lost} lost, {events} events {names:?}"),
            );
        }
    }
}

/// Moves a scratch pane into a new workspace and closes that workspace.
async fn workspace_move_check(
    client: &Client,
    pane_id: &str,
    label: &str,
    scratch: &mut Scratch,
    report: &mut Report,
) {
    let workspaces_before = client.workspace_list().await.map(|list| list.len()).ok();
    let terminal_before = client
        .pane_get(pane_id)
        .await
        .map(|pane| pane.terminal_id)
        .unwrap_or_default();
    let params = PaneMoveParams {
        pane_id: pane_id.to_owned(),
        destination: PaneMoveDestination::NewWorkspace {
            label: Some(format!("{label}-ws")),
            tab_label: Some(label.to_owned()),
        },
        focus: false,
    };
    let Some(moved) = report.call("pane.move new_workspace", client.pane_move(&params).await)
    else {
        return;
    };
    // Closing the only tab of the new workspace closes the workspace.
    let new_tab = moved.created_tab.as_ref().map(|tab| tab.tab_id.clone());
    if let Some(tab) = &new_tab {
        scratch.tabs.push(tab.clone());
    }
    let workspace = moved
        .created_workspace
        .as_ref()
        .map(|workspace| workspace.workspace_id.clone());
    report.check(
        "pane.move new_workspace",
        moved.changed
            && workspace.is_some()
            && Some(&moved.pane.workspace_id) == workspace.as_ref()
            && moved.pane.pane_id != pane_id
            && moved.pane.terminal_id == terminal_before,
        format!(
            "changed {}, new workspace {workspace:?}, pane {pane_id} -> {} (a new public id), terminal {terminal_before} -> {}",
            moved.changed, moved.pane.pane_id, moved.pane.terminal_id
        ),
    );
    if let Some(tab) = new_tab {
        if report
            .call("tab.close new workspace", client.tab_close(&tab).await)
            .is_some()
        {
            scratch.tabs.retain(|open| *open != tab);
            report.pass(
                "tab.close new workspace",
                format!("closed {tab}, the only tab of the new workspace"),
            );
        }
    }
    let workspaces_after = client.workspace_list().await.map(|list| list.len()).ok();
    report.check(
        "workspaces restored",
        workspaces_before.is_some() && workspaces_before == workspaces_after,
        format!("workspaces before {workspaces_before:?}, after {workspaces_after:?}"),
    );
}

fn outcome_text<T>(result: &herdr_client::Result<T>) -> String {
    match result {
        Ok(_) => "ok".to_owned(),
        Err(error) => error.to_string(),
    }
}

async fn run(args: Args) -> ExitCode {
    let socket = args.socket.clone().unwrap_or_default();
    let client = Client::new(&socket);
    let mut report = Report::new(args.json);
    report.line(&format!("herdr-probe: socket {}", socket.display()));
    report
        .data
        .insert("socket".into(), json!(socket.display().to_string()));
    report
        .data
        .insert("write_checks".into(), json!(args.write_checks));

    // Nothing else is sent when the server cannot be reached.
    if let Err(error) = client.ping().await {
        if !args.json {
            eprintln!("herdr-probe: cannot reach a herdr server: {error}");
        } else {
            println!("{}", json!({ "ok": false, "error": error.to_string() }));
        }
        return ExitCode::from(3);
    }

    let snapshot = read_only(&client, &args, &mut report).await;
    if let Some(duration) = args.watch {
        watch(&client, duration, &mut report).await;
    }
    if args.write_checks {
        match &snapshot {
            Some(snapshot) => {
                report.line("\nwrite checks (scratch tab only):");
                write_checks(&client, &args, snapshot, &mut report).await;
            }
            None => report.fail("write checks", "skipped: session.snapshot is not available"),
        }
    }
    report.finish()
}

fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) if message.is_empty() => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("herdr-probe: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let socket = args.socket.clone().unwrap_or_default();
    if !args.allow_default {
        if let Some(refusal) = default_session_refusal(&socket, &|name| std::env::var(name).ok()) {
            eprintln!("herdr-probe: {refusal}");
            return ExitCode::from(2);
        }
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("herdr-probe: cannot start the async runtime: {error}");
            return ExitCode::from(1);
        }
    };
    runtime.block_on(run(args))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    fn parse(args: &[&str]) -> Result<Args, String> {
        parse_args(args.iter().map(|arg| (*arg).to_owned()))
    }

    #[test]
    fn socket_is_required() {
        assert!(parse(&[]).unwrap_err().contains("--socket"));
        assert!(parse(&["--write-checks"]).unwrap_err().contains("--socket"));
        assert!(parse(&["--socket"]).unwrap_err().contains("needs a value"));
        assert!(parse(&["--socket", "/tmp/x.sock"]).is_ok());
    }

    #[test]
    fn extra_checks_need_write_checks() {
        for flag in ["--input-checks", "--notify-check", "--events-lost-check"] {
            let error = parse(&["--socket", "/tmp/x.sock", flag]).unwrap_err();
            assert!(error.contains("needs --write-checks"), "{error}");
        }
        assert!(parse(&["--socket", "/tmp/x.sock", "--agent-check", "claude"]).is_err());
        assert!(parse(&[
            "--socket",
            "/tmp/x.sock",
            "--write-checks",
            "--agent-prompt",
            "hi"
        ])
        .is_err());
        assert!(parse(&[
            "--socket",
            "/tmp/x.sock",
            "--write-checks",
            "--agent-check",
            "claude"
        ])
        .is_ok());
    }

    #[test]
    fn default_socket_is_refused() {
        let vars = [("HOME", "/home/user")];
        let env = env(&vars);
        let refusal =
            default_session_refusal(Path::new("/home/user/.config/herdr/herdr.sock"), &env)
                .unwrap();
        assert!(refusal.contains("the default herdr socket"), "{refusal}");
        assert!(default_session_refusal(
            Path::new("/home/user/.config/herdr-dev/herdr.sock"),
            &env
        )
        .is_some());
        // A named session is a different socket and is allowed.
        assert!(default_session_refusal(
            Path::new("/home/user/.config/herdr/sessions/probe/herdr.sock"),
            &env
        )
        .is_none());
        assert!(default_session_refusal(Path::new("/tmp/other.sock"), &env).is_none());
    }

    #[test]
    fn default_socket_is_refused_through_dots_and_xdg() {
        let vars = [
            ("HOME", "/home/user"),
            ("XDG_CONFIG_HOME", "/home/user/cfg"),
        ];
        let env = env(&vars);
        assert!(
            default_session_refusal(Path::new("/home/user/cfg/herdr/herdr.sock"), &env).is_some()
        );
        assert!(
            default_session_refusal(Path::new("/home/user/.config/herdr/herdr.sock"), &env)
                .is_some()
        );
    }

    #[test]
    fn the_session_of_this_shell_is_refused() {
        let vars = [
            ("HOME", "/home/user"),
            ("HERDR_SOCKET_PATH", "/run/custom/herdr.sock"),
            ("HERDR_SESSION", "work"),
        ];
        let env = env(&vars);
        let refusal = default_session_refusal(Path::new("/run/custom/herdr.sock"), &env).unwrap();
        assert!(refusal.contains("HERDR_SOCKET_PATH"), "{refusal}");
        let refusal = default_session_refusal(
            Path::new("/home/user/.config/herdr/sessions/work/herdr.sock"),
            &env,
        )
        .unwrap();
        assert!(refusal.contains("HERDR_SESSION"), "{refusal}");
        assert!(default_session_refusal(
            Path::new("/home/user/.config/herdr/sessions/other/herdr.sock"),
            &env
        )
        .is_none());
    }

    #[test]
    fn a_default_socket_is_refused_whatever_the_environment_says() {
        // The probe's environment may not be the server's: no HOME at all
        // (env -i, launchd), or a HOME that points somewhere else (sudo).
        let no_vars: [(&str, &str); 0] = [];
        let elsewhere_vars = [
            ("HOME", "/var/empty"),
            ("XDG_CONFIG_HOME", "/var/empty/cfg"),
        ];
        let nothing = env(&no_vars);
        let elsewhere = env(&elsewhere_vars);
        for socket in [
            "/home/user/.config/herdr/herdr.sock",
            "/home/user/.config/herdr-dev/herdr.sock",
            "/home/user/cfg/herdr/herdr.sock",
            "/home/user/.config/herdr/../herdr/./herdr.sock",
            "/home/user/.config/herdr/sessions/../herdr.sock",
        ] {
            for env in [&nothing, &elsewhere] {
                let refusal = default_session_refusal(Path::new(socket), env)
                    .unwrap_or_else(|| panic!("{socket} was not refused"));
                assert!(
                    refusal.contains("the place of a default herdr socket"),
                    "{refusal}"
                );
                assert!(refusal.contains("--allow-default-session"), "{refusal}");
            }
        }
        // Not default sockets: named sessions, other names, other places.
        for socket in [
            "/home/user/.config/herdr/sessions/probe/herdr.sock",
            "/home/user/.config/herdr/sessions/herdr/other.sock",
            "/home/user/.config/herdr/other.sock",
            "/home/user/.config/herdrx/herdr.sock",
            "/tmp/herdr-fake-1/herdr.sock",
            "/tmp/herdr.sock",
        ] {
            assert!(
                default_session_refusal(Path::new(socket), &nothing).is_none(),
                "{socket} was refused"
            );
        }
    }

    #[test]
    fn the_shape_rule_reads_names_not_substrings() {
        assert!(looks_like_default_socket(Path::new("/a/herdr/herdr.sock")));
        assert!(looks_like_default_socket(Path::new(
            "/a/herdr-dev/herdr.sock"
        )));
        assert!(looks_like_default_socket(Path::new("herdr/herdr.sock")));
        assert!(!looks_like_default_socket(Path::new(
            "/a/herdr/herdr.sock.bak"
        )));
        assert!(!looks_like_default_socket(Path::new(
            "/a/my-herdr/herdr.sock"
        )));
        assert!(!looks_like_default_socket(Path::new("/herdr.sock")));
        assert!(!looks_like_default_socket(Path::new("/a/herdr/")));
        assert_eq!(lexical(Path::new("/a/b/../c/./d")), Path::new("/a/c/d"));
        assert_eq!(lexical(Path::new("/../a")), Path::new("/a"));
    }

    #[test]
    fn latency_stats_use_nearest_rank() {
        let samples: Vec<Duration> = (1..=100).map(Duration::from_millis).collect();
        let stats = latency_stats(samples);
        assert_eq!(stats["n"], 100);
        assert_eq!(stats["p50_ms"], 50.0);
        assert_eq!(stats["p99_ms"], 99.0);
        assert_eq!(stats["max_ms"], 100.0);
        assert_eq!(stats["mean_ms"], 50.5);
        assert_eq!(latency_stats(Vec::new())["n"], 0);
    }
}
