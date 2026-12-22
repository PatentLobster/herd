//! `artifacts config path|show|check|init`.

use crate::config::{Config, Env, EXAMPLE};
use crate::error::{Code, Error, Result};
use crate::output::Outcome;
use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;

/// Where the config file is looked for. Works when the file is missing or broken.
pub fn path(env: &Env) -> Result<Outcome> {
    let (file, _) = Config::file_path(env)?;
    let exists = file.as_deref().is_some_and(Path::is_file);
    let plain = file.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
    Ok(Outcome { plain, result: json!({"path": file, "exists": exists}), warnings: Vec::new() })
}

fn flatten(prefix: &str, v: &Value, out: &mut Vec<(String, String)>) {
    match v {
        Value::Object(m)
            if !m.is_empty() && !prefix.starts_with("check.views") && !prefix.starts_with("session.keys.") =>
        {
            for (k, x) in m {
                let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                flatten(&key, x, out);
            }
        }
        other => out.push((prefix.to_string(), other.to_string())),
    }
}

/// The effective config with the source of every value.
pub fn show(cfg: &Config) -> Result<Outcome> {
    let doc = cfg.show();
    let mut lines = Vec::new();
    flatten("", &doc["values"], &mut lines);
    let source = |key: &str| {
        let mut k = key;
        loop {
            if let Some(s) = cfg.sources.get(k) {
                return s.clone();
            }
            match k.rsplit_once('.') {
                Some((head, _)) => k = head,
                None => return "default".to_string(),
            }
        }
    };
    let file = cfg.file.as_ref().map_or("none".to_string(), |p| p.display().to_string());
    let mut plain = format!("# config file: {file}");
    for (key, value) in &lines {
        plain.push_str(&format!("\n{key} = {value}  # {}", source(key)));
    }
    Ok(Outcome { plain, result: doc, warnings: Vec::new() })
}

/// The config loaded, so it is valid.
pub fn check(cfg: &Config) -> Result<Outcome> {
    let file = cfg.file.as_ref().map_or("no config file; built-in defaults".to_string(), |p| p.display().to_string());
    Ok(Outcome { plain: format!("ok: {file}"), result: json!({"ok": true, "file": cfg.file}), warnings: Vec::new() })
}

/// Write the example when no file exists. Never overwrites one.
pub fn init(env: &Env) -> Result<Outcome> {
    let (file, _) = Config::file_path(env)?;
    let file =
        file.ok_or_else(|| Error::config("ARTIFACTS_CONFIG is empty, which means \"no file\"; nothing to write"))?;
    if let Some(sandbox) = env.get("ARTIFACTS_SANDBOX") {
        if !file.starts_with(sandbox) {
            return Err(Error::config(format!("ARTIFACTS_SANDBOX is set and {} is outside it", file.display())));
        }
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| Error::io(format!("cannot create {}", dir.display()), &e))?;
    }
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&file) {
        Ok(mut f) => {
            f.write_all(EXAMPLE.as_bytes()).map_err(|e| Error::io(format!("cannot write {}", file.display()), &e))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(Error::new(Code::Conflict, format!("{} exists; it was left as it is", file.display())));
        }
        Err(e) => return Err(Error::io(format!("cannot create {}", file.display()), &e)),
    }
    Ok(Outcome { plain: format!("wrote {}", file.display()), result: json!({"path": file}), warnings: Vec::new() })
}
