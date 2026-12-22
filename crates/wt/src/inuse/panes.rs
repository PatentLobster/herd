//! Terminal panes known to a multiplexer or a daemon: an optional, injectable source.
//!
//! `wt` never needs one. Whoever has such a view (a terminal multiplexer, a session daemon)
//! can be asked for it: through `in_use.pane_snapshot` in the config (a command that prints
//! JSON), or by handing a `PaneSource` to `inuse::gather` from code. Tests use `FixedPanes`.
//! A pane's folder is also the working directory of a local process, which the `cwd` probe
//! sees by itself; this source adds a name to it and covers a server that reports folders the
//! process table cannot show. A source that fails is reported as a warning and blocks nothing.

use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use crate::exec;

/// One pane and the folders it is in (its shell's and its foreground program's).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pane {
    pub id: String,
    pub cwds: Vec<String>,
}

pub trait PaneSource {
    /// Short name for labels and messages (`<name>:<pane id>`).
    fn name(&self) -> String;
    fn panes(&self) -> Result<Vec<Pane>, String>;
}

/// A fixed list. For tests and for callers that already hold a snapshot.
#[derive(Debug, Clone)]
pub struct FixedPanes {
    pub name: String,
    pub panes: Result<Vec<Pane>, String>,
}

impl PaneSource for FixedPanes {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn panes(&self) -> Result<Vec<Pane>, String> {
        self.panes.clone()
    }
}

/// Runs the configured command and reads the JSON it prints.
#[derive(Debug, Clone)]
pub struct CommandPanes {
    pub argv: Vec<String>,
    pub timeout: Duration,
}

impl CommandPanes {
    /// None when no command is configured.
    pub fn from_argv(argv: &[String]) -> Option<CommandPanes> {
        if argv.is_empty() || argv[0].is_empty() {
            return None;
        }
        Some(CommandPanes {
            argv: argv.to_vec(),
            timeout: Duration::from_secs(10),
        })
    }
}

impl PaneSource for CommandPanes {
    fn name(&self) -> String {
        self.argv
            .first()
            .and_then(|p| p.rsplit('/').next())
            .unwrap_or("pane")
            .to_string()
    }

    fn panes(&self) -> Result<Vec<Pane>, String> {
        // Started in `/` like every probe (see `procs`), never in the caller's folder: the
        // command would otherwise report itself, or be seen by `lsof`, inside a worktree.
        let out = exec::run(
            Command::new(&self.argv[0])
                .args(&self.argv[1..])
                .current_dir("/"),
            self.timeout,
        );
        if !out.ok() {
            return Err(format!("{}: {}", self.argv[0], out.err_text()));
        }
        let doc: Value = serde_json::from_slice(&out.stdout)
            .map_err(|e| format!("{}: output is not JSON ({e})", self.argv[0]))?;
        Ok(parse_snapshot(&doc))
    }
}

/// Every JSON object, at any depth, that has a text `cwd` or `foreground_cwd` is a pane. Its id
/// is `pane_id`, else `id`, else its position. The shape of the document around the panes does
/// not matter, so a snapshot may wrap them in any envelope.
pub fn parse_snapshot(doc: &Value) -> Vec<Pane> {
    fn walk(v: &Value, out: &mut Vec<Pane>) {
        match v {
            Value::Object(m) => {
                let cwds: Vec<String> = ["cwd", "foreground_cwd"]
                    .iter()
                    .filter_map(|k| m.get(*k).and_then(Value::as_str))
                    .filter(|s| s.starts_with('/'))
                    .map(String::from)
                    .collect();
                if !cwds.is_empty() {
                    let id = ["pane_id", "id"]
                        .iter()
                        .find_map(|k| match m.get(*k) {
                            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
                            Some(Value::Number(n)) => Some(n.to_string()),
                            _ => None,
                        })
                        .unwrap_or_else(|| (out.len() + 1).to_string());
                    out.push(Pane { id, cwds });
                }
                for child in m.values() {
                    walk(child, out);
                }
            }
            Value::Array(a) => {
                for child in a {
                    walk(child, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(doc, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn panes_are_found_inside_any_envelope() {
        let doc = json!({"id": "req-1", "result": {"snapshot": {"panes": [
            {"pane_id": "p1", "cwd": "/home/user/src/example-repo", "focused": true},
            {"pane_id": "p2", "cwd": "/home/user", "foreground_cwd": "/home/user/src/worktrees/example-repo/x"},
            {"pane_id": "p3"},
            {"id": 7, "cwd": "relative/ignored"},
            {"id": 8, "foreground_cwd": "/srv/x"}
        ]}}});
        let panes = parse_snapshot(&doc);
        assert_eq!(
            panes,
            vec![
                Pane {
                    id: "p1".into(),
                    cwds: vec!["/home/user/src/example-repo".into()]
                },
                Pane {
                    id: "p2".into(),
                    cwds: vec![
                        "/home/user".into(),
                        "/home/user/src/worktrees/example-repo/x".into()
                    ]
                },
                Pane {
                    id: "8".into(),
                    cwds: vec!["/srv/x".into()]
                },
            ]
        );
        assert!(parse_snapshot(&json!([1, "x", null])).is_empty());
    }

    #[test]
    fn no_command_means_no_source() {
        assert!(CommandPanes::from_argv(&[]).is_none());
        assert!(CommandPanes::from_argv(&[String::new()]).is_none());
        let c = CommandPanes::from_argv(&["/opt/tools/mux".into(), "snapshot".into()]).unwrap();
        assert_eq!(c.name(), "mux");
    }

    #[test]
    fn a_command_that_fails_or_prints_no_json_is_an_error_not_a_crash() {
        let c = CommandPanes::from_argv(&["/nonexistent/pane-source-for-wt-tests".into()]).unwrap();
        assert!(c.panes().is_err());
        let c =
            CommandPanes::from_argv(&["sh".into(), "-c".into(), "echo not json".into()]).unwrap();
        assert!(c.panes().unwrap_err().contains("not JSON"));
        let c = CommandPanes::from_argv(&[
            "sh".into(),
            "-c".into(),
            "echo '{\"panes\":[{\"pane_id\":\"a\",\"cwd\":\"/x/y\"}]}'".into(),
        ])
        .unwrap();
        assert_eq!(c.panes().unwrap()[0].id, "a");
    }
}
