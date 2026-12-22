//! Who is publishing. The first source that gives a value wins, per field:
//! flags, `ARTIFACTS_*` variables, a harness's own session variable, the optional command, and
//! last `HERD_SESSION` and `HERDR_PANE_ID` as evidence. Nothing here blocks publishing.

use crate::config::Config;
use crate::error::Warning;
use crate::util::shell_word;
use serde_json::Value;
use std::process::Command;
use std::time::Duration;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Caller {
    pub harness: Option<String>,
    /// The harness's own session id.
    pub id: Option<String>,
    /// herd's session id.
    pub herd: Option<String>,
    pub pane: Option<String>,
    pub cwd: Option<String>,
}

/// `--session` and `--harness`.
#[derive(Debug, Clone, Default)]
pub struct Flags {
    pub session: Option<String>,
    pub harness: Option<String>,
}

/// A value that may go into `meta.json`, a commit message and a resume command: printable,
/// not empty, at most 200 bytes.
fn clean(value: Option<&str>) -> Option<String> {
    let v = value?.trim();
    let ok = !v.is_empty() && v.len() <= 200 && !v.chars().any(char::is_control);
    ok.then(|| v.to_string())
}

impl Flags {
    /// `--session` and `--harness` as given: a value `clean` would drop is a usage error, so it
    /// is not lost without a word.
    pub fn check(&self) -> crate::error::Result<()> {
        for (flag, value) in [("--session", &self.session), ("--harness", &self.harness)] {
            if let Some(v) = value {
                if clean(Some(v)).is_none() {
                    return Err(crate::error::Error::usage(format!(
                        "{flag} takes 1 to 200 bytes without control characters, got {v:?}"
                    )));
                }
            }
        }
        Ok(())
    }
}

fn lookup<'a>(doc: &'a Value, dotted: &str) -> Option<&'a str> {
    dotted.split('.').try_fold(doc, |v, key| v.get(key))?.as_str()
}

/// Run `session.command` (2 s limit, in `/`) and read its one JSON object through
/// `session.keys`. Any failure is a warning.
fn ask_command(cfg: &Config, warnings: &mut Vec<Warning>) -> Option<Value> {
    let (program, args) = cfg.session_command.split_first()?;
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir("/").env_clear().envs(&cfg.env.0);
    let warn = |warnings: &mut Vec<Warning>, why: String| {
        warnings.push(Warning::new("session_command", format!("session.command ({program}): {why}")));
    };
    let out = match crate::exec::run(&mut cmd, Duration::from_secs(2)) {
        Ok(out) => out,
        Err(e) => {
            warn(warnings, format!("could not start: {e}"));
            return None;
        }
    };
    if out.timed_out {
        warn(warnings, "no answer within 2 s".into());
        return None;
    }
    if !out.ok() {
        warn(warnings, format!("exit {:?}", out.code));
        return None;
    }
    match serde_json::from_slice::<Value>(&out.stdout) {
        Ok(v) if v.is_object() => Some(v),
        _ => {
            warn(warnings, "did not print one JSON object".into());
            None
        }
    }
}

pub fn detect(cfg: &Config, flags: &Flags, warnings: &mut Vec<Warning>) -> Caller {
    let env = &cfg.env;
    let mut c = Caller {
        // 1. flags, 2. ARTIFACTS_* variables
        id: clean(flags.session.as_deref()).or_else(|| clean(env.get("ARTIFACTS_SESSION"))),
        harness: clean(flags.harness.as_deref()).or_else(|| clean(env.get("ARTIFACTS_HARNESS"))),
        cwd: std::env::current_dir().ok().and_then(|p| p.to_str().map(str::to_string)),
        ..Caller::default()
    };
    // 3. the first harness whose session variable is set
    if c.id.is_none() || c.harness.is_none() {
        let found = cfg.harnesses.iter().find_map(|h| {
            let id = h.session_env.iter().find_map(|var| clean(env.get(var)))?;
            Some((h.name.clone(), id))
        });
        if let Some((name, id)) = found {
            c.harness.get_or_insert(name);
            c.id.get_or_insert(id);
        }
    }
    // 4. the optional command, only when something is still unknown
    if c.id.is_none() || c.harness.is_none() {
        if let Some(doc) = ask_command(cfg, warnings) {
            if c.harness.is_none() {
                c.harness = clean(lookup(&doc, &cfg.key_harness));
            }
            if c.id.is_none() {
                c.id = clean(lookup(&doc, &cfg.key_id));
            }
            c.herd = clean(lookup(&doc, &cfg.key_herd));
        }
    }
    // 5. evidence only
    if c.herd.is_none() {
        c.herd = clean(env.get("HERD_SESSION"));
    }
    c.pane = clean(env.get("HERDR_PANE_ID"));
    c
}

/// The `resume` value of `meta.json`'s `session`: the harness's template with `{cwd}` and
/// `{id}` filled in. `Null` when the harness has no template (v1 wrote null too).
pub fn resume(cfg: &Config, harness: Option<&str>, id: &str, cwd: &str) -> Value {
    let template =
        harness.and_then(|name| cfg.harnesses.iter().find(|h| h.name == name)).map(|h| h.resume.as_str()).unwrap_or("");
    if template.is_empty() {
        return Value::Null;
    }
    Value::String(template.replace("{cwd}", &shell_word(cwd)).replace("{id}", &shell_word(id)))
}

/// `claude 0b5c1a2f`: the harness and the first 8 characters of the id, for commit messages.
pub fn who(c: &Caller) -> String {
    let short: String = c.id.as_deref().unwrap_or("").chars().take(8).collect();
    [c.harness.as_deref().unwrap_or(""), short.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
