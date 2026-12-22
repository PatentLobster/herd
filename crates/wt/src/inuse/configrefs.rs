//! Config files that may run something from a worktree path: MCP server tables, shell startup
//! files, launch agents, the crontab. The list is config, not code.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use crate::config::Config;
use crate::exec;
use crate::glob;
use crate::inuse::ConfigRef;
use crate::paths;

fn collect<'a>(v: &'a Value, segs: &[&str], out: &mut Vec<&'a Value>) {
    match segs.split_first() {
        None => out.push(v),
        Some((seg, rest)) => {
            if let Value::Object(m) = v {
                if *seg == "*" {
                    for child in m.values() {
                        collect(child, rest, out);
                    }
                } else if let Some(child) = m.get(*seg) {
                    collect(child, rest, out);
                }
            }
        }
    }
}

/// The parts of a JSON document named by dotted key paths (`*` matches any key), as text.
pub fn json_parts(doc: &Value, keys: &[String]) -> String {
    let mut found: Vec<&Value> = Vec::new();
    for key in keys {
        let segs: Vec<&str> = key.split('.').collect();
        collect(doc, &segs, &mut found);
    }
    found
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn scan(cfg: &Config) -> Vec<ConfigRef> {
    let home = cfg.home.as_deref();
    let mut refs = Vec::new();
    for j in &cfg.in_use.json_refs {
        let Ok(text) = std::fs::read_to_string(&j.file) else {
            continue;
        };
        // Only the named keys are read, because the rest of such a file can name every folder
        // ever opened. A file that does not parse is read whole: more matches, never fewer.
        let body = match serde_json::from_str::<Value>(&text) {
            Ok(doc) => json_parts(&doc, &j.keys),
            Err(_) => text,
        };
        let what = j
            .keys
            .first()
            .and_then(|k| k.rsplit('.').next())
            .unwrap_or("");
        refs.push(ConfigRef {
            label: format!("{} {}", paths::tilde(Path::new(&j.file), home), what)
                .trim()
                .to_string(),
            text: body.to_lowercase(),
        });
    }
    for pattern in &cfg.in_use.config_files {
        for file in glob::expand(pattern, 2_000) {
            if let Ok(bytes) = std::fs::read(&file) {
                refs.push(ConfigRef {
                    label: paths::tilde(&file, home),
                    text: String::from_utf8_lossy(&bytes).to_lowercase(),
                });
            }
        }
    }
    if cfg.in_use.crontab {
        // No crontab, or no cron on this machine: nothing can run from one.
        // Started in `/` like every probe (see `procs`), never in the caller's folder.
        let out = exec::run(
            Command::new("crontab").arg("-l").current_dir("/"),
            Duration::from_secs(10),
        );
        if out.ok() && !out.stdout.is_empty() {
            refs.push(ConfigRef {
                label: "crontab".to_string(),
                text: String::from_utf8_lossy(&out.stdout).to_lowercase(),
            });
        }
    }
    refs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_named_keys_are_read() {
        let doc: Value = serde_json::from_str(
            r#"{"mcpServers": {"a": {"command": "/w/app/one/run"}},
                "projects": {"/home/user/src/x.y": {"mcpServers": {"b": {"command": "/w/app/two/run"}}, "history": ["/w/app/three"]}},
                "recent": ["/w/app/four"]}"#,
        )
        .unwrap();
        let text = json_parts(
            &doc,
            &[
                "mcpServers".to_string(),
                "projects.*.mcpServers".to_string(),
            ],
        );
        assert!(
            text.contains("/w/app/one/run") && text.contains("/w/app/two/run"),
            "{text}"
        );
        assert!(
            !text.contains("/w/app/three") && !text.contains("/w/app/four"),
            "{text}"
        );
        assert_eq!(json_parts(&doc, &["missing.key".to_string()]), "");
    }
}
