//! Argument parsing and dispatch. `guard` never comes through here; see
//! `main.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::PathBuf;

use serde_json::{json, Value};

use crate::config::{Config, Env};
use crate::error::{Error, Result};
use crate::ops::{
    clean, config_cmd, demote, doctor, hook, integration, ls, main_cmd, new, path, port, promote,
    rm, App, Outcome, Warning,
};

pub const HELP: &str = "\
wt: git worktrees live in <worktrees>/<repo>/<slug>; parent checkouts stay on their default branch.

  wt new REPO BRANCH [--base REF] [--no-fetch] [--warm]
                                    create a worktree (or reuse the existing one); prints its path.
                                    --warm clones the parent's target/ and node_modules/ into it
                                    with clonefile (APFS), so builds start warm
  wt open REPO BRANCH [--no-fetch] [--warm]
                                    the same, for a branch that already exists (locally or on the
                                    remote); fails when it does not
  wt path REPO BRANCH|SLUG          print a worktree's path
  wt port [WORKTREE | REPO BRANCH|SLUG] [--export]
                                    print the worktree's own port (20000-29999, from its repo and
                                    folder name) for WT_PORT; without arguments, the worktree you
                                    are in. --export prints `export WT_PORT=N`
  wt ls [REPO...]                   every worktree: branch, unsaved work, PR, who is using it
  wt rm WORKTREE|REPO BRANCH [--force --reason TEXT] [--strict] [--dry-run] [--explain]
                                    remove one worktree; the branch is kept. Refuses while it is in
                                    use (a process or session inside it, a config that names it, a
                                    lock) and when anything is unsaved. --force needs --reason and
                                    first saves what git can keep to refs/wt/rescue/...; --strict
                                    also refuses on a recent touch or a mention in a live session
  wt clean [--apply] [--repo R]...  dry run by default: shows what can go. --apply removes the
                                    finished ones (never forced), moves strays under the worktrees
                                    root and prunes registrations of folders that are gone
  wt promote WORKTREE|REPO BRANCH [--carry] [--dry-run]
                                    check that branch out in the parent folder (for a tool bound to
                                    it); the worktree is detached meanwhile
  wt demote [REPO] [--carry] [--dry-run]
                                    undo promote: parent back on its default branch, branch back in
                                    its worktree
  wt main [REPO...] [--apply] [--pull]
                                    put parent checkouts back on their default branch (clean ones
                                    only); --pull also fast-forwards them to the remote
  wt guard [--cursor]               agent hook: blocks `git worktree add` outside the worktrees root
                                    and branch switches in parent checkouts
  wt hook create|remove             Claude Code WorktreeCreate / WorktreeRemove hooks (JSON on stdin)
  wt doctor                         check the setup: config, hooks, guard errors and speed, strays
  wt integration show claude|codex|cursor|instructions
                                    print the hook snippet or the instructions text; edits nothing
  wt config path|show|check|init    where the config file is, what is in effect, write the example
  wt --version

REPO is a folder name under the repos root, a path, or \".\" for the repo you are in.
Every command except guard and hook takes --json (one JSON document on stdout). --offline (or
WT_OFFLINE=1) means no fetch and no PR lookup. wt changes nothing outside the configured roots.
Config: $WT_CONFIG, else $XDG_CONFIG_HOME/wt/config.toml, else ~/.config/wt/config.toml.
Env: WT_REPOS_DIR, WT_ROOT, WT_EXTRA_ROOTS, WT_STATE, WT_STRIP_PREFIX, WT_RECENT_HOURS, WT_REMOTE,
WT_PR_LOOKUP, WT_OFFLINE, WT_GUARD, WT_GUARD_DEADLINE_MS, WT_ACTOR, WT_SANDBOX.
Exit codes: 0 ok, 1 failed, 2 usage, 3 unsaved, 4 in use, 5 outside roots, 6 not found,
7 conflict, 8 config, 9 unverified.
";

/// Every subcommand that goes through the argument parser (`guard` does not; see `main.rs`).
pub const COMMANDS: &[&str] = &[
    "new",
    "open",
    "path",
    "port",
    "ls",
    "rm",
    "clean",
    "promote",
    "demote",
    "main",
    "hook",
    "doctor",
    "integration",
    "config",
];

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    pub flags: BTreeSet<String>,
    /// The last value of each option.
    pub opts: BTreeMap<String, String>,
    /// Every value of each option, in order (for options that may repeat).
    pub all: BTreeMap<String, Vec<String>>,
    pub pos: Vec<String>,
}

impl Parsed {
    pub fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }

    pub fn values(&self, name: &str) -> Vec<String> {
        self.all.get(name).cloned().unwrap_or_default()
    }
}

/// A real parser: `flags` are booleans, `opts` take a value (`--base REF` or
/// `--base=REF`), `--` ends the options. An unknown flag, with one dash or two, is a usage
/// error and never a positional.
pub fn parse(args: &[String], flags: &[&str], opts: &[&str]) -> Result<Parsed> {
    let mut p = Parsed::default();
    let mut i = 0;
    let mut opts_done = false;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if opts_done || !a.starts_with('-') || a == "-" {
            p.pos.push(a.clone());
            continue;
        }
        if a == "--" {
            opts_done = true;
            continue;
        }
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (a.as_str(), None),
        };
        if opts.contains(&name) {
            let value = match inline {
                Some(v) => v,
                None => {
                    let v = args
                        .get(i)
                        .cloned()
                        .ok_or_else(|| Error::usage(format!("{name} needs a value")))?;
                    i += 1;
                    v
                }
            };
            p.all
                .entry(name.to_string())
                .or_default()
                .push(value.clone());
            p.opts.insert(name.to_string(), value);
        } else if flags.contains(&name) && inline.is_none() {
            p.flags.insert(name.to_string());
        } else {
            return Err(Error::usage(format!("unknown flag {a}; see wt --help")));
        }
    }
    Ok(p)
}

/// What `main` prints and exits with.
pub struct Finished {
    pub stdout: String,
    pub exit: i32,
}

fn envelope_ok(command: &str, out: &Outcome, warnings: &[Warning]) -> String {
    let w: Vec<Value> = warnings
        .iter()
        .map(|w| json!({"code": w.code, "message": w.message}))
        .collect();
    let v = json!({"schema": 1, "ok": out.exit == 0, "command": command, "result": out.result, "warnings": w});
    format!("{v}\n")
}

fn envelope_err(command: &str, e: &Error) -> String {
    let mut v = json!({
        "schema": 1, "ok": false, "command": command,
        "error": {"code": e.code.as_str(), "exit": e.code.exit(), "message": e.message, "hint": e.hint},
    });
    if let Some(Value::Object(m)) = v.get_mut("error") {
        for (k, d) in e.details.iter().flat_map(|d| d.iter()) {
            m.insert(k.clone(), d.clone());
        }
    }
    format!("{v}\n")
}

fn report_error(command: &str, e: &Error, json: bool) -> Finished {
    eprintln!("wt: {}", e.message);
    if let Some(h) = &e.hint {
        eprintln!("    {h}");
    }
    Finished {
        stdout: if json {
            envelope_err(command, e)
        } else {
            String::new()
        },
        exit: e.code.exit(),
    }
}

fn offline(p: &Parsed) -> bool {
    p.flag("--offline")
}

fn dispatch(
    command: &str,
    rest: &[String],
    env: &Env,
    cwd: PathBuf,
    stdin: &mut dyn Read,
) -> Result<(Outcome, Vec<Warning>)> {
    if command == "config" {
        let p = parse(rest, &["--json"], &[])?;
        let sub = p.pos.first().map(String::as_str).unwrap_or("");
        if p.pos.len() != 1 {
            return Err(Error::usage("usage: wt config path|show|check|init"));
        }
        let out = match sub {
            "path" => config_cmd::path(env)?,
            "init" => config_cmd::init(env)?,
            "show" => config_cmd::show(&Config::load(env)?)?,
            "check" => config_cmd::check(&Config::load(env)?)?,
            _ => return Err(Error::usage("usage: wt config path|show|check|init")),
        };
        return Ok((out, Vec::new()));
    }
    // Parse before loading the config: a usage error is reported even without one.
    enum Cmd {
        New(new::NewArgs),
        Path(String, String),
        Port(Vec<String>, bool),
        Ls(Vec<String>, bool),
        Main(Vec<String>, main_cmd::MainArgs),
        Rm(rm::RmArgs),
        Clean(clean::CleanArgs),
        Promote(promote::PromoteArgs),
        Demote(demote::DemoteArgs),
        Hook(bool),
        Doctor,
        Integration(String),
    }
    let cmd = match command {
        "new" | "open" => {
            let usage = if command == "new" {
                "usage: wt new REPO BRANCH [--base REF] [--no-fetch] [--warm]"
            } else {
                "usage: wt open REPO BRANCH [--no-fetch] [--warm]"
            };
            let p = parse(
                rest,
                &["--json", "--no-fetch", "--offline", "--warm"],
                &["--base"],
            )?;
            if p.pos.len() != 2 {
                return Err(Error::usage(usage));
            }
            Cmd::New(new::NewArgs {
                repo: p.pos[0].clone(),
                branch: p.pos[1].clone(),
                base: p.opts.get("--base").cloned(),
                fetch: !p.flag("--no-fetch") && !offline(&p),
                must_exist: command == "open",
                warm: p.flag("--warm"),
                say_port: !p.flag("--json"),
            })
        }
        "path" => {
            let p = parse(rest, &["--json"], &[])?;
            if p.pos.len() != 2 {
                return Err(Error::usage("usage: wt path REPO BRANCH|SLUG"));
            }
            Cmd::Path(p.pos[0].clone(), p.pos[1].clone())
        }
        "port" => {
            let p = parse(rest, &["--json", "--export"], &[])?;
            if p.pos.len() > 2 {
                return Err(Error::usage(port::USAGE));
            }
            Cmd::Port(p.pos.clone(), p.flag("--export"))
        }
        "ls" => {
            let p = parse(rest, &["--json", "--offline"], &[])?;
            let off = offline(&p);
            Cmd::Ls(p.pos, off)
        }
        "main" => {
            let p = parse(rest, &["--json", "--apply", "--pull", "--offline"], &[])?;
            let args = main_cmd::MainArgs {
                apply: p.flag("--apply"),
                pull: p.flag("--pull"),
                offline: offline(&p),
            };
            Cmd::Main(p.pos, args)
        }
        "rm" => {
            let p = parse(
                rest,
                &["--json", "--force", "--strict", "--dry-run", "--explain"],
                &["--reason"],
            )?;
            if p.pos.is_empty() || p.pos.len() > 2 {
                return Err(Error::usage(rm::USAGE));
            }
            if p.flag("--force")
                && p.opts.get("--reason").map(|r| r.trim().is_empty()) != Some(false)
            {
                // A forced removal always says why; the reason goes to the log.
                return Err(Error::usage("--force needs --reason \"<why>\""));
            }
            Cmd::Rm(rm::RmArgs {
                target: p.pos.clone(),
                force: p.flag("--force"),
                reason: p.opts.get("--reason").cloned(),
                strict: p.flag("--strict"),
                dry_run: p.flag("--dry-run"),
                explain: p.flag("--explain"),
            })
        }
        "clean" => {
            let p = parse(rest, &["--json", "--apply", "--offline"], &["--repo"])?;
            if !p.pos.is_empty() {
                return Err(Error::usage("usage: wt clean [--apply] [--repo R]..."));
            }
            Cmd::Clean(clean::CleanArgs {
                apply: p.flag("--apply"),
                repos: p.values("--repo"),
                offline: offline(&p),
            })
        }
        "promote" => {
            let p = parse(rest, &["--json", "--carry", "--dry-run"], &[])?;
            if p.pos.is_empty() || p.pos.len() > 2 {
                return Err(Error::usage(promote::USAGE));
            }
            Cmd::Promote(promote::PromoteArgs {
                target: p.pos.clone(),
                carry: p.flag("--carry"),
                dry_run: p.flag("--dry-run"),
            })
        }
        "demote" => {
            let p = parse(rest, &["--json", "--carry", "--dry-run"], &[])?;
            if p.pos.len() > 1 {
                return Err(Error::usage(
                    "usage: wt demote [REPO] [--carry] [--dry-run]",
                ));
            }
            Cmd::Demote(demote::DemoteArgs {
                repo: p.pos.first().cloned(),
                carry: p.flag("--carry"),
                dry_run: p.flag("--dry-run"),
            })
        }
        "hook" => {
            let p = parse(rest, &[], &[])?;
            match p.pos.as_slice() {
                [one] if one == "create" => Cmd::Hook(true),
                [one] if one == "remove" => Cmd::Hook(false),
                _ => return Err(Error::usage("usage: wt hook create|remove (JSON on stdin)")),
            }
        }
        "doctor" => {
            let p = parse(rest, &["--json"], &[])?;
            if !p.pos.is_empty() {
                return Err(Error::usage("usage: wt doctor"));
            }
            Cmd::Doctor
        }
        "integration" => {
            let p = parse(rest, &["--json"], &[])?;
            match p.pos.as_slice() {
                [verb, what] if verb == "show" => Cmd::Integration(what.clone()),
                _ => return Err(Error::usage(integration::USAGE)),
            }
        }
        _ => unreachable!("dispatch is only called for known commands"),
    };
    let cfg = Config::load(env)?;
    cfg.roots()?;
    let mut app = App::new(cfg, cwd);
    if let Some(ms) = env
        .non_empty("WT_LOCK_WAIT_MS")
        .and_then(|v| v.parse::<u64>().ok())
    {
        app.lock_wait = std::time::Duration::from_millis(ms);
    }
    let out = match cmd {
        Cmd::New(a) => new::run(&mut app, &a)?,
        Cmd::Path(r, k) => path::run(&mut app, &r, &k)?,
        Cmd::Port(pos, export) => port::run(&mut app, &pos, export)?,
        Cmd::Ls(repos, off) => ls::run(&mut app, &repos, off)?,
        Cmd::Main(repos, a) => main_cmd::run(&mut app, &repos, a)?,
        Cmd::Rm(a) => rm::run(&mut app, &a)?,
        Cmd::Clean(a) => clean::run(&mut app, &a)?,
        Cmd::Promote(a) => promote::run(&mut app, &a)?,
        Cmd::Demote(a) => demote::run(&mut app, &a)?,
        Cmd::Hook(is_create) => {
            let mut payload = Vec::new();
            stdin
                .take(hook::MAX_PAYLOAD as u64)
                .read_to_end(&mut payload)
                .map_err(|e| {
                    Error::new(
                        crate::error::Code::Failed,
                        format!("could not read the hook payload from stdin: {e}"),
                    )
                })?;
            if is_create {
                hook::create(&mut app, &payload)?
            } else {
                hook::remove(&mut app, &payload)?
            }
        }
        Cmd::Doctor => doctor::run(&mut app, env)?,
        Cmd::Integration(what) => integration::show(&app.cfg, &what)?,
    };
    Ok((out, app.warnings))
}

/// Run one invocation (everything except `guard`). `args` excludes the program name. Only the
/// two `hook` commands read stdin.
pub fn run(args: &[String], env: &Env, cwd: PathBuf) -> Finished {
    run_with_input(args, env, cwd, &mut std::io::stdin().lock())
}

/// As `run`, with stdin given by the caller.
pub fn run_with_input(args: &[String], env: &Env, cwd: PathBuf, stdin: &mut dyn Read) -> Finished {
    // The hooks print a path for a harness to read, never a JSON envelope.
    let json =
        args.iter().any(|a| a == "--json") && args.first().map(String::as_str) != Some("hook");
    let Some(command) = args.first().map(String::as_str) else {
        return Finished {
            stdout: HELP.to_string(),
            exit: 0,
        };
    };
    match command {
        "-h" | "--help" | "help" => Finished {
            stdout: HELP.to_string(),
            exit: 0,
        },
        "--version" | "-V" | "version" => {
            let version = env!("CARGO_PKG_VERSION");
            Finished {
                stdout: if json {
                    format!(
                        "{}\n",
                        json!({"name": "wt", "version": version, "schema": 1})
                    )
                } else {
                    format!("wt {version}\n")
                },
                exit: 0,
            }
        }
        c if COMMANDS.contains(&c) => match dispatch(command, &args[1..], env, cwd, stdin) {
            Ok((out, warnings)) => Finished {
                stdout: if json {
                    envelope_ok(command, &out, &warnings)
                } else {
                    out.text.clone()
                },
                exit: out.exit,
            },
            Err(e) => report_error(command, &e, json),
        },
        other => report_error(
            other,
            &Error::usage(format!("unknown command {other}; see wt --help")),
            json,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Code;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn flags_options_and_positionals() {
        let p = parse(
            &v(&["app", "--base", "origin/main", "feature/x", "--no-fetch"]),
            &["--no-fetch"],
            &["--base"],
        )
        .unwrap();
        assert_eq!(p.pos, v(&["app", "feature/x"]));
        assert_eq!(p.opts["--base"], "origin/main");
        assert!(p.flag("--no-fetch"));
        let p = parse(&v(&["--base=v1", "a", "b"]), &[], &["--base"]).unwrap();
        assert_eq!(p.opts["--base"], "v1");
    }

    #[test]
    fn unknown_flags_are_usage_errors() {
        for bad in [
            &["x", "--forse"][..],
            &["-f", "x"],
            &["--aply"],
            &["--no-fetch=1"],
        ] {
            let e = parse(&v(bad), &["--no-fetch", "--apply"], &["--base"]).unwrap_err();
            assert_eq!(e.code, Code::Usage, "{bad:?}");
        }
        let e = parse(&v(&["--base"]), &[], &["--base"]).unwrap_err();
        assert!(e.message.contains("needs a value"));
    }

    #[test]
    fn double_dash_ends_the_options() {
        let p = parse(&v(&["a", "--", "--weird", "-x"]), &[], &[]).unwrap();
        assert_eq!(p.pos, v(&["a", "--weird", "-x"]));
        let p = parse(&v(&["-"]), &[], &[]).unwrap();
        assert_eq!(p.pos, v(&["-"]));
    }

    #[test]
    fn help_has_no_personal_defaults() {
        assert!(!HELP.contains("/Users/") && !HELP.contains("/home/"));
        for cmd in [
            "wt new",
            "wt open",
            "wt path",
            "wt port",
            "--warm",
            "wt ls",
            "wt main",
            "wt guard",
            "wt config",
            "wt rm",
            "wt clean",
            "wt promote",
            "wt demote",
            "wt hook",
            "wt doctor",
            "--no-fetch",
        ] {
            assert!(HELP.contains(cmd), "{cmd}");
        }
    }
}
