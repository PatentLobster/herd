//! Argument parsing and verb dispatch (cli.md); returns the exit code.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use herd_protocol::types::*;
use herd_protocol::{
    exit, exit_for_status, methods, CommandKind, CommandStatus, ErrorBody, ErrorCode, Home,
    Request, Response, SupervisorMode,
};
use serde_json::{json, Map, Value};

use crate::client::{self, CallError};
use crate::{ctx, ext, hook, spool};

/// Global options (cli.md section 1).
#[derive(Default, Debug, Clone)]
struct Global {
    home: Option<PathBuf>,
    json: bool,
    jsonl: bool,
    id: Option<String>,
    timeout: Option<u64>,
}

/// One verb's arguments: positionals, flags and flag values.
#[derive(Default, Debug)]
struct Args {
    pos: Vec<String>,
    flags: HashSet<String>,
    vals: HashMap<String, String>,
}

impl Args {
    fn parse(rest: &[String], value_flags: &[&str]) -> Args {
        let mut a = Args::default();
        let mut i = 0;
        while i < rest.len() {
            let s = &rest[i];
            if let Some((k, v)) = s.split_once('=').filter(|(k, _)| k.starts_with("--")) {
                a.vals.insert(k.to_string(), v.to_string());
            } else if value_flags.contains(&s.as_str()) {
                if let Some(v) = rest.get(i + 1) {
                    a.vals.insert(s.clone(), v.clone());
                    i += 1;
                }
            } else if s.starts_with("--") {
                a.flags.insert(s.clone());
            } else {
                a.pos.push(s.clone());
            }
            i += 1;
        }
        a
    }
    fn flag(&self, f: &str) -> bool {
        self.flags.contains(f)
    }
    fn val(&self, f: &str) -> Option<String> {
        self.vals.get(f).cloned()
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn random10() -> [u8; 10] {
    let mut b = [0u8; 10];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    } else {
        let n = now_ms() as u64 ^ (std::process::id() as u64) << 20;
        b[..8].copy_from_slice(&n.to_le_bytes());
    }
    b
}

fn new_id() -> String {
    herd_protocol::ids::new_command_id(now_ms(), random10())
}

fn to_map(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

struct Cli {
    g: Global,
    home: Home,
}

impl Cli {
    fn timeout(&self) -> Duration {
        Duration::from_millis(self.g.timeout.unwrap_or(3000))
    }

    fn request(&self, method: &str, params: Map<String, Value>) -> Request {
        Request::new("cli-1", method, params).with_ctx(ctx::from_env_in(Some(&self.home)))
    }

    fn call(
        &self,
        method: &str,
        params: Map<String, Value>,
        timeout: Duration,
    ) -> Result<Value, ErrorBody> {
        match client::call(&self.home.socket(), &self.request(method, params), timeout) {
            Ok(Response::Ok { result, .. }) => Ok(result),
            Ok(Response::Err { error, .. }) => Err(error),
            Err(e) => Err(e.to_error()),
        }
    }

    fn fail(&self, e: &ErrorBody) -> u8 {
        if self.g.json {
            println!("{}", json!({ "error": e }));
        }
        eprintln!("herd: {} ({})", e.message, e.code.as_str());
        if let Some(n) = &e.next {
            eprintln!("next: {n}");
        }
        e.exit_code()
    }

    fn print(&self, v: &Value, text: impl FnOnce(&Value) -> String) {
        if self.g.json {
            println!("{v}");
        } else {
            let t = text(v);
            if !t.is_empty() {
                println!("{t}");
            }
        }
    }

    /// `cmd.submit`, with the spool fallback for spoolable records.
    fn submit(&self, kind: CommandKind, params: Map<String, Value>, dry_run: bool) -> u8 {
        self.submit_with(kind, params, dry_run, None)
    }

    /// [`Cli::submit`], waiting up to `wait_ms` for a terminal status (wire.md section 8).
    fn submit_with(
        &self,
        kind: CommandKind,
        params: Map<String, Value>,
        dry_run: bool,
        wait_ms: Option<u64>,
    ) -> u8 {
        let id = self.g.id.clone().unwrap_or_else(new_id);
        let p = CmdSubmitParams {
            id: id.clone(),
            kind: kind.as_str().to_string(),
            params: params.clone(),
            expires_at: None,
            wait_ms,
            dry_run,
        };
        let req = self.request(
            methods::CMD_SUBMIT,
            to_map(serde_json::to_value(&p).unwrap_or_default()),
        );
        let spoolable = herd_protocol::spool::spoolable(kind, &params) && !dry_run;
        let answer = client::call(&self.home.socket(), &req, self.timeout());
        let spool_it = |why: &str| -> u8 {
            match spool::write(&self.home, &req.id, p.clone(), req.ctx.clone(), now_ms()) {
                Ok(_) => {
                    if self.g.json {
                        println!(
                            "{}",
                            json!({"spooled": true, "command": {"id": id, "kind": kind.as_str()}})
                        );
                    }
                    if kind == CommandKind::SessionFinish {
                        eprintln!(
                            "herd: {why}: spooled; not checked yet: herdd records the finish \
                             when it starts"
                        );
                    } else {
                        eprintln!(
                            "herd: {why}: spooled; not checked yet: run `herd item show` later"
                        );
                    }
                    exit::OK
                }
                Err(e) => self.fail(
                    &ErrorBody::new(ErrorCode::Unavailable, format!("cannot spool: {e}"))
                        .detail("what", "herdd"),
                ),
            }
        };
        match answer {
            Ok(Response::Ok { result, .. }) => {
                let cmd: CmdResult = serde_json::from_value(result.clone()).unwrap_or_default();
                let status =
                    CommandStatus::parse(&cmd.command.status).unwrap_or(CommandStatus::Done);
                self.print(&result, |_| {
                    let c = &cmd.command;
                    let mut t = format!("{} {}: {}", c.kind, c.id, c.status);
                    if let Some(l) = &c.level {
                        t.push_str(&format!(" (level {l})"));
                    }
                    if let Some(r) = &c.reason {
                        t.push_str(&format!(": {r}"));
                    }
                    t
                });
                if status == CommandStatus::Suggested {
                    eprintln!("waiting for the owner: approve it in the web app (`herd web open`)");
                }
                if kind == CommandKind::ItemVerdict {
                    explain_verdict(&cmd.command);
                }
                if kind == CommandKind::ItemClose && status == CommandStatus::Done {
                    explain_close(&cmd.command);
                }
                let adopt = match kind {
                    CommandKind::PlanRegister => explain_adopt(&cmd.command),
                    _ => None,
                };
                if dry_run {
                    exit::OK
                } else {
                    adopt.unwrap_or_else(|| exit_for_status(status))
                }
            }
            Ok(Response::Err { error, .. }) => {
                if error.code == ErrorCode::ApiMismatch && spoolable {
                    return spool_it("herdd runs another revision");
                }
                self.fail(&error)
            }
            Err(CallError::Unreachable { sandbox: false, .. }) if spoolable => {
                spool_it("herdd is not running")
            }
            // harness.md section 6: an agent whose sandbox blocks the socket reports through
            // the spool when its sandbox leaves the spool writable. herd starts
            // Codex unattended, outside its sandbox; this stays for any other sandboxed agent.
            Err(CallError::Unreachable { sandbox: true, .. }) if spoolable => {
                spool_it("the sandbox blocks herdd's socket")
            }
            Err(CallError::NoAnswer(m)) if spoolable => spool_it(&format!("no answer ({m})")),
            Err(e @ CallError::Unreachable { .. })
                if herd_protocol::spool::needs_item_to_spool(kind, &params) =>
            {
                let mut err = e.to_error();
                err.message = format!(
                    "{}; this cannot be spooled without its item: name the item",
                    err.message
                );
                err.next = Some(format!("herd {} … <plan/key>", kind_verb(kind)));
                self.fail(&err)
            }
            Err(e @ CallError::NoAnswer(_)) => {
                let code = self.fail(&e.to_error());
                eprintln!("next: herd cmd show {id}");
                code
            }
            Err(e) => self.fail(&e.to_error()),
        }
    }
}

fn kind_verb(kind: CommandKind) -> &'static str {
    match kind {
        CommandKind::ItemReport => "report",
        _ => "milestone",
    }
}

const HELP: &str = "herd: agent orchestration on herdr

usage: herd [--home DIR] [--json] [--jsonl] [--id ID] [--timeout MS] <verb> ...

verbs: board, version, daemon, whoami, events, notices, milestone, report, done, ask, tell,
       notify-planner, item (add|set|show|list|threads|verdict|lit|close), register, spawn, plan,
        close, take-over, hand-back, guard, adopt, desk, refresh, pr-session, merge, cmd show, contract, policy show, pause, resume, away, lane (or lights), web open|signout, hook,
        layout tidy, supervisor [off|on-call|on-shift [--for D|--until HH:MM]]; any other verb runs herd-<verb> from PATH";

/// Runs the CLI. `args[0]` is the program name.
pub fn run(args: Vec<OsString>) -> u8 {
    let start = Instant::now();
    let argv: Vec<String> = args
        .iter()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mut g = Global::default();
    let mut rest = Vec::new();
    let mut i = 0;
    let mut verb_seen = false;
    while i < argv.len() {
        let a = &argv[i];
        match a.as_str() {
            "--home" if i + 1 < argv.len() => {
                g.home = Some(PathBuf::from(&argv[i + 1]));
                i += 1;
            }
            "--json" => g.json = true,
            "--jsonl" => g.jsonl = true,
            "--id" if i + 1 < argv.len() => {
                g.id = Some(argv[i + 1].clone());
                i += 1;
            }
            "--timeout" if i + 1 < argv.len() => {
                g.timeout = argv[i + 1].parse().ok();
                i += 1;
            }
            _ => {
                // After an unknown verb, everything belongs to the extension.
                rest.push(a.clone());
                if !verb_seen && !a.starts_with('-') {
                    verb_seen = true;
                    if !is_builtin(a) {
                        rest.extend(argv[i + 1..].iter().cloned());
                        break;
                    }
                }
            }
        }
        i += 1;
    }
    let home = Home::resolve(
        g.home.clone(),
        std::env::var_os("HERD_HOME"),
        std::env::var_os("HOME").map(PathBuf::from),
    );
    let verb = rest.first().cloned().unwrap_or_default();
    if verb == "hook" {
        let harness = rest.get(1).cloned().unwrap_or_default();
        let event = rest.get(2).cloned().unwrap_or_default();
        return hook::run(start, home, &harness, &event);
    }
    if verb == "help" || verb == "--help" || verb == "-h" {
        println!("{HELP}");
        return exit::OK;
    }
    let Some(home) = home else {
        eprintln!("herd: no HERD_HOME: set HERD_HOME or pass --home");
        return exit::USAGE;
    };
    if !verb.is_empty() && !is_builtin(&verb) {
        let args: Vec<OsString> = rest[1..].iter().map(OsString::from).collect();
        return ext::run(&verb, &args, Some(&home.root()));
    }
    let cli = Cli { g, home };
    let rest: Vec<String> = rest.into_iter().skip(1).collect();
    match verb.as_str() {
        "" | "board" => board(&cli),
        "version" => version(&cli),
        "daemon" => daemon(&cli, &rest),
        "whoami" => whoami(&cli),
        "events" => events(&cli, &rest),
        "notices" => notices(&cli, &rest),
        "milestone" => milestone(&cli, &rest),
        "report" => report(&cli, &rest),
        "done" => done(&cli, &rest),
        "item" => item(&cli, &rest),
        "register" => register(&cli, &rest),
        "spawn" => spawn(&cli, &rest),
        "plan" => plan(&cli, &rest),
        "desk" => desk(&cli, &rest),
        "close" => close(&cli, &rest),
        "take-over" => take_over(&cli, &rest),
        "hand-back" => hand_back(&cli, &rest),
        "guard" => guard(&cli, &rest),
        "adopt" => adopt(&cli, &rest),
        "cmd" => cmd(&cli, &rest),
        "contract" => contract(&cli, &rest),
        "policy" => policy(&cli, &rest),
        "refresh" => refresh(&cli, &rest),
        "pr-session" => pr_session(&cli, &rest),
        "merge" => merge(&cli, &rest),
        "layout" => layout(&cli, &rest),
        "pause" => {
            let a = Args::parse(&rest, &["--reason"]);
            let mut p = Map::new();
            if let Some(r) = a.val("--reason") {
                p.insert("reason".into(), json!(r));
            }
            cli.submit(CommandKind::PolicyPause, p, false)
        }
        "resume" => cli.submit(CommandKind::PolicyResume, Map::new(), false),
        "away" => away(&cli, &rest),
        "lane" | "lights" => lane(&cli, &rest),
        "supervisor" => supervisor(&cli, &rest),
        "ask" => ask(&cli, &rest),
        "tell" => tell(&cli, &rest),
        "notify-planner" => notify_planner(&cli, &rest),
        "web" => match rest.first().map(String::as_str) {
            Some("open") => match cli.call(methods::WEB_OPEN, Map::new(), cli.timeout()) {
                Ok(_) => {
                    eprintln!("herd: the web app was opened with a fresh session");
                    exit::OK
                }
                Err(e) => cli.fail(&e),
            },
            Some("signout") => match cli.call(methods::WEB_SIGNOUT, Map::new(), cli.timeout()) {
                Ok(v) => {
                    let n = v["ended"].as_u64().unwrap_or(0);
                    eprintln!(
                        "herd: every web sign-in ended ({n}); `herd web open` signs in again"
                    );
                    exit::OK
                }
                Err(e) => cli.fail(&e),
            },
            _ => usage("herd web open|signout"),
        },
        _ => usage(HELP),
    }
}

const BUILTIN: &[&str] = &[
    "board",
    "version",
    "daemon",
    "whoami",
    "events",
    "notices",
    "milestone",
    "report",
    "done",
    "item",
    "register",
    "spawn",
    "plan",
    "close",
    "take-over",
    "hand-back",
    "guard",
    "adopt",
    "cmd",
    "contract",
    "policy",
    "pause",
    "resume",
    "away",
    "lane",
    "lights",
    "web",
    "hook",
    "help",
    "ask",
    "tell",
    "notify-planner",
    "desk",
    "refresh",
    "pr-session",
    "merge",
    "layout",
    "supervisor",
];

fn is_builtin(v: &str) -> bool {
    BUILTIN.contains(&v)
}

fn usage(text: &str) -> u8 {
    eprintln!("usage: {text}");
    exit::USAGE
}

/// `herd layout tidy [--apply] [--dry-run]` (cli.md section 3): `layout.tidy`. herd's own live
/// planner, worker and reviewer panes regrouped into one tab per plan; without `--apply` (or
/// with `--dry-run`) only the plan is printed and nothing changes. The owner's or a `local`
/// shell's: a herd session is refused (exit 3).
fn layout(cli: &Cli, rest: &[String]) -> u8 {
    const USE: &str = "herd layout tidy [--apply | --dry-run]";
    let a = Args::parse(rest, &[]);
    if a.pos.first().map(String::as_str) != Some("tidy") || a.pos.len() > 1 {
        return usage(USE);
    }
    if a.flag("--apply") && a.flag("--dry-run") {
        return usage(USE);
    }
    let apply = a.flag("--apply");
    // Each move asks herdr a few things first: allow for many panes.
    let wait = Duration::from_millis(cli.g.timeout.unwrap_or(120_000));
    let v = match cli.call(
        methods::LAYOUT_TIDY,
        to_map(json!({ "apply": apply })),
        wait,
    ) {
        Ok(v) => v,
        Err(e) => return cli.fail(&e),
    };
    if cli.g.json {
        println!("{v}");
    } else {
        print!("{}", tidy_text(&v));
    }
    let errors = v["errors"].as_array().map_or(0, Vec::len);
    if errors > 0 {
        exit::ERROR
    } else {
        exit::OK
    }
}

/// The text of a `layout.tidy` answer: per workspace, each group's tabs with their panes,
/// where each comes from and where it goes, then what is left alone and what closes.
fn tidy_text(v: &Value) -> String {
    use std::fmt::Write as _;
    let s = |x: &Value| x.as_str().unwrap_or_default().to_string();
    let applied = v["applied"] == true;
    let mut out = String::new();
    if applied {
        let _ = writeln!(
            out,
            "herd layout tidy: {} panes moved, {} renamed, {} tabs closed",
            v["moved"],
            v["renamed"],
            v["closed"].as_array().map_or(0, Vec::len)
        );
    } else {
        let _ = writeln!(
            out,
            "herd layout tidy: the plan ({} panes to move, {} to rename); nothing was changed: \
             `herd layout tidy --apply` does it",
            v["moves"], v["renames"]
        );
    }
    let workspaces = v["workspaces"].as_array().cloned().unwrap_or_default();
    if workspaces.is_empty() {
        let _ = writeln!(
            out,
            "  no live planner, worker or reviewer pane of herd's to group"
        );
    }
    for w in workspaces {
        let _ = writeln!(out, "workspace {} ({})", s(&w["label"]), s(&w["workspace"]));
        for g in w["groups"].as_array().cloned().unwrap_or_default() {
            let tabs = g["tabs"].as_array().cloned().unwrap_or_default();
            let state = if g["in_place"] == true {
                "in place".to_string()
            } else if applied {
                format!("regrouped into {} tab(s)", tabs.len())
            } else {
                format!("moves into {} tab(s)", tabs.len())
            };
            let _ = writeln!(out, "  {}: {state}", s(&g["label"]));
            for t in tabs {
                let _ = writeln!(out, "    tab \"{}\"", s(&t["label"]));
                for p in t["panes"].as_array().cloned().unwrap_or_default() {
                    let place = match p["split"].as_object() {
                        None => "first pane".to_string(),
                        Some(sp) => {
                            let other = sp.get("pane").and_then(Value::as_str).unwrap_or("?");
                            match sp.get("direction").and_then(Value::as_str) {
                                Some("down") => format!("below {other}"),
                                _ => format!("right of {other}"),
                            }
                        }
                    };
                    let _ = writeln!(
                        out,
                        "      {:<10} {:<14} {:<16} from tab \"{}\", named \"{}\"",
                        s(&p["pane"]),
                        s(&p["name"]),
                        place,
                        s(&p["from"]),
                        s(&p["label"])
                    );
                }
            }
        }
        let left = w["left_alone"].as_array().cloned().unwrap_or_default();
        if !left.is_empty() {
            let ids: Vec<String> = left.iter().map(s).collect();
            let _ = writeln!(
                out,
                "  left where they are: {} other pane(s) ({})",
                ids.len(),
                ids.join(", ")
            );
        }
    }
    let closes = v["closes"].as_array().cloned().unwrap_or_default();
    if !closes.is_empty() && !applied {
        let names: Vec<String> = closes.iter().map(|c| format!("\"{}\"", s(c))).collect();
        let _ = writeln!(out, "tabs that close as they empty: {}", names.join(", "));
    }
    for e in v["errors"].as_array().cloned().unwrap_or_default() {
        let _ = writeln!(out, "not done: {}", s(&e));
    }
    out
}

/// `herd pr-session REPO NUM [--task ci|conflict|comments|review] [--workspace W] [--harness H]
/// [--perm P] [--model M]` (cli.md section 2): `pr_session.start`. A bare repository name gets
/// the profile's `[forge].default_owner`. Task `review` starts a reviewer, the others (default
/// `review`, as v1) a worker, in a worktree of the PR's branch. May exit 8.
fn pr_session(cli: &Cli, rest: &[String]) -> u8 {
    const USE: &str = "herd pr-session REPO NUM [--task ci|conflict|comments|review] \
                       [--workspace W] [--harness H] [--perm P] [--model M]";
    let a = Args::parse(
        rest,
        &["--task", "--workspace", "--harness", "--perm", "--model"],
    );
    let [repo, num] = a.pos.as_slice() else {
        return usage(USE);
    };
    let Ok(n) = num.trim_start_matches('#').parse::<i64>() else {
        return usage(USE);
    };
    let repo = if repo.contains('/') {
        repo.clone()
    } else {
        match default_owner(cli) {
            Some(o) => format!("{o}/{repo}"),
            None => {
                return cli.fail(
                    &ErrorBody::bad_param(
                        "repo",
                        "a bare repository name needs [forge].default_owner",
                    )
                    .next("herd pr-session OWNER/REPO NUM"),
                )
            }
        }
    };
    let mut p = Map::new();
    p.insert("repo".into(), json!(repo));
    p.insert("pr".into(), json!(n));
    p.insert(
        "task".into(),
        json!(a.val("--task").unwrap_or_else(|| "review".into())),
    );
    for (flag, key) in [
        ("--workspace", "workspace"),
        ("--harness", "harness"),
        ("--perm", "perm"),
        ("--model", "model"),
    ] {
        if let Some(v) = a.val(flag) {
            p.insert(key.into(), json!(v));
        }
    }
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::PrSessionStart, &p) {
        return cli.fail(&e);
    }
    cli.submit(CommandKind::PrSessionStart, p, false)
}

/// `[forge].default_owner` of the acknowledged profile, for a bare repository name.
fn default_owner(cli: &Cli) -> Option<String> {
    let a = herd_profile::ActiveProfile::load_acked(&cli.home).ok()?;
    a.profile
        .map(|p| p.forge.default_owner)
        .filter(|o| !o.is_empty())
}

/// `herd refresh PLAN` (v1's verb, cli.md section 2): `facts.refresh {plan}`, then the plan's
/// items with their PRs as the forge last read them. herdd records merges itself.
fn refresh(cli: &Cli, rest: &[String]) -> u8 {
    let Some(plan) = rest.first().filter(|p| !p.starts_with('-')) else {
        return usage("herd refresh PLAN");
    };
    let id = cli.g.id.clone().unwrap_or_else(new_id);
    let p = CmdSubmitParams {
        id,
        kind: CommandKind::FactsRefresh.as_str().to_string(),
        params: to_map(json!({"plan": plan})),
        expires_at: None,
        wait_ms: None,
        dry_run: false,
    };
    // A refresh waits for GitHub: up to the gh timeout.
    let wait = Duration::from_millis(cli.g.timeout.unwrap_or(60_000));
    let refreshed = match cli.call(
        methods::CMD_SUBMIT,
        to_map(serde_json::to_value(&p).unwrap_or_default()),
        wait,
    ) {
        Ok(v) => v["command"]["result"].clone(),
        Err(e) => return cli.fail(&e),
    };
    let items = match cli.call(
        methods::ITEMS_LIST,
        to_map(json!({"plan": plan})),
        cli.timeout(),
    ) {
        Ok(v) => v,
        Err(e) => return cli.fail(&e),
    };
    if cli.g.json {
        println!("{}", json!({"refresh": refreshed, "items": items["items"]}));
        return exit::OK;
    }
    let state = if refreshed["refreshed"] == true {
        "read from the forge now".to_string()
    } else {
        format!(
            "not read now: {}",
            refreshed["why"].as_str().unwrap_or("the forge is off")
        )
    };
    println!("plan: {plan} ({state})");
    for i in items["items"].as_array().cloned().unwrap_or_default() {
        let pr = match (i["repo"].as_str(), i["pr"].as_i64()) {
            (Some(r), Some(n)) => format!("{r}#{n}"),
            _ => "no PR yet".into(),
        };
        let head = i["head_sha"]
            .as_str()
            .map(|h| format!(" at {}", h.chars().take(7).collect::<String>()))
            .unwrap_or_default();
        println!(
            "  - {}: {} · {}{head}",
            i["id"].as_str().unwrap_or_default(),
            i["state"].as_str().unwrap_or_default(),
            pr
        );
    }
    exit::OK
}

fn board(cli: &Cli) -> u8 {
    match cli.call(methods::BOARD_GET, Map::new(), cli.timeout()) {
        Ok(v) => {
            cli.print(&v, |v| {
                let b: BoardResult = serde_json::from_value(v.clone()).unwrap_or_default();
                let mut out = format!(
                    "herd {} (herdr {}){}\n",
                    b.profile,
                    b.herdr,
                    if b.paused { ", paused" } else { "" }
                );
                if b.forge != "ok" && !b.forge.is_empty() {
                    out.push_str(&format!(
                        "forge {}{}\n",
                        b.forge,
                        b.forge_why
                            .as_ref()
                            .map(|w| format!(": {w}"))
                            .unwrap_or_default()
                    ));
                }
                for (name, rows) in [
                    ("needs_you", &b.sections.needs_you),
                    ("finished", &b.sections.finished),
                    ("safe_to_close", &b.sections.safe_to_close),
                    ("working", &b.sections.working),
                    ("idle", &b.sections.idle),
                ] {
                    if rows.is_empty() {
                        continue;
                    }
                    out.push_str(&format!("{name}:\n"));
                    for r in rows {
                        out.push_str(&format!(
                            "  {} {} {}\n",
                            r.key,
                            r.why.clone().unwrap_or_default(),
                            r.text.clone().unwrap_or_default()
                        ));
                    }
                }
                if !b.orphans.is_empty() {
                    out.push_str("orphans:\n");
                    for o in &b.orphans {
                        out.push_str(&format!(
                            "  {} {} {}\n",
                            o["item"].as_str().unwrap_or_default(),
                            o["pr"].as_str().unwrap_or_default(),
                            o["why"].as_str().unwrap_or_default()
                        ));
                    }
                }
                if !b.web_session {
                    out.push_str("no web session: run `herd web open`\n");
                }
                out.trim_end().to_string()
            });
            exit::OK
        }
        Err(e) => cli.fail(&e),
    }
}

fn version(cli: &Cli) -> u8 {
    let daemon = cli.call(methods::HELLO, Map::new(), cli.timeout()).ok();
    let v = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "api": herd_protocol::API,
        "rev": herd_protocol::REV,
        "engine": "sqlite",
        "extensions": ext::list(),
        "daemon": daemon,
    });
    cli.print(&v, |v| {
        format!(
            "herd {} (api {}, rev {}, store sqlite); daemon: {}",
            env!("CARGO_PKG_VERSION"),
            herd_protocol::API,
            herd_protocol::REV,
            if v["daemon"].is_null() {
                "not reachable".to_string()
            } else {
                v["daemon"]["daemon"].to_string()
            }
        )
    });
    exit::OK
}

fn daemon(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(rest, &["--herdr-socket", "--web-code-file"]);
    let code_file = a.val("--web-code-file").map(PathBuf::from);
    // The web code in a file skips the one human step of `herd web open` (any local
    // process that can call web.open can then read it). A development aid only: a release
    // build refuses it, a debug build says so loudly.
    if code_file.is_some() {
        if !cfg!(debug_assertions) {
            eprintln!(
                "herd: --web-code-file is a development aid and is refused by a release build"
            );
            return exit::USAGE;
        }
        eprintln!(
            "herd: WARNING: --web-code-file writes the owner's one-time web code to a file; any \
             process that can reach the socket gets owner rights. Never use it for a daemon \
             agents talk to."
        );
    }
    crate::daemon_main(
        cli.home.clone(),
        a.val("--herdr-socket").map(PathBuf::from),
        code_file,
    )
}

fn whoami(cli: &Cli) -> u8 {
    match cli.call(methods::WHOAMI, Map::new(), cli.timeout()) {
        Ok(v) => {
            cli.print(&v, |v| {
                let w: WhoamiResult = serde_json::from_value(v.clone()).unwrap_or_default();
                match &w.session {
                    Some(s) => format!(
                        "{} {} (role {}, item {}, plan {})",
                        w.actor.kind,
                        s.id,
                        w.role.clone().unwrap_or_else(|| "-".into()),
                        w.item.clone().unwrap_or_else(|| "-".into()),
                        w.plan.clone().unwrap_or_else(|| "-".into())
                    ),
                    None => w.actor.kind.clone(),
                }
            });
            exit::OK
        }
        Err(e) => cli.fail(&e),
    }
}

fn event_line(e: &WireEvent) -> String {
    let subj = [&e.subject.plan, &e.subject.item, &e.subject.session]
        .iter()
        .filter_map(|s| s.as_deref())
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "{} {} {} {} {}",
        e.cursor, e.kind, e.actor.kind, subj, e.payload
    )
}

/// `herd notices [--since CURSOR | --all] [--limit N] [--follow]` (cli.md section 6): the
/// bridge's notices, each a [`Notice`]. A plain `events.read` or `events.follow` of
/// `notice.raised`, with no consumer and no ack: it never moves a cursor and has nothing to
/// write with, so any other flag is refused.
fn notices(cli: &Cli, rest: &[String]) -> u8 {
    const USE: &str = "herd notices [--since CURSOR | --all] [--limit N] [--follow]";
    let a = Args::parse(rest, &["--since", "--limit"]);
    let known = a.flags.iter().all(|f| f == "--all" || f == "--follow")
        && a.vals.keys().all(|k| k == "--since" || k == "--limit");
    if !a.pos.is_empty() || !known || (a.flag("--all") && a.val("--since").is_some()) {
        return usage(USE);
    }
    let since = a
        .val("--since")
        .unwrap_or_else(|| if a.flag("--all") { "0" } else { "head" }.to_string());
    let kinds = vec!["notice.raised".to_string()];
    if a.flag("--follow") {
        let p = EventsFollowParams {
            since: Some(since.clone()),
            kinds,
            ..Default::default()
        };
        let req = cli.request(methods::EVENTS_FOLLOW, to_map(json!(p)));
        let mut last = since;
        let r = client::follow(&cli.home.socket(), &req, |line| {
            if let Some(n) = serde_json::from_slice::<FollowLine>(line)
                .ok()
                .and_then(|l| Notice::from_event(&l.event))
            {
                last = n.cursor.clone();
                if cli.g.jsonl || cli.g.json {
                    println!("{}", json!(n));
                } else {
                    println!("{}", notice_line(&n));
                }
            }
            true
        });
        return match r {
            Ok(Response::Err { error, .. }) => {
                gap_hint(&error);
                cli.fail(&error)
            }
            Ok(_) => {
                eprintln!("next: {last}");
                exit::UNAVAILABLE
            }
            Err(e) => cli.fail(&e.to_error()),
        };
    }
    let p = EventsReadParams {
        since: Some(since),
        limit: a.val("--limit").and_then(|s| s.parse().ok()),
        kinds,
        ..Default::default()
    };
    match cli.call(methods::EVENTS_READ, to_map(json!(p)), cli.timeout()) {
        Ok(v) => {
            let r: EventsReadResult = serde_json::from_value(v).unwrap_or_default();
            let out = NoticesResult {
                schema: BRIDGE_SCHEMA,
                notices: r.events.iter().filter_map(Notice::from_event).collect(),
                next: r.next,
            };
            if cli.g.json {
                println!("{}", json!(out));
            } else if cli.g.jsonl {
                for n in &out.notices {
                    println!("{}", json!(n));
                }
                eprintln!("next: {}", out.next);
            } else {
                for n in &out.notices {
                    println!("{}", notice_line(n));
                }
                println!("next: {}", out.next);
            }
            exit::OK
        }
        Err(e) => {
            gap_hint(&e);
            cli.fail(&e)
        }
    }
}

fn notice_line(n: &Notice) -> String {
    let about = [&n.plan, &n.item, &n.session]
        .into_iter()
        .flatten()
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    if about.is_empty() {
        format!("{} {} {}", n.cursor, n.kind, n.text)
    } else {
        format!("{} {} [{about}] {}", n.cursor, n.kind, n.text)
    }
}

/// On a gap, the cursor to read from instead (cli.md section 3, `herd events`).
fn gap_hint(e: &ErrorBody) {
    if e.code == ErrorCode::Gap {
        if let Some(h) = e.detail.get("head") {
            eprintln!("continue from: {h}");
        }
    }
}

fn events(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(
        rest,
        &[
            "--since",
            "--consumer",
            "--limit",
            "--kinds",
            "--plan",
            "--item",
            "--session",
            "--wait-timeout",
            "--ack",
        ],
    );
    if let Some(cursor) = a.val("--ack") {
        let consumer = a
            .val("--consumer")
            .or_else(ctx::herd_session)
            .unwrap_or_else(|| "local:default".into());
        let p = EventsAckParams { consumer, cursor };
        return match cli.call(methods::EVENTS_ACK, to_map(json!(p)), cli.timeout()) {
            Ok(v) => {
                cli.print(&v, |v| format!("{} at {}", v["consumer"], v["cursor"]));
                exit::OK
            }
            Err(e) => cli.fail(&e),
        };
    }
    let kinds: Vec<String> = a
        .val("--kinds")
        .map(|k| {
            k.split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let filtered = !kinds.is_empty()
        || a.val("--plan").is_some()
        || a.val("--item").is_some()
        || a.val("--session").is_some();
    let explicit = a.val("--since").is_some() || a.val("--consumer").is_some() || a.flag("--all");
    let inbox = !filtered && !explicit;
    let ack = (inbox || a.val("--consumer").is_some()) && !filtered && !a.flag("--no-ack");
    if a.flag("--follow") {
        let p = EventsFollowParams {
            since: a.val("--since").or_else(|| {
                (!a.flag("--all") && a.val("--consumer").is_none()).then(|| "head".to_string())
            }),
            consumer: a.val("--consumer"),
            kinds,
            plan: a.val("--plan"),
            item: a.val("--item"),
            session: a.val("--session"),
            inbox,
        };
        let req = cli.request(methods::EVENTS_FOLLOW, to_map(json!(p)));
        let mut last = String::new();
        let r = client::follow(&cli.home.socket(), &req, |line| {
            if let Ok(l) = serde_json::from_slice::<FollowLine>(line) {
                last = l.event.cursor.clone();
                if cli.g.jsonl || cli.g.json {
                    println!("{}", json!(l.event));
                } else {
                    println!("{}", event_line(&l.event));
                }
            }
            true
        });
        return match r {
            Ok(Response::Err { error, .. }) => cli.fail(&error),
            Ok(_) => {
                eprintln!("next: {last}");
                exit::UNAVAILABLE
            }
            Err(e) => cli.fail(&e.to_error()),
        };
    }
    let wait = a.flag("--wait");
    let wait_s: u64 = a
        .val("--wait-timeout")
        .and_then(|s| s.parse().ok())
        .unwrap_or(540);
    let p = EventsReadParams {
        since: a
            .val("--since")
            .or_else(|| a.flag("--all").then(|| "0".to_string())),
        consumer: a.val("--consumer"),
        limit: a.val("--limit").and_then(|s| s.parse().ok()),
        kinds,
        plan: a.val("--plan"),
        item: a.val("--item"),
        session: a.val("--session"),
        inbox,
        ack,
        wait_ms: wait.then_some(wait_s * 1000),
    };
    let timeout = if wait {
        Duration::from_millis(wait_s * 1000 + 5000)
    } else {
        cli.timeout()
    };
    match cli.call(methods::EVENTS_READ, to_map(json!(p)), timeout) {
        Ok(v) => {
            let r: EventsReadResult = serde_json::from_value(v.clone()).unwrap_or_default();
            if cli.g.json {
                println!("{v}");
            } else {
                for e in &r.events {
                    if cli.g.jsonl {
                        println!("{}", json!(e));
                    } else {
                        println!("{}", event_line(e));
                    }
                }
                if !cli.g.jsonl {
                    println!("next: {}", r.next);
                }
            }
            if wait && r.events.is_empty() {
                exit::TIMEOUT
            } else {
                exit::OK
            }
        }
        Err(e) => {
            if e.code == ErrorCode::Gap {
                if let Some(h) = e.detail.get("head") {
                    eprintln!("continue from: {h}");
                }
            }
            cli.fail(&e)
        }
    }
}

/// `herd ask -m TEXT` (cli.md section 3): the session needs the owner. A
/// `session.report {event: blocked, blocked_kind: question}` for the calling session; the
/// row shows under `needs_you` until the session next works.
fn ask(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(rest, &["-m"]);
    let text = a
        .val("-m")
        .or_else(|| (!a.pos.is_empty()).then(|| a.pos.join(" ")));
    let who = match cli.call(methods::WHOAMI, Map::new(), cli.timeout()) {
        Ok(v) => v,
        Err(e) => return cli.fail(&e),
    };
    let harness = who
        .pointer("/session/harness")
        .and_then(Value::as_str)
        .filter(|_| who["actor"]["kind"] == "session")
        .map(str::to_string);
    let Some(harness) = harness else {
        // cli.md section 1 "No session": the agent is not one herd knows, so nobody would see
        // the question. It says so in words an agent passes on to the person at its terminal.
        let e =
            ErrorBody::new(ErrorCode::NotFound, NOT_A_HERD_SESSION).detail("session", Value::Null);
        if cli.g.json {
            println!("{}", json!({ "error": e }));
        }
        eprintln!("{NOT_A_HERD_SESSION}");
        return e.exit_code();
    };
    let mut p = Map::new();
    p.insert("harness".into(), json!(harness));
    p.insert("event".into(), json!("blocked"));
    p.insert("blocked_kind".into(), json!("question"));
    // Marks the report as herd ask's, so herdd can tell a question the
    // owner answers from a permission prompt.
    p.insert("source".into(), json!("ask"));
    if let Some(t) = text {
        p.insert("text".into(), json!(t));
    }
    match cli.call(methods::SESSION_REPORT, p, cli.timeout()) {
        Ok(v) => {
            cli.print(&v, |_| String::new());
            eprintln!("herd: the owner sees your question; stop here until they answer");
            exit::OK
        }
        Err(e) => cli.fail(&e),
    }
}

const NOT_A_HERD_SESSION: &str =
    "This pane is not a herd session. Stop and tell the person at this terminal.";

/// `herd done [-m TEXT] [-] [< report]` (cli.md section 3): `session.finish` for the calling
/// session; spoolable. Standard input is read as the session's report only without `-m`
/// (and then only when it is not a terminal) or with `-`, so `herd done -m TEXT` never
/// waits for standard input to close.
fn done(cli: &Cli, rest: &[String]) -> u8 {
    const USE: &str = "herd done [-m TEXT] [-] [< report]";
    let a = Args::parse(rest, &["-m"]);
    let dash = match a.pos.as_slice() {
        [] => false,
        [d] if d == "-" => true,
        _ => return usage(USE),
    };
    // Only a session herd started can finish. The CLI checks the context before herdd or
    // the spool sees the call, so a shell gets exit 5 whether herdd is up or down (a
    // spooled finish from a shell would only be rejected at replay).
    if ctx::herd_session().is_none() || ctx::pane().is_none() {
        return cli.fail(
            &ErrorBody::new(
                ErrorCode::NotFound,
                "not a herd session: `herd done` is for a session herd started",
            )
            .detail("session", Value::Null),
        );
    }
    let mut p = Map::new();
    let text = a.val("-m");
    let body = if dash {
        read_stdin()
    } else if text.is_none() {
        piped_stdin()
    } else {
        None
    };
    if let Some(t) = text {
        p.insert("text".into(), json!(t));
    }
    if let Some(body) = body {
        p.insert("body".into(), json!(body));
    }
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::SessionFinish, &p) {
        return cli.fail(&e);
    }
    cli.submit(CommandKind::SessionFinish, p, false)
}

/// Standard input when it is not a terminal and holds more than white space.
fn piped_stdin() -> Option<String> {
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() {
        return None;
    }
    read_stdin()
}

/// Standard input to its end, when it holds more than white space.
fn read_stdin() -> Option<String> {
    let mut body = String::new();
    let _ = std::io::stdin().lock().read_to_string(&mut body);
    (!body.trim().is_empty()).then_some(body)
}

/// `herd item verdict REF merge|fix --sha SHA [-m TEXT]` (cli.md section 2), with the
/// evidence table on standard input when it is not a terminal.
fn verdict(cli: &Cli, rest: &[String]) -> u8 {
    const USE: &str = "herd item verdict REF merge|fix --sha SHA [-m TEXT] [< evidence table]";
    let a = Args::parse(rest, &["--sha", "-m"]);
    let (Some(r), Some(v), Some(sha)) = (a.pos.first(), a.pos.get(1), a.val("--sha")) else {
        return usage(USE);
    };
    if a.pos.len() > 2 {
        return usage(USE);
    }
    let mut p = Map::new();
    p.insert("item".into(), json!(r));
    p.insert("verdict".into(), json!(v));
    // Commit ids are compared in lower case.
    p.insert("sha".into(), json!(sha.to_ascii_lowercase()));
    if let Some(t) = a.val("-m") {
        p.insert("note".into(), json!(t));
    }
    if let Some(text) = piped_stdin() {
        match evidence_table(&text) {
            Ok(rows) => {
                p.insert("evidence".into(), Value::Array(rows));
            }
            Err(why) => {
                eprintln!("herd: the evidence table on standard input: {why}");
                eprintln!("{EVIDENCE_FORM}");
                return usage(USE);
            }
        }
    }
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::ItemVerdict, &p) {
        return cli.fail(&e);
    }
    cli.submit(CommandKind::ItemVerdict, p, false)
}

/// What an evidence table looks like (agents.md, "An independent review").
const EVIDENCE_FORM: &str = "It is a Markdown table:\n\
    | Criterion | Proof | Result |\n\
    | --- | --- | --- |\n\
    | <a Done when bullet of the note, as it is> | <a test, a command and its output, a file:line> | pass |";

/// The rows of a Markdown evidence table: a `Criterion | Proof | Result` header, the line
/// under it, then one row per criterion with `pass` or `fail`. Lines that don't start with `|`
/// are left aside; `\|` is a `|` inside a cell.
fn evidence_table(text: &str) -> Result<Vec<Value>, String> {
    let mut lines = text
        .lines()
        .enumerate()
        .filter(|(_, l)| l.trim_start().starts_with('|'));
    let Some((_, head)) = lines.next() else {
        return Err("no table".into());
    };
    let head: Vec<String> = cells(head).iter().map(|c| c.to_lowercase()).collect();
    if head != ["criterion", "proof", "result"] {
        return Err("the header is not `| Criterion | Proof | Result |`".into());
    }
    match lines.next() {
        Some((_, l))
            if cells(l).iter().all(|c| {
                let c = c.trim_matches(':');
                c.len() >= 3 && c.bytes().all(|b| b == b'-')
            }) => {}
        _ => return Err("no `| --- | --- | --- |` line under the header".into()),
    }
    let mut rows = Vec::new();
    for (n, l) in lines {
        let line = n + 1;
        let c = cells(l);
        let [criterion, proof, result] = c.as_slice() else {
            return Err(format!("line {line} has {} cells, not 3", c.len()));
        };
        if criterion.is_empty() || proof.is_empty() {
            return Err(format!("line {line} needs a criterion and its proof"));
        }
        let result = result.to_lowercase();
        if result != "pass" && result != "fail" {
            return Err(format!(
                "line {line}: the result is pass or fail, not {result:?}"
            ));
        }
        rows.push(json!({"criterion": criterion, "proof": proof, "result": result}));
    }
    if rows.is_empty() {
        return Err("the table has no rows".into());
    }
    Ok(rows)
}

/// The cells of one table line, trimmed, with `\|` read as `|`.
fn cells(line: &str) -> Vec<String> {
    let l = line.trim();
    let l = l.strip_prefix('|').unwrap_or(l);
    let l = l
        .strip_suffix('|')
        .filter(|r| !r.ends_with('\\'))
        .unwrap_or(l);
    let mut out = Vec::new();
    let mut cell = String::new();
    let mut chars = l.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                chars.next();
                cell.push('|');
            }
            '|' => out.push(std::mem::take(&mut cell)),
            c => cell.push(c),
        }
    }
    out.push(cell);
    out.iter().map(|c| c.trim().to_string()).collect()
}

/// stderr for a verdict that was recorded but does not count, or a `merge` herd counted as
/// `fix`.
fn explain_verdict(c: &WireCommand) {
    if let Some(why) = c.result.as_ref().and_then(|r| r["downgraded"].as_str()) {
        eprintln!(
            "herd: the merge counts as fix: {why}. Give the verdict again with a row for each \
             \"Done when\" bullet of the item's note, each with its proof and pass."
        );
    }
    let Some(r) = c.result.as_ref().filter(|r| r["counted"] == false) else {
        return;
    };
    let sha = c.params["sha"].as_str().unwrap_or("");
    let min = herd_protocol::kinds::VERDICT_SHA_MIN_PREFIX;
    match r["head"].as_str() {
        // Too short to name a commit: it says nothing about which commit was reviewed.
        Some(_) if sha.len() < min => eprintln!(
            "herd: the verdict is recorded but does not count: --sha {sha} is too short. Give \
             at least {min} characters of the commit you reviewed and give the verdict again."
        ),
        Some(head) => eprintln!(
            "herd: the verdict is recorded but does not count: the head of the item is \
             {head}, not {sha}. Review the head and give the verdict again."
        ),
        None => eprintln!(
            "herd: the verdict is recorded but does not count: herd has no forge or git data \
             for this item yet (no PR recorded, or the forge has not read it), so it cannot \
             check {sha} against the head. The item is unchanged; the planner (and, for fix, \
             the worker) still see the verdict."
        ),
    }
}

/// `herd tell SESSION|REF|PLAN -m TEXT` (cli.md section 3): `message.post`. herdd resolves
/// the target (a session id, agent name or pane, an item's live worker, a plan's planner)
/// and decides who may post: a session inside its own plan and the owner. A caller that is
/// no herd session (`local`) is refused (exit 3). The message is stored, never typed.
fn tell(cli: &Cli, rest: &[String]) -> u8 {
    const USE: &str = "herd tell SESSION|REF|PLAN -m TEXT";
    let a = Args::parse(rest, &["-m"]);
    let ([to], Some(text)) = (a.pos.as_slice(), a.val("-m")) else {
        return usage(USE);
    };
    post_message(cli, to, &text)
}

/// `herd notify-planner PLAN MESSAGE [--wait-ms N]` (cli.md section 3): the v1 alias of
/// `herd tell PLAN -m MESSAGE`. `--wait-ms` is accepted and ignored.
fn notify_planner(cli: &Cli, rest: &[String]) -> u8 {
    const USE: &str = "herd notify-planner PLAN MESSAGE [--wait-ms N]";
    let a = Args::parse(rest, &["--wait-ms", "-m"]);
    let text = match (a.pos.get(1..), a.val("-m")) {
        (_, Some(t)) if a.pos.len() == 1 => t,
        (Some(words), None) if !words.is_empty() => words.join(" "),
        _ => return usage(USE),
    };
    post_message(cli, &a.pos[0], &text)
}

fn post_message(cli: &Cli, to: &str, text: &str) -> u8 {
    let mut p = Map::new();
    p.insert("to".into(), json!(to));
    p.insert("text".into(), json!(text));
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::MessagePost, &p) {
        return cli.fail(&e);
    }
    let code = cli.submit(CommandKind::MessagePost, p, false);
    if code == exit::REFUSED {
        eprintln!(
            "herd: refused: messages go only from a session herd started to another session \
             herd started in the same plan, and to a reviewer only from its plan's planner; \
             from a shell, use the web app"
        );
    }
    code
}

fn milestone(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(rest, &["-m", "--commit", "--reason"]);
    let Some(m) = a.pos.first() else {
        return usage(
            "herd milestone draft|blocked|unblocked|ready [REF] [-m TEXT] [--commit SHA]",
        );
    };
    let mut p = Map::new();
    p.insert("milestone".into(), json!(m));
    if let Some(r) = a.pos.get(1) {
        p.insert("item".into(), json!(r));
    }
    if let Some(t) = a.val("-m") {
        p.insert("text".into(), json!(t));
    }
    if let Some(c) = a.val("--commit") {
        p.insert("commit".into(), json!(c));
    }
    if a.flag("--force") {
        p.insert("force".into(), json!(true));
        if let Some(r) = a.val("--reason") {
            p.insert("reason".into(), json!(r));
        }
    }
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::ItemMilestone, &p) {
        return cli.fail(&e);
    }
    cli.submit(CommandKind::ItemMilestone, p, false)
}

fn report(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(rest, &[]);
    let mut body = String::new();
    let _ = std::io::stdin().read_to_string(&mut body);
    let mut p = Map::new();
    p.insert("body".into(), json!(body));
    if let Some(r) = a.pos.first() {
        p.insert("item".into(), json!(r));
    }
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::ItemReport, &p) {
        return cli.fail(&e);
    }
    cli.submit(CommandKind::ItemReport, p, false)
}

fn item(cli: &Cli, rest: &[String]) -> u8 {
    let sub = rest.first().map(String::as_str).unwrap_or("");
    let rest = if rest.is_empty() { &[][..] } else { &rest[1..] };
    match sub {
        "add" => {
            let a = Args::parse(
                rest,
                &[
                    "--title",
                    "--kind",
                    "--repo",
                    "--depends-on",
                    "--note",
                    "--harness",
                    "--perm",
                    "--model",
                ],
            );
            let (Some(plan), Some(key)) = (a.pos.first(), a.pos.get(1)) else {
                return usage("herd item add PLAN KEY --title T [--kind pr|direct|research|task]");
            };
            let mut p = Map::new();
            p.insert("plan".into(), json!(plan));
            p.insert("key".into(), json!(key));
            for (flag, key) in [
                ("--title", "title"),
                ("--kind", "kind"),
                ("--repo", "repo"),
                ("--note", "note_path"),
                ("--harness", "harness"),
                ("--perm", "perm"),
                ("--model", "model"),
            ] {
                if let Some(v) = a.val(flag) {
                    p.insert(key.into(), json!(v));
                }
            }
            if let Some(d) = a.val("--depends-on") {
                p.insert(
                    "depends_on".into(),
                    json!(d.split(',').filter(|s| !s.is_empty()).collect::<Vec<_>>()),
                );
            }
            if let Err(e) = herd_protocol::kinds::check_params(CommandKind::ItemCreate, &p) {
                return cli.fail(&e);
            }
            cli.submit(CommandKind::ItemCreate, p, false)
        }
        "set" => {
            let a = Args::parse(rest, &["--depends-on"]);
            let Some(r) = a.pos.first() else {
                return usage("herd item set REF k=v ...");
            };
            let mut set = Map::new();
            for kv in &a.pos[1..] {
                match kv.split_once('=') {
                    Some((k, v)) => {
                        set.insert(k.to_string(), json!(v));
                    }
                    None => return usage("herd item set REF k=v ..."),
                }
            }
            let mut p = Map::new();
            p.insert("item".into(), json!(r));
            p.insert("set".into(), Value::Object(set));
            if let Some(d) = a.val("--depends-on") {
                let (add, rm): (Vec<&str>, Vec<&str>) = d
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .partition(|s| !s.starts_with('-'));
                let add: Vec<&str> = add.iter().map(|s| s.trim_start_matches('+')).collect();
                let rm: Vec<&str> = rm.iter().map(|s| s.trim_start_matches('-')).collect();
                p.insert("deps_add".into(), json!(add));
                p.insert("deps_remove".into(), json!(rm));
            }
            if let Err(e) = herd_protocol::kinds::check_params(CommandKind::ItemSet, &p) {
                return cli.fail(&e);
            }
            cli.submit(CommandKind::ItemSet, p, false)
        }
        "threads" => threads(cli, rest),
        "verdict" => verdict(cli, rest),
        "show" => {
            let Some(r) = rest.first() else {
                return usage("herd item show REF");
            };
            match cli.call(
                methods::ITEMS_GET,
                to_map(json!({"item": r})),
                cli.timeout(),
            ) {
                Ok(v) => {
                    cli.print(&v, |v| {
                        let i = &v["item"];
                        let mut out = format!(
                            "{} {} [{}] {}",
                            i["id"], i["state"], i["done_rule"], i["title"]
                        );
                        // With lanes in policy.toml (or a forced Lit): the item's light,
                        // and every hold that forces it Lit.
                        if let Some(why) = i["lane"]["why"].as_str() {
                            out.push_str(&format!(
                                "\nlight: {} ({why})",
                                i["lane"]["light"].as_str().unwrap_or("lit")
                            ));
                        }
                        out.push_str(&hold_lines(&i["lane"]["holds"]));
                        out
                    });
                    exit::OK
                }
                Err(e) => cli.fail(&e),
            }
        }
        "list" => {
            let a = Args::parse(rest, &["--plan", "--state"]);
            let mut p = Map::new();
            if let Some(pl) = a.val("--plan") {
                p.insert("plan".into(), json!(pl));
            }
            if let Some(s) = a.val("--state") {
                p.insert("state".into(), json!(s.split(',').collect::<Vec<_>>()));
            }
            if a.flag("--startable") {
                p.insert("startable".into(), json!(true));
            }
            match cli.call(methods::ITEMS_LIST, p, cli.timeout()) {
                Ok(v) => {
                    cli.print(&v, |v| {
                        v["items"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .map(|i| format!("{} {} {}", i["id"], i["state"], i["title"]))
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .unwrap_or_default()
                    });
                    exit::OK
                }
                Err(e) => cli.fail(&e),
            }
        }
        "lit" => lit(cli, rest),
        "close" => item_close(cli, rest),
        _ => usage("herd item add|set|show|list|threads|verdict|lit|close"),
    }
}

/// `herd item close REF [--reason TEXT]` (cli.md section 2): `item.close`. Yours alone, from
/// a shell or on the board; a session is refused (exit 3). It runs at once: an item with a
/// session at work on it, or a done one, fails (exit 6), and a closed one stays closed.
fn item_close(cli: &Cli, rest: &[String]) -> u8 {
    const USE: &str = "herd item close REF [--reason TEXT]";
    let a = Args::parse(rest, &["--reason"]);
    let [item] = a.pos.as_slice() else {
        return usage(USE);
    };
    let mut p = Map::new();
    p.insert("item".into(), json!(item));
    if let Some(r) = a.val("--reason") {
        p.insert("reason".into(), json!(r));
    }
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::ItemClose, &p) {
        return cli.fail(&e);
    }
    cli.submit(CommandKind::ItemClose, p, false)
}

/// What a done `item.close` says besides its status line: that the item was closed already,
/// and which items wait on it.
/// `herd register` from the pane of an agent herd did not start also files the agent's
/// adoption as the plan's planner (cli.md section 3): what came of it. Exit 8 while it waits
/// for the owner.
fn explain_adopt(c: &WireCommand) -> Option<u8> {
    let a = c.result.as_ref()?.get("adopt")?;
    let plan = c.params["plan"].as_str().unwrap_or_default();
    if let Some(e) = a.get("error") {
        eprintln!(
            "herd: this agent was not adopted as the planner of {plan}: {}",
            e["message"].as_str().unwrap_or_default()
        );
        return None;
    }
    let id = a["command"].as_str().unwrap_or_default();
    if a["status"] == "suggested" {
        eprintln!(
            "herd: adopting this agent as the planner of {plan} ({id}) is waiting for the owner: \
             approve it in the web app (`herd web open`)"
        );
        return Some(exit::WAITING);
    }
    eprintln!("herd: this agent is the planner of {plan} now ({id})");
    None
}

fn explain_close(c: &WireCommand) {
    let Some(r) = c.result.as_ref() else {
        return;
    };
    let item = c.params["item"].as_str().unwrap_or_default();
    if r["already"] == true {
        eprintln!("herd: {item} was closed already; nothing changed");
    }
    let waits: Vec<&str> = r["dependants"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if let Some(first) = waits.first() {
        eprintln!(
            "herd: {} {} on {item} and won't start while it is closed: drop the dependency \
             (herd item set {first} --depends-on -{item}) or close {} too",
            waits.join(", "),
            if waits.len() == 1 {
                "depends"
            } else {
                "depend"
            },
            if waits.len() == 1 { "it" } else { "them" },
        );
    }
}

const LIT_USE: &str = "herd item lit ITEM [--reason TEXT | --clear [--hold ID]...]";

/// One line per hold of a forced Lit, each after a line break: its id, its reason, what made
/// it, who and when. Empty for an item that is not forced Lit.
fn hold_lines(holds: &Value) -> String {
    let mut out = String::new();
    for h in holds.as_array().into_iter().flatten() {
        let who = match (h["by"]["kind"].as_str(), h["by"]["id"].as_str()) {
            (Some(kind), Some(id)) if !id.is_empty() => format!("{kind} {id}"),
            (Some(kind), _) => kind.to_string(),
            _ => "unknown".to_string(),
        };
        let made = match h["source"].as_str().unwrap_or_default() {
            // herd's own change is a plan note it read: said as the board says it, not as
            // "a change by herdd".
            "move" if h["by"]["kind"] == "herdd" => {
                "herd, when a plan note moved the item into a lane".to_string()
            }
            "move" => format!("herd, for a change by {who}"),
            "hard_stop" => {
                "herd, when the item's pull request changed a hard-stop file".to_string()
            }
            "band" => "herd, when the item's pull request went past its lane's band".to_string(),
            "breaker" => "herd, when a breaker tripped on the item".to_string(),
            "budget" => "herd, when the item spent another whole budget per item".to_string(),
            "force" => format!("lit.force by {who}"),
            "takeover" => format!("take over by {who}"),
            other => format!("{other}, by {who}"),
        };
        out.push_str(&format!(
            "\nhold {}: {} ({made}, {})",
            h["id"].as_str().unwrap_or_default(),
            h["reason"].as_str().unwrap_or_default(),
            h["at"].as_str().unwrap_or_default(),
        ));
    }
    out
}

/// Every value given for `flag`, in order (`--hold A --hold B`, `--hold=A`). `None` when one
/// `flag` has no value: it is the last word, another flag follows it, or `--hold=` names
/// nothing. A flag whose value was lost must not read as the flag never given.
fn every_val(rest: &[String], flag: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == flag {
            let v = rest.get(i + 1).filter(|v| !v.starts_with("--"))?;
            out.push(v.clone());
            i += 1;
        } else if let Some(v) = rest[i].strip_prefix(flag).and_then(|v| v.strip_prefix('=')) {
            if v.is_empty() {
                return None;
            }
            out.push(v.to_string());
        }
        i += 1;
    }
    Some(out)
}

/// `herd item lit` (cli.md section 2). Alone it lists the holds that force the item Lit.
/// `--reason` forces the item Lit (`lit.force`, a tightening: it applies at once), so no
/// switch of its lane applies to it; the hold is the caller's own. `--clear` asks to lift
/// the holds (`lit.clear`, a loosening: from a shell it waits for the owner's approve in the
/// web app, exit 8): every hold, or the ones `--hold` names.
fn lit(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(rest, &["--reason", "--hold"]);
    let (Some(item), 1) = (a.pos.first(), a.pos.len()) else {
        return usage(LIT_USE);
    };
    // `--clear --hold` with the id lost would otherwise ask to lift every hold.
    let Some(holds) = every_val(rest, "--hold") else {
        return usage(LIT_USE);
    };
    let mut p = Map::new();
    p.insert("item".into(), json!(item));
    let kind = match (a.val("--reason"), a.flag("--clear")) {
        (None, false) if holds.is_empty() => return lit_show(cli, item),
        (Some(reason), false) if holds.is_empty() => {
            p.insert("reason".into(), json!(reason));
            CommandKind::LitForce
        }
        (None, true) => {
            if !holds.is_empty() {
                let named: Vec<Value> = holds.iter().map(|id| json!({ "id": id })).collect();
                p.insert("holds".into(), json!(named));
            }
            CommandKind::LitClear
        }
        _ => return usage(LIT_USE),
    };
    if let Err(e) = herd_protocol::kinds::check_params(kind, &p) {
        return cli.fail(&e);
    }
    cli.submit(kind, p, false)
}

/// `herd item lit ITEM`: the holds that force the item Lit, one per line, or that none does.
fn lit_show(cli: &Cli, item: &str) -> u8 {
    match cli.call(
        methods::ITEMS_GET,
        to_map(json!({ "item": item })),
        cli.timeout(),
    ) {
        Ok(v) => {
            let i = &v["item"];
            let holds = match i["lane"]["holds"].as_array() {
                Some(h) => h.clone(),
                None => Vec::new(),
            };
            let out = json!({ "item": i["id"], "holds": holds });
            cli.print(&out, |out| {
                let id = out["item"].as_str().unwrap_or_default();
                let n = out["holds"].as_array().map(Vec::len).unwrap_or(0);
                let head = match n {
                    0 => format!("{id}: not forced Lit"),
                    1 => format!("{id}: forced Lit by 1 hold"),
                    n => format!("{id}: forced Lit by {n} holds"),
                };
                format!("{head}{}", hold_lines(&out["holds"]))
            });
            exit::OK
        }
        Err(e) => cli.fail(&e),
    }
}

/// `herd item threads [REF]` (cli.md section 2): the ids of the review threads that count, one
/// per line. Without forge data herdd answers `unsupported` (exit 7).
fn threads(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(rest, &[]);
    if a.pos.len() > 1 {
        return usage("herd item threads [REF]");
    }
    // The contracts call it bare: REF defaults to the caller's item.
    let r = match a.pos.first() {
        Some(r) => r.clone(),
        None => match cli.call(methods::WHOAMI, Map::new(), cli.timeout()) {
            Ok(w) => match w["item"]
                .as_str()
                .filter(|_| w["actor"]["kind"] == "session")
            {
                Some(i) => i.to_string(),
                None => {
                    return cli.fail(
                        &ErrorBody::new(
                            ErrorCode::NotFound,
                            "no item: the caller is not a session with an item; name the item",
                        )
                        .detail("item", Value::Null)
                        .next("herd item threads <plan/key>"),
                    )
                }
            },
            Err(e) => return cli.fail(&e),
        },
    };
    match cli.call(
        methods::ITEMS_GET,
        to_map(json!({"item": r, "threads": true})),
        cli.timeout(),
    ) {
        Ok(v) => {
            let ids: Vec<String> = v["threads"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let list = v["thread_list"].as_array().cloned().unwrap_or_default();
            if cli.g.json {
                println!(
                    "{}",
                    json!({"item": v["item"]["id"], "threads": ids, "list": list})
                );
            } else {
                // One thread per line: its id, then its file and line and its URL when the
                // forge gave them (tab-separated).
                for id in &ids {
                    let t = list.iter().find(|t| t["id"].as_str() == Some(id.as_str()));
                    let at = t.and_then(|t| t["path"].as_str()).map(|p| {
                        match t.and_then(|t| t["line"].as_i64()) {
                            Some(l) => format!("{p}:{l}"),
                            None => p.to_string(),
                        }
                    });
                    let url = t.and_then(|t| t["url"].as_str());
                    match (at, url) {
                        (None, None) => println!("{id}"),
                        (at, url) => println!(
                            "{id}\t{}\t{}",
                            at.unwrap_or_default(),
                            url.unwrap_or_default()
                        ),
                    }
                }
            }
            if ids.is_empty() {
                eprintln!("herd: no counted review thread is open");
            }
            exit::OK
        }
        Err(e) => cli.fail(&e),
    }
}

fn register(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(rest, &["--name", "--title"]);
    let Some(plan) = a.pos.first() else {
        return usage("herd register PLAN [--name N] [--create]");
    };
    let mut p = Map::new();
    p.insert("plan".into(), json!(plan));
    if a.flag("--create") {
        p.insert("create".into(), json!(true));
    }
    if let Some(n) = a.val("--name") {
        p.insert("name".into(), json!(n));
    }
    if let Some(t) = a.val("--title") {
        p.insert("title".into(), json!(t));
    }
    if let Some(hs) = ctx::from_env_in(Some(&cli.home)).harness_session {
        p.insert("harness_session".into(), json!(hs));
    }
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::PlanRegister, &p) {
        return cli.fail(&e);
    }
    cli.submit(CommandKind::PlanRegister, p, false)
}

/// The value flags of the verbs that submit `session.start`.
const START_FLAGS: &[&str] = &["--harness", "--perm", "--model", "--workspace", "--resume"];

/// `--resume` given without its harness session id: a usage error, never a fresh start.
fn resume_without_id(rest: &[String], a: &Args) -> bool {
    rest.iter().any(|r| r == "--resume") && a.val("--resume").is_none()
}

fn start_params(a: &Args, p: &mut Map<String, Value>) {
    for (flag, key) in [
        ("--harness", "harness"),
        ("--perm", "perm"),
        ("--model", "model"),
        ("--workspace", "workspace"),
        // data.md section 5: resume this harness session; a lost row that holds it (an
        // imported v1 planner or worker, say) starts again in place.
        ("--resume", "resume"),
    ] {
        if let Some(v) = a.val(flag) {
            p.insert(key.into(), json!(v));
        }
    }
    if a.flag("--force") {
        p.insert("force".into(), json!(true));
    }
}

fn spawn(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(rest, START_FLAGS);
    let Some(r) = a.pos.first() else {
        return usage(
            "herd spawn PLAN/KEY [--resume SID] [--harness H] [--perm P] [--model M] [--force] \
             [--dry-run]",
        );
    };
    if resume_without_id(rest, &a) {
        return usage("--resume SID: give the harness session id to resume");
    }
    let mut p = Map::new();
    p.insert("role".into(), json!("worker"));
    p.insert("item".into(), json!(r));
    if let Some((plan, _)) = r.split_once('/') {
        p.insert("plan".into(), json!(plan));
    }
    start_params(&a, &mut p);
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::SessionStart, &p) {
        return cli.fail(&e);
    }
    cli.submit(CommandKind::SessionStart, p, a.flag("--dry-run"))
}

fn plan(cli: &Cli, rest: &[String]) -> u8 {
    let mut flags = START_FLAGS.to_vec();
    flags.push("--title");
    let a = Args::parse(rest, &flags);
    let Some(plan) = a.pos.first() else {
        return usage(
            "herd plan PLAN [--create [--title T]] [--resume SID] [--harness H] [--perm P] \
             [--model M]",
        );
    };
    if resume_without_id(rest, &a) {
        return usage("--resume SID: give the harness session id to resume");
    }
    let dry_run = a.flag("--dry-run");
    if a.flag("--create") && !dry_run {
        if let Some(code) = create_plan(cli, plan, a.val("--title")) {
            return code;
        }
    }
    let mut p = Map::new();
    p.insert("role".into(), json!("planner"));
    p.insert("plan".into(), json!(plan));
    start_params(&a, &mut p);
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::SessionStart, &p) {
        return cli.fail(&e);
    }
    cli.submit(CommandKind::SessionStart, p, dry_run)
}

/// `herd plan --create`: makes the plan when herd has none by that id, as `herd register PLAN
/// --create` does from a shell (it names no planner, and leaves a plan that exists as it is).
/// Inside a herd session `plan.register` would make that session the planner, so it is
/// refused there. `Some(exit code)` when the plan could not be made.
fn create_plan(cli: &Cli, plan: &str, title: Option<String>) -> Option<u8> {
    if ctx::herd_session().is_some() {
        return Some(usage(
            "herd plan --create works from your own shell; inside a herd session use \
             herd register PLAN --create",
        ));
    }
    let mut p = Map::new();
    p.insert("plan".into(), json!(plan));
    p.insert("create".into(), json!(true));
    if let Some(t) = title {
        p.insert("title".into(), json!(t));
    }
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::PlanRegister, &p) {
        return Some(cli.fail(&e));
    }
    let submit = CmdSubmitParams {
        id: new_id(),
        kind: CommandKind::PlanRegister.as_str().to_string(),
        params: p,
        expires_at: None,
        wait_ms: None,
        dry_run: false,
    };
    let params = to_map(serde_json::to_value(&submit).unwrap_or_default());
    match cli.call(methods::CMD_SUBMIT, params, cli.timeout()) {
        Ok(r) if r["command"]["status"] == "done" => None,
        Ok(r) => {
            let c = &r["command"];
            eprintln!(
                "herd: the plan {plan} was not made: plan.register {}{}",
                c["status"].as_str().unwrap_or("did not finish"),
                c["reason"]
                    .as_str()
                    .map(|x| format!(": {x}"))
                    .unwrap_or_default()
            );
            Some(exit::ERROR)
        }
        Err(e) => Some(cli.fail(&e)),
    }
}

/// `herd desk [--no-focus] [--resume SID]` (cli.md section 2): `pane.focus` of the desk
/// session herd started when one is live, else `session.start {role: "desk"}`. With
/// `--resume` it always submits the start, resuming that harness session (a lost desk row
/// that holds it starts again in place). `--no-focus` leaves a live desk where it is.
fn desk(cli: &Cli, rest: &[String]) -> u8 {
    const USE: &str = "herd desk [--no-focus] [--resume SID] [--harness H] [--perm P] [--model M]";
    let a = Args::parse(rest, START_FLAGS);
    if !a.pos.is_empty() || resume_without_id(rest, &a) {
        return usage(USE);
    }
    if a.val("--resume").is_none() {
        let listed = match cli.call(
            methods::SESSIONS_LIST,
            to_map(json!({"states": ["starting", "live"]})),
            cli.timeout(),
        ) {
            Ok(v) => v,
            Err(e) => return cli.fail(&e),
        };
        let desk = listed["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|s| s["role"] == "desk" && s["restored"] != true)
            .cloned();
        if let Some(d) = desk {
            let id = d["id"].as_str().unwrap_or_default().to_string();
            if d["state"] != "live" {
                eprintln!("herd: desk session {id} is starting");
                return exit::OK;
            }
            if a.flag("--no-focus") {
                cli.print(&json!({"session": id, "focused": false}), |_| {
                    format!("desk session {id} is live")
                });
                return exit::OK;
            }
            let mut p = Map::new();
            p.insert("session".into(), json!(id));
            // The focus runs at once (no level): wait for it, so the exit code is its outcome.
            return cli.submit_with(CommandKind::PaneFocus, p, false, Some(2000));
        }
    }
    let mut p = Map::new();
    p.insert("role".into(), json!("desk"));
    start_params(&a, &mut p);
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::SessionStart, &p) {
        return cli.fail(&e);
    }
    cli.submit(CommandKind::SessionStart, p, a.flag("--dry-run"))
}

fn close(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(rest, &[]);
    let Some(s) = a.pos.first() else {
        return usage("herd close SESSION|NAME|PANE [--force]");
    };
    let mut p = Map::new();
    p.insert("session".into(), json!(s));
    if a.flag("--force") {
        p.insert("force".into(), json!(true));
    }
    cli.submit(CommandKind::SessionClose, p, false)
}

/// `herd merge ITEM [--sha SHA] [--dry-run]` (cli.md section 3): `pr.merge`. Merges the item's
/// pull request, or adds it to the merge queue, as `[merge]` says for its repository, on the
/// head its ready gate passed; `--sha` names that head and herd refuses any other.
fn merge(cli: &Cli, rest: &[String]) -> u8 {
    const USE: &str = "herd merge ITEM [--sha SHA] [--dry-run]";
    let a = Args::parse(rest, &["--sha"]);
    let [item] = a.pos.as_slice() else {
        return usage(USE);
    };
    let mut p = Map::new();
    p.insert("item".into(), json!(item));
    if let Some(s) = a.val("--sha") {
        p.insert("sha".into(), json!(s));
    }
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::PrMerge, &p) {
        return cli.fail(&e);
    }
    cli.submit(CommandKind::PrMerge, p, a.flag("--dry-run"))
}

/// `herd take-over SESSION [--reason TEXT]` (cli.md section 3): `session.take_over`. The
/// owner holds the session: herd types nothing into it and parks what it would do there.
fn take_over(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(rest, &["--reason"]);
    let [s] = a.pos.as_slice() else {
        return usage("herd take-over SESSION|NAME|PANE [--reason TEXT]");
    };
    let mut p = Map::new();
    p.insert("session".into(), json!(s));
    if let Some(r) = a.val("--reason") {
        p.insert("reason".into(), json!(r));
    }
    cli.submit(CommandKind::SessionTakeOver, p, a.flag("--dry-run"))
}

/// `herd adopt [SESSION|PANE] (--plan PLAN | --item PLAN/KEY | --desk)` (cli.md section 3):
/// `session.adopt`, for an agent herd did not start. Without a target it is the agent in this
/// pane. From anywhere but the web app it waits for the owner's approval.
fn adopt(cli: &Cli, rest: &[String]) -> u8 {
    const USE: &str = "herd adopt [SESSION|PANE] (--plan PLAN | --item PLAN/KEY | --desk)";
    let a = Args::parse(rest, &["--plan", "--item"]);
    let target = match a.pos.as_slice() {
        [t] => t.clone(),
        [] => match ctx::pane() {
            Some(p) => p,
            None => return usage(USE),
        },
        _ => return usage(USE),
    };
    let mut p = Map::new();
    let key = match herd_protocol::ids::session_id(&target) {
        Ok(()) => "session",
        Err(_) => "pane",
    };
    p.insert(key.into(), json!(target));
    match (a.val("--plan"), a.val("--item"), a.flag("--desk")) {
        (Some(plan), None, false) => {
            p.insert("role".into(), json!("planner"));
            p.insert("plan".into(), json!(plan));
        }
        (None, Some(item), false) => {
            p.insert("role".into(), json!("worker"));
            p.insert("item".into(), json!(item));
        }
        (None, None, true) => {
            p.insert("role".into(), json!("desk"));
        }
        _ => return usage(USE),
    }
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::SessionAdopt, &p) {
        return cli.fail(&e);
    }
    cli.submit(CommandKind::SessionAdopt, p, a.flag("--dry-run"))
}

/// `herd hand-back SESSION [--note TEXT]` (cli.md section 3): `session.hand_back`. From a
/// shell it waits for the owner's approval in the web app; the note is typed into the
/// session once it is approved.
fn hand_back(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(rest, &["--note"]);
    let [s] = a.pos.as_slice() else {
        return usage("herd hand-back SESSION|NAME|PANE [--note TEXT]");
    };
    let mut p = Map::new();
    p.insert("session".into(), json!(s));
    if let Some(n) = a.val("--note") {
        p.insert("note".into(), json!(n));
    }
    cli.submit(CommandKind::SessionHandBack, p, a.flag("--dry-run"))
}

/// `herd guard SESSION free|guarded` (cli.md section 3): `session.guard`. `guarded` runs at
/// once; `free` from a shell waits for the owner's approval.
fn guard(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(rest, &[]);
    let [s, mode] = a.pos.as_slice() else {
        return usage("herd guard SESSION|NAME|PANE free|guarded");
    };
    let mut p = Map::new();
    p.insert("session".into(), json!(s));
    p.insert("mode".into(), json!(mode));
    cli.submit(CommandKind::SessionGuard, p, a.flag("--dry-run"))
}

fn cmd(cli: &Cli, rest: &[String]) -> u8 {
    match (rest.first().map(String::as_str), rest.get(1)) {
        (Some("show"), Some(id)) => {
            match cli.call(methods::CMD_GET, to_map(json!({"id": id})), cli.timeout()) {
                Ok(v) => {
                    cli.print(&v, |v| {
                        let c = &v["command"];
                        format!("{} {}: {} {}", c["kind"], c["id"], c["status"], c["reason"])
                    });
                    exit::OK
                }
                Err(e) => cli.fail(&e),
            }
        }
        _ => usage("herd cmd show ID"),
    }
}

fn contract(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(rest, &["--role", "--plan", "--item", "--harness"]);
    if a.val("--role").is_none() {
        if let Some(s) = ctx::herd_session() {
            if let Ok(t) = std::fs::read_to_string(cli.home.contract_file(&s)) {
                print!("{t}");
                return exit::OK;
            }
        }
    }
    let mut p = Map::new();
    for (flag, key) in [
        ("--role", "role"),
        ("--plan", "plan"),
        ("--item", "item"),
        ("--harness", "harness"),
    ] {
        if let Some(v) = a.val(flag) {
            p.insert(key.into(), json!(v));
        }
    }
    match cli.call(methods::CONTRACT_GET, p, cli.timeout()) {
        Ok(v) => {
            if cli.g.json {
                println!("{v}");
            } else {
                print!("{}", v["text"].as_str().unwrap_or(""));
            }
            exit::OK
        }
        Err(e) => cli.fail(&e),
    }
}

fn policy(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(rest, &["--item", "--plan", "--session"]);
    if a.pos.first().map(String::as_str) != Some("show") {
        return usage("herd policy show [KIND [--item ITEM]]");
    }
    // An item alone asks nothing: the decision is about a command of some kind.
    if a.val("--item").is_some() && a.pos.get(1).is_none() {
        return usage("herd policy show [KIND [--item ITEM]]");
    }
    let mut p = Map::new();
    if let Some(k) = a.pos.get(1) {
        p.insert("kind".into(), json!(k));
        // The decision for a command about this item: its lane, the light and the grant.
        if let Some(i) = a.val("--item") {
            p.insert("item".into(), json!(i));
        }
    }
    match cli.call(methods::POLICY_SHOW, p, cli.timeout()) {
        Ok(v) => {
            cli.print(&v, |v| {
                let r: PolicyShowResult = serde_json::from_value(v.clone()).unwrap_or_default();
                let mut out = String::new();
                if let (Some(k), Some(l)) = (&r.kind, &r.level) {
                    out.push_str(&format!("{k}: {l}\n"));
                    // How herd got there: one line per step of `decide()`, a ceiling with
                    // its reason.
                    for line in trace_lines(r.trace.as_ref().unwrap_or(&Value::Null)) {
                        out.push_str(&format!("  {line}\n"));
                    }
                }
                for (k, l) in &r.levels {
                    out.push_str(&format!("{k} = {l}\n"));
                }
                out.push_str(&lanes_text(r.lanes.as_ref(), &r.grants));
                for pa in &r.pending {
                    out.push_str(&format!(
                        "pending: {} {}\n",
                        pa.file,
                        pa.command.clone().unwrap_or_default()
                    ));
                }
                out.trim_end().to_string()
            });
            exit::OK
        }
        Err(e) => cli.fail(&e),
    }
}

/// The lane layer of a `decide()` trace as [`trace_lines`] prints it: one line with the
/// lane, its light, the grant behind it and why, and then one line per hold of an item that
/// is forced Lit, indented under it.
fn lane_trace_lines(layer: &Value) -> Vec<String> {
    let mut out = match layer["lane"].as_str() {
        Some(name) => format!("lane {name}: {}", layer["light"].as_str().unwrap_or("lit")),
        None => "no lane: lit".to_string(),
    };
    if let Some(g) = layer["grant"].as_str() {
        out.push_str(&format!(", grant {g}"));
    }
    match (layer["gives"].as_str(), layer["level"].as_str()) {
        // Another grant gave as much or more: the switch raised nothing.
        (Some(gives), Some(l)) => {
            out.push_str(&format!(", gives {gives} (the level was {l} already)"))
        }
        (None, Some(l)) => out.push_str(&format!(", raises it to {l}")),
        _ => {}
    }
    if layer["none"] == true {
        out.push_str(", which does not raise this kind");
    }
    for key in ["ignored", "band", "why"] {
        if let Some(t) = layer[key].as_str() {
            match key {
                "ignored" => out.push_str(&format!(", ignored: {t}")),
                _ => out.push_str(&format!(" ({t})")),
            }
        }
    }
    // Forced Lit: how many holds, then each on a line of its own.
    if let Some(holds) = layer["holds"].as_array() {
        out.push_str(&format!(
            ", forced Lit by {} hold{}",
            holds.len(),
            if holds.len() == 1 { "" } else { "s" }
        ));
        out.push_str(&hold_lines(&layer["holds"]));
    }
    let mut lines = out.lines();
    let mut out: Vec<String> = lines.next().map(str::to_string).into_iter().collect();
    out.extend(lines.map(|hold| format!("  {hold}")));
    out
}

/// The lanes of `policy.show` and the live lane grants, one line each. Empty without lanes.
fn lanes_text(lanes: Option<&Value>, grants: &[Value]) -> String {
    let table = |t: &Value| -> String {
        match t.as_object().filter(|m| !m.is_empty()) {
            Some(m) => m
                .iter()
                .map(|(k, l)| format!("{k} = {}", l.as_str().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join(", "),
            None => "nothing".to_string(),
        }
    };
    let mut out = String::new();
    for l in lanes.and_then(Value::as_array).into_iter().flatten() {
        let cover = match l["match"].as_object().filter(|m| !m.is_empty()) {
            Some(m) => m
                .iter()
                .map(|(k, v)| match v.as_array() {
                    Some(list) => format!(
                        "{k} {}",
                        list.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(" ")
                    ),
                    None => format!("{k} {}", v.as_str().unwrap_or_default()),
                })
                .collect::<Vec<_>>()
                .join(", "),
            None => "every item".to_string(),
        };
        let bands: String = ["risk", "complexity", "files", "lines"]
            .iter()
            .filter_map(|w| {
                l[format!("max_{w}")]
                    .as_u64()
                    .map(|n| format!("; {w} up to {n}"))
            })
            .collect();
        let light = l["light"].as_str().unwrap_or("lit");
        let until = match l["until"].as_str() {
            Some(t) => format!(" until {t}"),
            None => String::new(),
        };
        out.push_str(&format!(
            "lane {}: {light}{until} ({cover}{bands}; a switch lasts at most {} hours)\n  dim: {}\n  dark: {}\n",
            l["name"].as_str().unwrap_or_default(),
            l["max_hours"],
            table(&l["dim"]),
            table(&l["dark"]),
        ));
        if l["sandbox"] == false {
            out.push_str(
                "  sandbox: off, so its sessions start without it while it is dim or dark\n",
            );
        }
        if let Some(sc) = l.get("schedule").filter(|s| s.is_object()) {
            let days: Vec<&str> = sc["days"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let zone = match sc["timezone"].as_str() {
                Some(z) => format!(" ({z})"),
                None => String::new(),
            };
            out.push_str(&format!(
                "  schedule: {} on {} from {} until {}{zone}",
                sc["light"].as_str().unwrap_or_default(),
                days.join(", "),
                sc["from"].as_str().unwrap_or_default(),
                sc["until"].as_str().unwrap_or_default(),
            ));
            if let Some(next) = sc["next"].as_str() {
                out.push_str(&format!("; opens next at {next}"));
            }
            if let Some(skipped) = sc["skipped"].as_str() {
                out.push_str(&format!("; the opening at {skipped} is skipped"));
            }
            out.push('\n');
        }
        if let Some(st) = l.get("start").filter(|s| s.is_object()) {
            let until = match st["until"].as_str() {
                Some(u) => format!(" until {u}"),
                None => String::new(),
            };
            out.push_str(&format!(
                "  later start: {} at {}{until} ({})\n",
                st["light"].as_str().unwrap_or_default(),
                st["from"].as_str().unwrap_or_default(),
                st["command"].as_str().unwrap_or_default(),
            ));
        }
        if let Some(why) = l["grade"]["why"].as_str() {
            out.push_str(&format!("  grades: {why}\n"));
        }
        if let Some(s) = l.get("shadow").filter(|s| s.is_object()) {
            out.push_str(&format!(
                "  shadow: dark would have run {} of the lane's latest commands; you approved {}, \
                 dismissed {}, and {} wait\n",
                s["would_run"], s["approved"], s["dismissed"], s["waiting"]
            ));
        }
    }
    for g in grants.iter().filter(|g| g["origin"] == "lane") {
        out.push_str(&format!(
            "switch {}: lane {} {}, {} at up to {} until {}\n",
            g["id"].as_str().unwrap_or_default(),
            g["lane"].as_str().unwrap_or_default(),
            g["light"].as_str().unwrap_or_default(),
            g["kinds"]
                .as_array()
                .map(|k| k
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "))
                .unwrap_or_default(),
            g["level"].as_str().unwrap_or_default(),
            g["expires_at"].as_str().unwrap_or_default(),
        ));
    }
    out
}

/// A `decide()` trace as `herd policy show KIND` prints it: one line per step, with the level
/// the step gave and what it was (wire.md section 7 shows the steps as data). The lane step
/// names its lane and light, and lists the holds of an item that is forced Lit under it.
fn trace_lines(trace: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for step in trace.as_array().into_iter().flatten() {
        let layer = step["layer"].as_str().unwrap_or("step");
        if layer == "lane" {
            out.extend(lane_trace_lines(step));
            continue;
        }
        // Shadow: what the dark light would have given, which changed nothing.
        if layer == "shadow" {
            out.push(format!(
                "shadow: lane {} dark would give {}{}",
                step["lane"].as_str().unwrap_or_default(),
                step["level"].as_str().unwrap_or("no level"),
                if step["run"] == true {
                    " and run it by itself"
                } else {
                    ""
                }
            ));
            continue;
        }
        let text = |key: &str| step[key].as_str();
        let what = if let Some(why) = text("why") {
            why.to_string()
        } else if let Some(reason) = text("refused") {
            format!("refused, {reason}")
        } else if let Some(why) = text("ignored") {
            format!("ignored, {why}")
        } else if layer == "pause" {
            let paused = step["paused"] == true;
            (if paused {
                "herd is paused"
            } else {
                "not paused"
            })
            .to_string()
        } else if layer == "owner" {
            "your own request on the board".to_string()
        } else if layer == "grants" && step.get("grant").is_some() {
            "a live grant".to_string()
        } else if layer == "deny" {
            let repo = text("repo").unwrap_or("the repository");
            format!("{repo} is on the deny list, and a live grant names it")
        } else if layer == "profile" && step["acknowledged"] == false {
            "no approved profile".to_string()
        } else if let Some(file) = text("file") {
            let sets = if step["none"] == true {
                " sets no level"
            } else {
                ""
            };
            format!("{file}{sets}")
        } else if step["none"] == true {
            "none".to_string()
        } else {
            String::new()
        };
        out.push(match (text("level"), what.is_empty()) {
            (Some(level), true) => format!("{layer}: {level}"),
            (Some(level), false) => format!("{layer}: {level} ({what})"),
            (None, _) => format!("{layer}: {what}"),
        });
    }
    out
}

// ------------------------------------------------------------------------ herd away

const AWAY_USE: &str =
    "herd away [--until HH:MM | --for DURATION] [--new-work] [--kinds K,...] | herd away --end";

/// `herd away` (cli.md section 3): with `--until` or `--for`, `grant.create {origin: "away"}`
/// raising the acknowledged `[away] kinds` (and `new_work` with `--new-work`), or the
/// `--kinds` given, to `auto` until then; from a shell this waits for the owner's approve in
/// the web app (exit 8). `--end` revokes every live away grant at once. Bare: the live window.
fn away(cli: &Cli, rest: &[String]) -> u8 {
    let a = Args::parse(rest, &["--until", "--for", "--kinds"]);
    if !a.pos.is_empty() {
        return usage(AWAY_USE);
    }
    if a.flag("--end") {
        if a.val("--until").is_some() || a.val("--for").is_some() {
            return usage(AWAY_USE);
        }
        let mut p = Map::new();
        p.insert("origin".into(), json!("away"));
        return cli.submit(CommandKind::GrantRevoke, p, false);
    }
    let shown = match cli.call(methods::POLICY_SHOW, Map::new(), cli.timeout()) {
        Ok(v) => v,
        Err(e) => return cli.fail(&e),
    };
    let away = shown.get("away").cloned().unwrap_or(Value::Null);
    let names = |k: &str| -> Vec<String> {
        away[k]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let now = now_ms();
    let until = match (a.val("--until"), a.val("--for")) {
        (Some(_), Some(_)) => return usage(AWAY_USE),
        (Some(t), None) => {
            let Some(minute) = herd_profile::schedule::hhmm_minutes(&t) else {
                return usage("--until HH:MM: a local time like 18:30");
            };
            let zone = herd_store::inject::SystemZone;
            use herd_store::inject::LocalZone;
            match herd_profile::schedule::next_at(minute, &[true; 7], now, &|t| zone.offset_s(t)) {
                Some(t) => t,
                None => return usage("--until HH:MM: a local time like 18:30"),
            }
        }
        (None, Some(d)) => match herd_profile::schedule::interval_ms(&d) {
            Some(ms) => now + ms,
            None => return usage("--for DURATION: like 90m, 8h or 1d"),
        },
        (None, None) => {
            // Bare: what is live.
            cli.print(&shown, |v| {
                let grants: Vec<&Value> = v["grants"]
                    .as_array()
                    .map(|g| g.iter().filter(|g| g["origin"] == "away").collect())
                    .unwrap_or_default();
                match v["away"]["until"].as_str() {
                    Some(t) => {
                        let mut out = format!("away until {t}\n");
                        for g in grants {
                            out.push_str(&format!(
                                "grant {}: {} at {}\n",
                                g["id"].as_str().unwrap_or_default(),
                                g["kinds"]
                                    .as_array()
                                    .map(|k| k
                                        .iter()
                                        .filter_map(Value::as_str)
                                        .collect::<Vec<_>>()
                                        .join(", "))
                                    .unwrap_or_default(),
                                g["level"].as_str().unwrap_or_default()
                            ));
                        }
                        out.trim_end().to_string()
                    }
                    None => "no away window is open".to_string(),
                }
            });
            return exit::OK;
        }
    };
    if away.is_null() {
        eprintln!("herd: no profile is acknowledged: an away window needs the acknowledged [away] of policy.toml");
        return exit::PRECONDITION;
    }
    let mut kinds = match a.val("--kinds") {
        Some(k) => k
            .split(',')
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_string)
            .collect(),
        None => names("kinds"),
    };
    if a.flag("--new-work") {
        for k in names("new_work") {
            if !kinds.contains(&k) {
                kinds.push(k);
            }
        }
    }
    if kinds.is_empty() {
        return usage("the away set is empty: name --kinds or fill [away] kinds in policy.toml");
    }
    let mut p = Map::new();
    p.insert("origin".into(), json!("away"));
    p.insert("kinds".into(), json!(kinds));
    p.insert("level".into(), json!("auto"));
    p.insert("expires_at".into(), json!(herd_protocol::format_ms(until)));
    cli.submit(CommandKind::GrantCreate, p, false)
}

// ------------------------------------------------------------------------ herd lane

const LANE_USE: &str =
    "herd lane [NAME lit [--skip-next] | NAME dim|dark --until HH:MM | --for DURATION \
     [--from HH:MM] | NAME skip | --preset NAME [--until HH:MM | --for DURATION] [--from HH:MM]] \
     (herd lights is the same)";

/// When a switch ends, as given on the command line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Until {
    /// `--until HH:MM`: the next time the local clock shows this minute of the day.
    At(u32),
    /// `--for DURATION`, in ms from the start.
    For(i64),
}

/// What `herd lane` was asked.
#[derive(Debug, PartialEq, Eq)]
enum LaneAsk {
    /// No argument: the lanes with their light, and the presets.
    List,
    /// One lane to a light; dim and dark with an end, lit without. `from`: a later start,
    /// the minute of the day.
    Set {
        lane: String,
        light: herd_protocol::LaneLight,
        until: Option<Until>,
        from: Option<u32>,
    },
    /// A preset; without an end, the preset's own length.
    Preset {
        preset: String,
        until: Option<Until>,
        from: Option<u32>,
    },
    /// Skip the next opening of a lane's schedule.
    Skip { lane: String },
    /// `NAME lit --skip-next`: Lit now, and skip the next opening of its schedule.
    LitSkip { lane: String },
}

/// The arguments of `herd lane`, checked before anything is sent: a light that lets herd do
/// more needs an end, Lit takes none and starts at once. Errors are the line to print after
/// `usage:`.
fn lane_ask(rest: &[String]) -> Result<LaneAsk, &'static str> {
    use herd_protocol::LaneLight;
    // A flag whose value was lost must not read as the flag never given: `--preset` alone
    // would otherwise list the lanes, and `--until` alone switch nothing.
    for flag in ["--until", "--for", "--preset", "--from"] {
        if every_val(rest, flag).is_none() {
            return Err(LANE_USE);
        }
    }
    let a = Args::parse(rest, &["--until", "--for", "--preset", "--from"]);
    let until = match (a.val("--until"), a.val("--for")) {
        (Some(_), Some(_)) => return Err(LANE_USE),
        (Some(t), None) => Some(Until::At(
            herd_profile::schedule::hhmm_minutes(&t)
                .ok_or("--until HH:MM: a local time like 07:00")?,
        )),
        (None, Some(d)) => Some(Until::For(
            herd_profile::schedule::interval_ms(&d).ok_or("--for DURATION: like 90m, 8h or 1d")?,
        )),
        (None, None) => None,
    };
    let from = match a.val("--from") {
        Some(t) => Some(
            herd_profile::schedule::hhmm_minutes(&t)
                .ok_or("--from HH:MM: a local time like 22:00")?,
        ),
        None => None,
    };
    if let Some(p) = a.val("--preset") {
        if !a.pos.is_empty() {
            return Err(LANE_USE);
        }
        if herd_protocol::ids::lane_name(&p).is_err() {
            return Err("--preset NAME: a preset of policy.toml, or today");
        }
        if p == herd_protocol::PRESET_TODAY && (until.is_some() || from.is_some()) {
            return Err("today turns every lane Lit at once and takes no --until, --for or --from");
        }
        return Ok(LaneAsk::Preset {
            preset: p,
            until,
            from,
        });
    }
    let skip_next = a.flag("--skip-next");
    if skip_next && !matches!(a.pos.as_slice(), [_, lit] if lit == "lit") {
        return Err("--skip-next goes with NAME lit");
    }
    match a.pos.as_slice() {
        [] if until.is_none() && from.is_none() => Ok(LaneAsk::List),
        [lane, skip] if skip == "skip" => match (until, from) {
            (None, None) => Ok(LaneAsk::Skip { lane: lane.clone() }),
            _ => Err("skip takes no --until, --for or --from"),
        },
        [lane, light] => {
            let light = LaneLight::parse(light).map_err(|_| LANE_USE)?;
            match (light == LaneLight::Lit, until, from) {
                (true, Some(_), _) => {
                    return Err("lit ends a switch and takes no --until or --for")
                }
                (true, _, Some(_)) => return Err("lit applies at once and takes no --from"),
                (false, None, _) => {
                    return Err("dim and dark need --until HH:MM or --for DURATION")
                }
                _ => {}
            }
            if skip_next {
                return Ok(LaneAsk::LitSkip { lane: lane.clone() });
            }
            Ok(LaneAsk::Set {
                lane: lane.clone(),
                light,
                until,
                from,
            })
        }
        _ => Err(LANE_USE),
    }
}

/// The next time the local clock shows `minute` after `after`.
fn next_local(minute: u32, after: i64) -> Option<i64> {
    use herd_store::inject::LocalZone;
    let zone = herd_store::inject::SystemZone;
    herd_profile::schedule::next_at(minute, &[true; 7], after, &|t| zone.offset_s(t))
}

/// The end of a switch that starts at `from`, as RFC 3339.
fn until_text(until: Until, from: i64) -> Option<String> {
    let at = match until {
        Until::For(ms) => from + ms,
        Until::At(minute) => next_local(minute, from)?,
    };
    Some(herd_protocol::format_ms(at))
}

/// `herd lane` (cli.md section 3), also `herd lights`: alone, every lane with its light,
/// schedule and later start, and the presets. With a lane and a light, `lane.switch` for
/// that lane; with `--preset`, `lane.switch` with the lights the preset gives every lane, as
/// herdd reads them from the approved `policy.toml`, and its length unless `--until` or
/// `--for` gives one. `--from` makes it a later start. `NAME skip` is `lane.skip`. Turning
/// lanes Lit (`lit`, `--preset today`) and a skip apply at once from any caller; anything
/// else from a shell or a session waits for the owner's approve in the web app (exit 8).
fn lane(cli: &Cli, rest: &[String]) -> u8 {
    let ask = match lane_ask(rest) {
        Ok(ask) => ask,
        Err(line) => return usage(line),
    };
    let now = now_ms();
    let mut p = Map::new();
    let (until, from) = match &ask {
        LaneAsk::Set { until, from, .. } | LaneAsk::Preset { until, from, .. } => (*until, *from),
        LaneAsk::List | LaneAsk::Skip { .. } | LaneAsk::LitSkip { .. } => (None, None),
    };
    let start = match from {
        Some(minute) => match next_local(minute, now) {
            Some(t) => {
                p.insert("starts_at".into(), json!(herd_protocol::format_ms(t)));
                t
            }
            None => return usage("--from HH:MM: a local time like 22:00"),
        },
        None => now,
    };
    if let Some(u) = until {
        match until_text(u, start) {
            Some(t) => p.insert("expires_at".into(), json!(t)),
            None => return usage("--until HH:MM: a local time like 07:00"),
        };
    }
    match ask {
        LaneAsk::Skip { lane } => {
            p.insert("lane".into(), json!(lane));
            if let Err(e) = herd_protocol::kinds::check_params(CommandKind::LaneSkip, &p) {
                return cli.fail(&e);
            }
            return cli.submit(CommandKind::LaneSkip, p, false);
        }
        LaneAsk::LitSkip { lane } => return lane_lit_skip(cli, &lane),
        LaneAsk::Set { lane, light, .. } => {
            p.insert("lights".into(), json!({ lane: light.as_str() }));
        }
        LaneAsk::List | LaneAsk::Preset { .. } => {
            let shown = match cli.call(methods::POLICY_SHOW, Map::new(), cli.timeout()) {
                Ok(v) => v,
                Err(e) => return cli.fail(&e),
            };
            let LaneAsk::Preset { preset, .. } = ask else {
                return lane_list(cli, &shown);
            };
            if shown.get("lanes").is_none() {
                eprintln!("herd: policy.toml has no lane: there is nothing to switch");
                return exit::PRECONDITION;
            }
            let Some(lights) = shown["presets"].get(&preset) else {
                eprintln!(
                    "herd: policy.toml has no preset {preset}: write it under [presets] and approve the change"
                );
                return exit::PRECONDITION;
            };
            let lit = lights
                .as_object()
                .is_some_and(|m| m.values().all(|l| l == "lit"));
            if until.is_none() && !lit && shown["preset_lengths"].get(&preset).is_none() {
                eprintln!(
                    "herd: the preset {preset} has no length in policy.toml: give --until HH:MM or --for DURATION"
                );
                return exit::USAGE;
            }
            if lit && from.is_some() {
                return usage("a preset that only turns lanes Lit applies at once: no --from");
            }
            p.insert("lights".into(), lights.clone());
            p.insert("preset".into(), json!(preset));
        }
    }
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::LaneSwitch, &p) {
        return cli.fail(&e);
    }
    cli.submit(CommandKind::LaneSwitch, p, false)
}

/// `herd supervisor` (cli.md section 3): alone, the supervisor's mode, when a switch of it
/// ends, today's meter and the hour's cards, from `board.get`. With `off`, `on-call` or
/// `on-shift`, `supervisor.mode`: a mode below the one it has applies at once from any
/// caller; a mode above it, from a shell or a session, waits for the owner's approve in the
/// web app (exit 8). `--for` or `--until` gives a switch up an end (`until`), when herd puts
/// it back in the mode it has now.
fn supervisor(cli: &Cli, rest: &[String]) -> u8 {
    const USE: &str = "herd supervisor [off | on-call | on-shift [--for DURATION | --until HH:MM]]";
    let a = Args::parse(rest, &["--for", "--until"]);
    let mode = match a.pos.as_slice() {
        [] if a.val("--for").is_none() && a.val("--until").is_none() => {
            return supervisor_show(cli)
        }
        [m] => match m.as_str() {
            "off" => SupervisorMode::Off,
            "on-call" | "on_call" => SupervisorMode::OnCall,
            "on-shift" | "on_shift" => SupervisorMode::OnShift,
            _ => return usage(USE),
        },
        _ => return usage(USE),
    };
    let now = now_ms();
    let until = match (a.val("--for"), a.val("--until")) {
        (Some(_), Some(_)) => return usage(USE),
        (Some(d), None) => match herd_profile::schedule::interval_ms(&d) {
            Some(ms) => Some(now + ms),
            None => return usage("--for DURATION: like 90m, 8h or 1d"),
        },
        (None, Some(t)) => match herd_profile::schedule::hhmm_minutes(&t)
            .and_then(|minute| next_local(minute, now))
        {
            Some(at) => Some(at),
            None => return usage("--until HH:MM: a local time like 07:00"),
        },
        (None, None) => None,
    };
    if until.is_some() && mode == SupervisorMode::Off {
        return usage("off has no end: --for and --until go with on-call or on-shift");
    }
    let mut p = Map::new();
    p.insert("mode".into(), json!(mode.as_str()));
    if let Some(at) = until {
        p.insert("until".into(), json!(herd_protocol::format_ms(at)));
    }
    cli.submit(CommandKind::SupervisorMode, p, false)
}

/// The local `HH:MM` of an RFC 3339 time, or the text as it is.
fn local_clock(t: &str) -> String {
    use herd_store::inject::LocalZone;
    let Ok(at) = herd_protocol::parse_ms(t) else {
        return t.to_string();
    };
    let zone = herd_store::inject::SystemZone;
    let local = herd_protocol::format_ms(at + i64::from(zone.offset_s(at)) * 1000);
    local[11..16].to_string()
}

/// The status line of `herd supervisor` alone.
fn supervisor_line(s: &Value) -> String {
    let mode = s["mode"].as_str().unwrap_or("off").replace('_', " ");
    let end = match (s["until"].as_str(), s["then"].as_str()) {
        (Some(t), Some(then)) => {
            format!(" until {}, then {}", local_clock(t), then.replace('_', " "))
        }
        _ => String::new(),
    };
    if s["configured"] != true {
        return format!(
            "supervisor {mode}{end}: none is set up (add [supervisor] to rules.toml and approve it)"
        );
    }
    let quiet = match s["quiet_until"].as_str() {
        Some(t) => format!(", quiet until {}", local_clock(t)),
        None => String::new(),
    };
    format!(
        "supervisor {mode}{end}: today {} wakes, ${:.2} of ${:.2}{}; {} of {} cards this hour{quiet}",
        s["today"]["wakes"].as_i64().unwrap_or(0),
        s["today"]["usd"].as_f64().unwrap_or(0.0),
        s["budget_usd"].as_f64().unwrap_or(0.0),
        if s["stopped"] == true {
            ", budget spent: it sleeps until midnight"
        } else {
            ""
        },
        s["tells_hour"].as_i64().unwrap_or(0),
        s["max_tells"].as_i64().unwrap_or(0),
    )
}

/// `herd supervisor` alone.
fn supervisor_show(cli: &Cli) -> u8 {
    let b = match cli.call(methods::BOARD_GET, Map::new(), cli.timeout()) {
        Ok(v) => v,
        Err(e) => return cli.fail(&e),
    };
    let s = b.get("supervisor").cloned().unwrap_or_else(
        || json!({"mode": "off", "configured": false, "today": {"wakes": 0, "usd": 0.0}}),
    );
    cli.print(&s, supervisor_line);
    exit::OK
}

/// `herd lane NAME lit --skip-next`: `lane.skip`, then `lane.switch` to Lit. Lit alone ends
/// the switch now, and the schedule still opens the lane at its next opening; this ends both.
/// Each only takes away, so each applies at once from any caller. The skip goes first: Lit
/// leaves no switch of the owner's for an opening to stand back for, so an opening that came
/// between the two would open the lane. Lit goes only when the skip went through; the skip
/// has an id of its own, and `--id` names the `lane.switch`.
fn lane_lit_skip(cli: &Cli, lane: &str) -> u8 {
    let mut lit = Map::new();
    lit.insert("lights".into(), json!({ lane: "lit" }));
    if let Err(e) = herd_protocol::kinds::check_params(CommandKind::LaneSwitch, &lit) {
        return cli.fail(&e);
    }
    let mut p = Map::new();
    p.insert("lane".into(), json!(lane));
    let skip = Cli {
        g: Global {
            id: None,
            ..cli.g.clone()
        },
        home: cli.home.clone(),
    };
    let code = skip.submit(CommandKind::LaneSkip, p, false);
    if code != exit::OK {
        return code;
    }
    cli.submit(CommandKind::LaneSwitch, lit, false)
}

/// `herd lane` alone: each lane with its light, what it raises and its live switches, then
/// what each preset sets.
fn lane_list(cli: &Cli, shown: &Value) -> u8 {
    let out = json!({
        "lanes": shown.get("lanes").cloned().unwrap_or_else(|| json!([])),
        "presets": shown.get("presets").cloned().unwrap_or_else(|| json!({})),
        "preset_lengths": shown.get("preset_lengths").cloned().unwrap_or_else(|| json!({})),
    });
    cli.print(&out, |_| {
        let grants: Vec<Value> = shown["grants"].as_array().cloned().unwrap_or_default();
        let mut text = lanes_text(shown.get("lanes"), &grants);
        if text.is_empty() {
            return "policy.toml has no lane: every item is Lit".to_string();
        }
        for (name, lights) in shown["presets"].as_object().into_iter().flatten() {
            let set: Vec<String> = lights
                .as_object()
                .into_iter()
                .flatten()
                .map(|(lane, l)| format!("{lane} {}", l.as_str().unwrap_or_default()))
                .collect();
            let length = &shown["preset_lengths"][name];
            let length = match (length["until"].as_str(), length["for"].as_str()) {
                (Some(u), _) => format!(" (until {u})"),
                (None, Some(f)) => format!(" (for {f})"),
                _ => String::new(),
            };
            text.push_str(&format!("preset {name}: {}{length}\n", set.join(", ")));
        }
        text.trim_end().to_string()
    });
    exit::OK
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `herd item verdict` reads its evidence table from standard input: a header, the line
    /// under it, then one row per criterion; `\|` is a `|` in a cell.
    #[test]
    fn an_evidence_table_reads_one_row_per_criterion() {
        let table = "Evidence:\n\
            | Criterion | Proof | Result |\n\
            |:---|---|---:|\n\
            | Docs in `docs/guide/agents.md`. | docs/guide/agents.md:330 | pass |\n\
            | Tests pass | `cargo test \\| tail -1`: ok | FAIL |\n";
        assert_eq!(
            evidence_table(table).unwrap(),
            [
                json!({"criterion": "Docs in `docs/guide/agents.md`.",
                       "proof": "docs/guide/agents.md:330", "result": "pass"}),
                json!({"criterion": "Tests pass", "proof": "`cargo test | tail -1`: ok",
                       "result": "fail"}),
            ]
        );
        for (bad, why) in [
            ("no table here", "no table"),
            (
                "| A | B | C |\n| --- | --- | --- |\n| a | b | pass |",
                "header",
            ),
            (
                "| Criterion | Proof | Result |\n| a | b | pass |",
                "line under",
            ),
            (
                "| Criterion | Proof | Result |\n| --- | --- | --- |",
                "no rows",
            ),
            (
                "| Criterion | Proof | Result |\n| --- | --- | --- |\n| a | pass |",
                "line 3 has 2 cells",
            ),
            (
                "| Criterion | Proof | Result |\n| --- | --- | --- |\n| a |  | pass |",
                "its proof",
            ),
            (
                "| Criterion | Proof | Result |\n| --- | --- | --- |\n| a | b | ok |",
                "pass or fail",
            ),
        ] {
            let e = evidence_table(bad).unwrap_err();
            assert!(e.contains(why), "{bad:?}: {e}");
        }
    }

    /// `herd policy show KIND` prints every step `decide()` took, and a ceiling is a line of
    /// its own with its reason: a level that is lower than the file says is never bare.
    #[test]
    fn a_trace_prints_one_line_for_each_step_and_a_ceiling_with_its_reason() {
        let trace = json!([
            {"layer": "compiled", "level": "suggest"},
            {"layer": "profile", "level": "auto", "file": "policy.toml", "acknowledged": true},
            {"layer": "grants", "none": true},
            {"layer": "cap", "level": "click", "why": "[dispatch] sets no max_workers"},
            {"layer": "pause", "paused": false},
        ]);
        assert_eq!(
            trace_lines(&trace),
            [
                "compiled: suggest",
                "profile: auto (policy.toml)",
                "grants: none",
                "cap: click ([dispatch] sets no max_workers)",
                "pause: not paused",
            ]
        );
        // The other shapes a step has.
        let trace = json!([
            {"layer": "profile", "none": true, "acknowledged": false},
            {"layer": "profile", "none": true, "file": "policy.toml", "acknowledged": true},
            {"layer": "grants", "ignored": "the file sets off"},
            {"layer": "grants", "level": "auto", "grant": {"id": "g_1"}},
            {"layer": "max", "level": "click"},
            {"layer": "composer", "refused": "no_composer"},
            {"layer": "deny", "refused": "deny_list", "repo": "example-org/infra"},
            {"layer": "deny", "repo": "example-org/infra", "granted": true},
            {"layer": "owner", "run": true},
            {"layer": "pause", "paused": true},
            {"layer": "shadow", "lane": "docs", "light": "dark", "level": "auto", "run": true},
            {"layer": "shadow", "lane": "docs", "light": "dark", "level": "click", "run": false},
        ]);
        assert_eq!(
            trace_lines(&trace),
            [
                "profile: no approved profile",
                "profile: policy.toml sets no level",
                "grants: ignored, the file sets off",
                "grants: auto (a live grant)",
                "max: click",
                "composer: refused, no_composer",
                "deny: refused, deny_list",
                "deny: example-org/infra is on the deny list, and a live grant names it",
                "owner: your own request on the board",
                "pause: herd is paused",
                "shadow: lane docs dark would give auto and run it by itself",
                "shadow: lane docs dark would give click",
            ]
        );
        assert!(trace_lines(&Value::Null).is_empty());
    }

    /// `herd lane` under each lane: its grades, and in shadow what the owner did with what
    /// dark would have run.
    #[test]
    fn a_lane_prints_its_grades_and_its_shadow() {
        let lanes = json!([{
            "name": "docs", "match": {"repo": "example-org/docs"}, "dim": {},
            "dark": {"nudge.continue": "auto"}, "max_hours": 8, "light": "lit",
            "grade": {"runs": 3, "passed": 1, "false_positives": 0, "overrides": 0,
                      "standing": "below", "done": 3,
                      "why": "lane docs is below the bar over its last 3 runs: x"},
            "shadow": {"would_run": 4, "approved": 1, "dismissed": 2, "waiting": 1},
        }]);
        assert_eq!(
            lanes_text(Some(&lanes), &[]),
            "lane docs: lit (repo example-org/docs; a switch lasts at most 8 hours)\n  \
             dim: nothing\n  dark: nudge.continue = auto\n  \
             grades: lane docs is below the bar over its last 3 runs: x\n  \
             shadow: dark would have run 4 of the lane's latest commands; you approved 1, \
             dismissed 2, and 1 wait\n"
        );
    }

    /// A lane whose sandbox is off says so under its tables.
    #[test]
    fn a_lane_prints_its_sandbox_when_it_is_off() {
        let lanes = json!([{
            "name": "docs", "match": {}, "dim": {}, "dark": {"nudge.continue": "auto"},
            "max_hours": 8, "light": "dark", "sandbox": false,
        }]);
        assert!(
            lanes_text(Some(&lanes), &[]).ends_with(
                "dark: nudge.continue = auto\n  sandbox: off, so its sessions start without it \
                 while it is dim or dark\n"
            ),
            "{}",
            lanes_text(Some(&lanes), &[])
        );
    }

    /// A lane prints every band it sets, the size ones too.
    #[test]
    fn a_lane_prints_its_bands() {
        let lanes = json!([{
            "name": "docs", "match": {}, "dim": {}, "dark": {"nudge.continue": "auto"},
            "max_hours": 8, "light": "lit", "max_risk": 40, "max_lines": 400,
        }]);
        assert!(
            lanes_text(Some(&lanes), &[]).starts_with(
                "lane docs: lit (every item; risk up to 40; lines up to 400; a switch lasts at \
                 most 8 hours)"
            ),
            "{}",
            lanes_text(Some(&lanes), &[])
        );
    }

    /// The mistake this catches: `herd item lit ITEM --clear --hold` with the id lost (an
    /// empty shell variable, say) read as `--clear` alone, which asks to lift every hold.
    /// A `--hold` with no value is no list of holds at all.
    #[test]
    fn a_hold_flag_with_no_value_is_not_an_empty_list() {
        let words = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let holds = |a: &[&str]| every_val(&words(a), "--hold");
        assert_eq!(holds(&["demo/3b", "--clear"]), Some(vec![]));
        assert_eq!(
            holds(&["demo/3b", "--clear", "--hold", "move", "--hold=force:local"]),
            Some(words(&["move", "force:local"]))
        );
        assert_eq!(holds(&["demo/3b", "--clear", "--hold"]), None);
        assert_eq!(holds(&["demo/3b", "--hold", "--clear"]), None);
        assert_eq!(holds(&["demo/3b", "--clear", "--hold="]), None);
        assert_eq!(
            holds(&["demo/3b", "--clear", "--hold", "move", "--hold"]),
            None
        );
    }

    /// Who a hold of a move was made for. The mistake this catches: a hold herd made when a
    /// plan note moved the item printed as "herd, for a change by herdd". It reads as on the
    /// board; a hold for anyone else's change names that caller.
    #[test]
    fn a_hold_herd_made_for_a_plan_note_says_so() {
        let holds = json!([
            {"id": "move", "source": "move", "reason": "moved into lane docs",
             "by": {"kind": "herdd", "id": ""}, "at": "2026-11-28T05:10:00.000Z"},
            {"id": "move", "source": "move", "reason": "moved into lane docs",
             "by": {"kind": "session", "id": "s_1"}, "at": "2026-11-28T05:10:00.000Z"},
            {"id": "force:local", "source": "force", "reason": "a question",
             "by": {"kind": "local", "id": ""}, "at": "2026-11-28T05:40:00.000Z"},
            {"id": "hard_stop", "source": "hard_stop", "reason": "example-org/app#12 changes x.tf",
             "by": {"kind": "herdd", "id": ""}, "at": "2026-11-28T05:50:00.000Z"},
            {"id": "band", "source": "band", "reason": "example-org/app#12 is labelled risk:70",
             "by": {"kind": "herdd", "id": ""}, "at": "2026-11-28T05:55:00.000Z"},
            {"id": "breaker", "source": "breaker", "reason": "CI failed 3 times",
             "by": {"kind": "herdd", "id": ""}, "at": "2026-11-28T06:00:00.000Z"},
            {"id": "budget", "source": "budget", "reason": "demo/3b spent $10.20 of $10.00",
             "by": {"kind": "herdd", "id": ""}, "at": "2026-11-28T06:05:00.000Z"},
            {"id": "takeover:s_1", "source": "takeover", "reason": "w-3b is taken over",
             "by": {"kind": "owner", "id": ""}, "at": "2026-11-28T06:10:00.000Z"},
        ]);
        assert_eq!(
            hold_lines(&holds),
            "\nhold move: moved into lane docs (herd, when a plan note moved the item into a \
             lane, 2026-11-28T05:10:00.000Z)\
             \nhold move: moved into lane docs (herd, for a change by session s_1, \
             2026-11-28T05:10:00.000Z)\
             \nhold force:local: a question (lit.force by local, 2026-11-28T05:40:00.000Z)\
             \nhold hard_stop: example-org/app#12 changes x.tf (herd, when the item's pull \
             request changed a hard-stop file, 2026-11-28T05:50:00.000Z)\
             \nhold band: example-org/app#12 is labelled risk:70 (herd, when the item's pull \
             request went past its lane's band, 2026-11-28T05:55:00.000Z)\
             \nhold breaker: CI failed 3 times (herd, when a breaker tripped on the item, \
             2026-11-28T06:00:00.000Z)\
             \nhold budget: demo/3b spent $10.20 of $10.00 (herd, when the item spent another \
             whole budget per item, 2026-11-28T06:05:00.000Z)\
             \nhold takeover:s_1: w-3b is taken over (take over by owner, \
             2026-11-28T06:10:00.000Z)"
        );
    }

    /// The lane step is one of the steps: it is printed once, where `decide()` took it, with
    /// the lane, the light and the grant, and the holds of a forced Lit under it. Printing it
    /// as any other step would lose the lane; printing it after the steps would say it twice.
    #[test]
    fn a_trace_prints_the_lane_step_in_its_place_with_its_holds_under_it() {
        let trace = json!([
            {"layer": "compiled", "level": "suggest"},
            {"layer": "grants", "none": true},
            {"layer": "lane", "lane": "docs", "light": "dark", "grant": "c_1", "level": "auto"},
            {"layer": "cap", "level": "click", "why": "[dispatch] sets no max_workers"},
            {"layer": "pause", "paused": false},
        ]);
        assert_eq!(
            trace_lines(&trace),
            [
                "compiled: suggest",
                "grants: none",
                "lane docs: dark, grant c_1, raises it to auto",
                "cap: click ([dispatch] sets no max_workers)",
                "pause: not paused",
            ]
        );
        let trace = json!([
            {"layer": "lane", "lane": "docs", "light": "lit", "holds": [
                {"id": "force:local", "source": "force", "reason": "a question",
                 "by": {"kind": "local", "id": ""}, "at": "2026-11-28T05:40:00.000Z"},
            ]},
            {"layer": "lane", "lane": null, "light": "lit", "why": "the item is in no lane"},
            {"layer": "lane", "lane": "docs", "light": "dim", "grant": "c_2", "gives": "click",
             "level": "auto"},
        ]);
        assert_eq!(
            trace_lines(&trace),
            [
                "lane docs: lit, forced Lit by 1 hold",
                "  hold force:local: a question (lit.force by local, 2026-11-28T05:40:00.000Z)",
                "no lane: lit (the item is in no lane)",
                "lane docs: dim, grant c_2, gives click (the level was auto already)",
            ]
        );
    }

    fn ask(args: &[&str]) -> Result<LaneAsk, &'static str> {
        lane_ask(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    /// `herd lane` checks its arguments before it sends anything. Dim and dark need an end,
    /// since a switch always ends; a preset may leave it to its own length; what only turns
    /// lanes Lit takes none and starts at once. A flag whose value was lost is bad arguments,
    /// never read as the flag left out: `herd lane --preset` must not list the lanes and exit 0.
    #[test]
    fn lane_arguments_are_checked_before_anything_is_sent() {
        use herd_protocol::LaneLight;
        assert_eq!(ask(&[]), Ok(LaneAsk::List));
        assert_eq!(
            ask(&["docs", "dark", "--for", "8h"]),
            Ok(LaneAsk::Set {
                lane: "docs".into(),
                light: LaneLight::Dark,
                until: Some(Until::For(8 * 3_600_000)),
                from: None,
            })
        );
        assert_eq!(
            ask(&["docs", "dim", "--until", "07:00", "--from", "22:00"]),
            Ok(LaneAsk::Set {
                lane: "docs".into(),
                light: LaneLight::Dim,
                until: Some(Until::At(7 * 60)),
                from: Some(22 * 60),
            })
        );
        assert_eq!(
            ask(&["docs", "lit"]),
            Ok(LaneAsk::Set {
                lane: "docs".into(),
                light: LaneLight::Lit,
                until: None,
                from: None,
            })
        );
        assert_eq!(
            ask(&["docs", "skip"]),
            Ok(LaneAsk::Skip {
                lane: "docs".into()
            })
        );
        assert_eq!(
            ask(&["docs", "lit", "--skip-next"]),
            Ok(LaneAsk::LitSkip {
                lane: "docs".into()
            })
        );
        assert_eq!(
            ask(&["--preset", "night", "--until=07:00"]),
            Ok(LaneAsk::Preset {
                preset: "night".into(),
                until: Some(Until::At(7 * 60)),
                from: None,
            })
        );
        assert_eq!(
            ask(&["--preset", "weekend"]),
            Ok(LaneAsk::Preset {
                preset: "weekend".into(),
                until: None,
                from: None,
            })
        );
        assert_eq!(
            ask(&["--preset", "today"]),
            Ok(LaneAsk::Preset {
                preset: "today".into(),
                until: None,
                from: None,
            })
        );
        for bad in [
            &["docs"][..],
            &["docs", "dark"],
            &["docs", "off", "--for", "1h"],
            &["docs", "lit", "--for", "1h"],
            &["docs", "lit", "--from", "22:00"],
            &["docs", "dark", "--for", "1h", "--until", "07:00"],
            &["docs", "dark", "--for", "soon"],
            &["docs", "dark", "--until", "25:00"],
            &["docs", "dark", "--for", "1h", "--from", "late"],
            &["docs", "dark", "--for"],
            &["docs", "dark", "--for", "1h", "--from"],
            &["docs", "dark", "extra", "--for", "1h"],
            &["docs", "skip", "--for", "1h"],
            &["docs", "dark", "--for", "1h", "--skip-next"],
            &["docs", "skip", "--skip-next"],
            &["--skip-next"],
            &["docs", "lit", "--skip-next", "--from", "22:00"],
            &["--for", "1h"],
            &["--from", "22:00"],
            &["--preset"],
            &["--preset", "--for", "1h"],
            &["--preset", "Night!"],
            &["--preset", "today", "--for", "1h"],
            &["--preset", "today", "--from", "22:00"],
            &["docs", "dark", "--preset", "night", "--for", "1h"],
        ] {
            assert!(ask(bad).is_err(), "{bad:?} must be bad arguments");
        }
    }
}
