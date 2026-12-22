//! Argument definitions and dispatch. Unknown flags are a usage error.

use crate::caller::Flags;
use crate::config::{Config, Env, LoadOptions};
use crate::error::{Error, Result};
use crate::ops;
use crate::output::{self, Outcome};
use crate::store::{NewRequest, Store, Update};
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;

pub const HELP: &str = "\
artifacts: one local home for pages and files that coding agents produce.

  artifacts serve [--port N]                       serve the store on loopback until stopped
  artifacts new CATEGORY SLUG --title T [--description D] [--force]
                                                   make <root>/CATEGORY/SLUG/ with meta.json; print paths and URL
  artifacts touch DIR [--title T] [--description D] [--link LABEL=URL] [--claude-url URL] [--if-match V]
                                                   record an update after writing files (time and this session)
  artifacts add CATEGORY SLUG SRC... --title T [--description D] [--force] [--if-match V]
                                                   copy files or folders in and record the update
  artifacts url DIR                                print the page's URL
  artifacts ls [QUERY] [--category C] [--session ID]
                                                   list artifacts, newest first
  artifacts check DIR [--view V] [--scheme S]      screenshot the page with a headless browser; report layout
                                                   problems and requests the page sandbox blocked
  artifacts rm DIR [--reason TEXT]                 move an artifact to the trash inside the store
  artifacts restore CATEGORY/SLUG                  bring the newest trashed copy back
  artifacts doctor                                 report on config, store, history, port and browser
  artifacts config path|show|check|init            where the config is, what it says, write the example
  artifacts integration show instructions          print the text that tells agents how to publish

Every command takes --json (one JSON document on stdout). new, touch, add, rm and restore take
--session ID and --harness NAME. new, touch and add print the version they recorded; with
--if-match V, touch and add refuse (exit 7) when the artifact is no longer at version V.
Layout: <root>/<category>/<slug>/{index.html, meta.json, ...}.
Exit codes: 0 ok, 1 failed, 2 usage, 3 refused content, 4 port in use, 5 outside the root,
6 not found, 7 conflict, 8 config, 9 unverified.";

/// Flags and positionals of one subcommand.
struct Args {
    values: HashMap<&'static str, Vec<String>>,
    bools: Vec<&'static str>,
    pos: Vec<String>,
}

impl Args {
    fn parse(args: &[String], value_flags: &[&'static str], bool_flags: &[&'static str]) -> Result<Args> {
        let mut out = Args { values: HashMap::new(), bools: Vec::new(), pos: Vec::new() };
        let mut i = 0;
        let mut flags_done = false;
        while i < args.len() {
            let arg = &args[i];
            i += 1;
            if flags_done || !arg.starts_with("--") {
                if !flags_done && arg.starts_with('-') && arg.len() > 1 {
                    return Err(Error::usage(format!("unknown flag {arg}")));
                }
                out.pos.push(arg.clone());
                continue;
            }
            if arg == "--" {
                flags_done = true;
                continue;
            }
            let (name, inline) = match arg.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (arg.as_str(), None),
            };
            if let Some(flag) = bool_flags.iter().find(|f| **f == name) {
                if inline.is_some() {
                    return Err(Error::usage(format!("{name} takes no value")));
                }
                out.bools.push(flag);
            } else if let Some(flag) = value_flags.iter().find(|f| **f == name) {
                let value = match inline {
                    Some(v) => v,
                    None => {
                        i += 1;
                        args.get(i - 1).cloned().ok_or_else(|| Error::usage(format!("{name} needs a value")))?
                    }
                };
                out.values.entry(flag).or_default().push(value);
            } else {
                return Err(Error::usage(format!("unknown flag {name}")));
            }
        }
        Ok(out)
    }

    fn one(&self, flag: &str) -> Option<String> {
        self.values.get(flag).and_then(|v| v.last().cloned())
    }

    fn all(&self, flag: &str) -> Vec<String> {
        self.values.get(flag).cloned().unwrap_or_default()
    }

    fn has(&self, flag: &str) -> bool {
        self.bools.contains(&flag)
    }

    fn positional(&self, count: std::ops::RangeInclusive<usize>, usage: &str) -> Result<()> {
        if count.contains(&self.pos.len()) {
            Ok(())
        } else {
            Err(Error::usage(format!("usage: artifacts {usage}")))
        }
    }

    fn who(&self) -> Result<Flags> {
        let flags = Flags { session: self.one("--session"), harness: self.one("--harness") };
        flags.check()?;
        Ok(flags)
    }

    /// `--title` or `--description`. They go into `meta.json`, `ls` prints the title and viewers
    /// show both, so no control characters; a description may hold line breaks and tabs.
    fn text(&self, flag: &str) -> Result<Option<String>> {
        let allowed = |c: char| flag == "--description" && (c == '\n' || c == '\t');
        match self.one(flag) {
            Some(v) if v.chars().any(|c| c.is_control() && !allowed(c)) => {
                Err(Error::usage(format!("{flag} must not hold control characters, got {v:?}")))
            }
            v => Ok(v),
        }
    }
}

/// `--if-match V`: a version number as `new`, `touch`, `add` and `ls` print it (`3` or `v3`).
fn if_match(a: &Args) -> Result<Option<u64>> {
    match a.one("--if-match") {
        None => Ok(None),
        Some(v) => v.strip_prefix('v').unwrap_or(&v).parse::<u64>().map(Some).map_err(|_| {
            Error::usage(format!("--if-match takes a version number as new, touch, add and ls print it, got {v:?}"))
        }),
    }
}

/// `LABEL=URL` of `--link`. Only text is stored; `artifacts` never opens it. The scheme is
/// limited so that a viewer can show the value as a link without running anything.
fn link(text: &str) -> Result<(String, String)> {
    let bad = || Error::usage(format!("--link takes LABEL=URL with an http or https URL, got {text:?}"));
    let (label, url) = text.split_once('=').ok_or_else(bad)?;
    let label_ok = !label.is_empty() && label.len() <= 80 && !label.chars().any(char::is_control);
    let url_ok = (url.starts_with("https://") || url.starts_with("http://"))
        && url.len() <= 2000
        && !url.chars().any(|c| c.is_control() || c.is_whitespace());
    if label_ok && url_ok {
        Ok((label.to_string(), url.to_string()))
    } else {
        Err(bad())
    }
}

const WHO: [&str; 2] = ["--session", "--harness"];

fn run(command: &str, rest: &[String], as_json: bool, env: &Env) -> Result<Outcome> {
    let load = |port: Option<u16>| -> Result<Store> {
        let cfg = Config::load(&LoadOptions { env: Some(env.clone()), port })?;
        Store::open(&cfg)
    };
    match command {
        "serve" => {
            let a = Args::parse(rest, &["--port"], &[])?;
            a.positional(0..=0, "serve [--port N]")?;
            let port = match a.one("--port") {
                Some(p) => {
                    Some(p.parse::<u16>().map_err(|_| Error::usage(format!("--port needs a port number, got {p:?}")))?)
                }
                None => None,
            };
            ops::serve::run(&load(port)?, as_json)?;
            Ok(Outcome::default())
        }
        "new" => {
            let a = Args::parse(rest, &["--title", "--description", WHO[0], WHO[1]], &["--force"])?;
            a.positional(2..=2, "new CATEGORY SLUG --title T [--description D] [--force]")?;
            let title =
                a.text("--title")?.filter(|t| !t.is_empty()).ok_or_else(|| Error::usage("new needs --title"))?;
            let req = NewRequest {
                category: a.pos[0].clone(),
                slug: a.pos[1].clone(),
                title,
                description: a.text("--description")?,
                force: a.has("--force"),
                if_match: None,
            };
            ops::new::run(&load(None)?, &req, &a.who()?)
        }
        "touch" => {
            let a = Args::parse(
                rest,
                &["--title", "--description", "--link", "--claude-url", "--if-match", WHO[0], WHO[1]],
                &[],
            )?;
            a.positional(
                1..=1,
                "touch DIR [--title T] [--description D] [--link LABEL=URL] [--claude-url URL] [--if-match V]",
            )?;
            let mut links = a.all("--link").iter().map(|l| link(l)).collect::<Result<Vec<_>>>()?;
            if let Some(url) = a.one("--claude-url") {
                links.push(link(&format!("claude.ai={url}"))?);
            }
            let update = Update {
                title: a.text("--title")?,
                description: a.text("--description")?,
                links,
                if_match: if_match(&a)?,
            };
            ops::touch::run(&load(None)?, &a.pos[0], &update, &a.who()?)
        }
        "add" => {
            let a = Args::parse(rest, &["--title", "--description", "--if-match", WHO[0], WHO[1]], &["--force"])?;
            a.positional(
                3..=usize::MAX,
                "add CATEGORY SLUG SRC... --title T [--description D] [--force] [--if-match V]",
            )?;
            let req = NewRequest {
                category: a.pos[0].clone(),
                slug: a.pos[1].clone(),
                title: a.text("--title")?.unwrap_or_default(),
                description: a.text("--description")?,
                force: a.has("--force"),
                if_match: if_match(&a)?,
            };
            let sources: Vec<PathBuf> = a.pos[2..].iter().map(PathBuf::from).collect();
            ops::add::run(&load(None)?, &req, &sources, &a.who()?)
        }
        "url" => {
            let a = Args::parse(rest, &[], &[])?;
            a.positional(1..=1, "url DIR")?;
            ops::url::run(&load(None)?, &a.pos[0])
        }
        "ls" => {
            let a = Args::parse(rest, &["--category", "--session"], &[])?;
            a.positional(0..=1, "ls [QUERY] [--category C] [--session ID]")?;
            let (category, session) = (a.one("--category"), a.one("--session"));
            ops::ls::run(&load(None)?, a.pos.first().map(String::as_str), category.as_deref(), session.as_deref())
        }
        "check" => {
            let a = Args::parse(rest, &["--view", "--scheme"], &[])?;
            a.positional(1..=1, "check DIR [--view V] [--scheme S]")?;
            let (view, scheme) = (a.one("--view"), a.one("--scheme"));
            ops::check::run(&load(None)?, &a.pos[0], view.as_deref(), scheme.as_deref())
        }
        "rm" => {
            let a = Args::parse(rest, &["--reason", WHO[0], WHO[1]], &[])?;
            a.positional(1..=1, "rm DIR [--reason TEXT]")?;
            let reason = a.one("--reason");
            ops::rm::run(&load(None)?, &a.pos[0], reason.as_deref(), &a.who()?)
        }
        "restore" => {
            let a = Args::parse(rest, &WHO, &[])?;
            a.positional(1..=1, "restore CATEGORY/SLUG")?;
            ops::restore::run(&load(None)?, &a.pos[0], &a.who()?)
        }
        "doctor" => {
            Args::parse(rest, &[], &[])?.positional(0..=0, "doctor")?;
            ops::doctor::run(&load(None)?)
        }
        "config" => {
            let a = Args::parse(rest, &[], &[])?;
            a.positional(1..=1, "config path|show|check|init")?;
            match a.pos[0].as_str() {
                "path" => ops::config::path(env),
                "init" => ops::config::init(env),
                "show" => ops::config::show(load(None)?.config()),
                "check" => ops::config::check(load(None)?.config()),
                other => Err(Error::usage(format!("unknown config command {other:?}: path, show, check or init"))),
            }
        }
        "integration" => {
            let a = Args::parse(rest, &[], &[])?;
            if a.pos != ["show", "instructions"] {
                return Err(Error::usage("usage: artifacts integration show instructions"));
            }
            ops::integration::run(load(None)?.config())
        }
        other => Err(Error::usage(format!("unknown command {other:?}; see `artifacts --help`"))),
    }
}

/// Run the command line and return the exit code.
pub fn main(args: &[String]) -> i32 {
    main_with(args, &Env::process())
}

pub fn main_with(args: &[String], env: &Env) -> i32 {
    // `--json` may stand anywhere before a `--`.
    let stop = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let as_json = args[..stop].iter().any(|a| a == "--json");
    let args: Vec<String> =
        args.iter().enumerate().filter(|(i, a)| *i >= stop || *a != "--json").map(|(_, a)| a.clone()).collect();
    let Some(first) = args.first() else {
        eprintln!("{HELP}");
        return output::emit(as_json, "", Err(Error::usage("a command is required")));
    };
    match first.as_str() {
        "-h" | "--help" | "help" => {
            println!("{HELP}");
            0
        }
        "--version" | "-V" => {
            let v = json!({"name": "artifacts", "version": env!("CARGO_PKG_VERSION"), "schema": crate::SCHEMA});
            let plain = format!("artifacts {} (schema {})", env!("CARGO_PKG_VERSION"), crate::SCHEMA);
            output::emit(as_json, "version", Ok(Outcome { plain, result: v, warnings: Vec::new() }))
        }
        command => {
            let name = match (command, args.get(1)) {
                ("config", Some(sub)) if !sub.starts_with('-') => format!("config {sub}"),
                ("integration", _) => "integration show".to_string(),
                _ => command.to_string(),
            };
            if args[1..].iter().any(|a| a == "-h" || a == "--help") {
                println!("{HELP}");
                return 0;
            }
            output::emit(as_json, &name, run(command, &args[1..], as_json, env))
        }
    }
}
