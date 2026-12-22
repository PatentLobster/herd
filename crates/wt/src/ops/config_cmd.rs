//! `wt config path | show [--json] | check | init`.

use serde_json::{json, Map, Value};

use crate::config::{config_path, Config, Env, EXAMPLE};
use crate::error::{Code, Error, Result};
use crate::ops::Outcome;
use crate::paths;
use std::path::Path;

pub fn path(env: &Env) -> Result<Outcome> {
    match config_path(env) {
        Some((p, _)) => Ok(Outcome::ok(
            format!("{}\n", p.display()),
            json!({"path": p, "exists": p.is_file()}),
        )),
        None => Err(Error::config(
            "no config file: WT_CONFIG is empty or HOME is not set",
        )),
    }
}

pub fn show(cfg: &Config) -> Result<Outcome> {
    let mut text = String::new();
    let mut values = Map::new();
    match &cfg.file {
        Some(f) if cfg.file_loaded => text.push_str(&format!("# file: {}\n", f.display())),
        Some(f) => text.push_str(&format!(
            "# file: {} (not there; defaults and variables only)\n",
            f.display()
        )),
        None => text.push_str("# file: none\n"),
    }
    for (key, value, source) in cfg.entries() {
        text.push_str(&format!("{key} = {value}  ({source})\n"));
        values.insert(key, json!({"value": value, "source": source}));
    }
    Ok(Outcome::ok(
        text,
        json!({"file": cfg.file, "file_loaded": cfg.file_loaded, "values": Value::Object(values)}),
    ))
}

/// The config loaded, so it is valid. What is left to say is whether the roots are set.
pub fn check(cfg: &Config) -> Result<Outcome> {
    let (repos, worktrees) = cfg.roots()?;
    Ok(Outcome::ok(
        format!(
            "ok: repos {}, worktrees {}\n",
            repos.display(),
            worktrees.display()
        ),
        json!({"ok": true, "repos": repos, "worktrees": worktrees}),
    ))
}

/// Write the example with placeholders when no file exists. Never overwrites one.
pub fn init(env: &Env) -> Result<Outcome> {
    let Some((p, _)) = config_path(env) else {
        return Err(Error::config(
            "no config file location: WT_CONFIG is empty or HOME is not set",
        ));
    };
    if let Some(sb) = env.non_empty("WT_SANDBOX") {
        let sb = paths::canon(Path::new(&sb));
        if !paths::under(&paths::canon(&p), &sb, false) {
            return Err(Error::config(format!(
                "WT_SANDBOX is {} but the config file {} is outside it",
                sb.display(),
                p.display()
            )));
        }
    }
    if p.symlink_metadata().is_ok() {
        return Err(Error::new(
            Code::Conflict,
            format!("{} exists; it is not overwritten", p.display()),
        ));
    }
    let io =
        |e: std::io::Error| Error::new(Code::Failed, format!("cannot write {}: {e}", p.display()));
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    std::fs::write(&p, EXAMPLE).map_err(io)?;
    eprintln!(
        "wt: wrote {}; set roots.repos and roots.worktrees in it",
        p.display()
    );
    Ok(Outcome::ok(
        format!("{}\n", p.display()),
        json!({"path": p, "written": true}),
    ))
}
