//! Hook payload to request. The reader accepts the union of the Claude Code,
//! Codex and Cursor shapes, whatever dialect the answer is written in.

use std::path::PathBuf;

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandInput {
    /// A command line for a shell.
    Script(String),
    /// An argument vector that is run without a shell (older Codex shape).
    Argv(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// `tool_name`, when the payload has one.
    pub tool: Option<String>,
    pub command: CommandInput,
    /// The folder the command would run in. None when the payload names none.
    pub cwd: Option<PathBuf>,
}

fn command_of(v: &Value) -> Result<Option<CommandInput>, &'static str> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(CommandInput::Script(s.clone()))),
        Value::Array(items) => {
            let mut argv = Vec::with_capacity(items.len());
            for it in items {
                match it {
                    Value::String(s) => argv.push(s.clone()),
                    _ => return Err("the command list holds something that is not a string"),
                }
            }
            Ok(Some(CommandInput::Argv(argv)))
        }
        _ => Err("the command is neither a string nor a list"),
    }
}

fn dir_of(v: Option<&Value>) -> Option<PathBuf> {
    let s = v?.as_str()?;
    let p = PathBuf::from(s);
    p.is_absolute().then_some(p)
}

/// Build the request. `Ok(None)` means there is no command to look at. `Err` is a payload of the
/// wrong shape: the caller allows and logs.
pub fn parse(v: &Value) -> Result<Option<Request>, &'static str> {
    let Value::Object(top) = v else {
        return Err("the payload is not a JSON object");
    };
    let tool_input = match top.get("tool_input") {
        None | Some(Value::Null) => None,
        Some(Value::Object(m)) => Some(m),
        Some(_) => return Err("tool_input is not an object"),
    };
    let mut command = match top.get("command") {
        Some(c) => command_of(c)?,
        None => None,
    };
    if command.is_none() {
        if let Some(ti) = tool_input {
            for key in ["command", "cmd"] {
                if let Some(c) = ti.get(key) {
                    command = command_of(c)?;
                    if command.is_some() {
                        break;
                    }
                }
            }
        }
    }
    let Some(command) = command else {
        return Ok(None);
    };
    // The tool's own folder wins over the session folder.
    let cwd = tool_input
        .and_then(|ti| {
            ["workdir", "working_directory", "cwd"]
                .iter()
                .find_map(|k| dir_of(ti.get(*k)))
        })
        .or_else(|| dir_of(top.get("cwd")));
    let tool = top
        .get("tool_name")
        .and_then(Value::as_str)
        .map(String::from);
    Ok(Some(Request { tool, command, cwd }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn script(s: &str) -> CommandInput {
        CommandInput::Script(s.to_string())
    }

    #[test]
    fn claude_code_shape() {
        let v = json!({"session_id": "s-1", "transcript_path": "/home/user/.claude/projects/p/s-1.jsonl",
            "cwd": "/home/user/src/example-repo", "permission_mode": "default", "hook_event_name": "PreToolUse",
            "tool_name": "Bash", "tool_input": {"command": "git switch feature/ACME-123", "description": "Switch branch"},
            "tool_use_id": "toolu_1"});
        let r = parse(&v).unwrap().unwrap();
        assert_eq!(r.tool.as_deref(), Some("Bash"));
        assert_eq!(r.command, script("git switch feature/ACME-123"));
        assert_eq!(r.cwd, Some(PathBuf::from("/home/user/src/example-repo")));
    }

    #[test]
    fn codex_shapes() {
        let v = json!({"session_id": "s-2", "transcript_path": null, "cwd": "/home/user/session",
            "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_use_id": "call_1",
            "tool_input": {"command": "git worktree add ../scratch -b feature/ACME-123"}});
        let r = parse(&v).unwrap().unwrap();
        assert_eq!(
            r.command,
            script("git worktree add ../scratch -b feature/ACME-123")
        );
        // Older shape: a list and the tool's own folder, which wins over the session folder.
        let v = json!({"cwd": "/home/user/session", "tool_name": "shell",
            "tool_input": {"command": ["bash", "-lc", "git switch x"], "workdir": "/home/user/src/example-repo"}});
        let r = parse(&v).unwrap().unwrap();
        assert_eq!(
            r.command,
            CommandInput::Argv(vec!["bash".into(), "-lc".into(), "git switch x".into()])
        );
        assert_eq!(r.cwd, Some(PathBuf::from("/home/user/src/example-repo")));
        let v = json!({"tool_input": {"cmd": "ls", "working_directory": "/a"}});
        let r = parse(&v).unwrap().unwrap();
        assert_eq!(
            (r.command, r.cwd, r.tool),
            (script("ls"), Some(PathBuf::from("/a")), None)
        );
    }

    #[test]
    fn cursor_shape() {
        let v = json!({"command": "gh pr checkout 12", "cwd": "/home/user/src/example-repo", "sandbox": false,
            "hook_event_name": "beforeShellExecution", "workspace_roots": ["/home/user/src/example-repo"],
            "user_email": null, "transcript_path": null});
        let r = parse(&v).unwrap().unwrap();
        assert_eq!(r.command, script("gh pr checkout 12"));
        assert_eq!(r.tool, None);
        assert_eq!(r.cwd, Some(PathBuf::from("/home/user/src/example-repo")));
    }

    #[test]
    fn no_folder_or_a_relative_one_is_none() {
        assert_eq!(parse(&json!({"command": "ls"})).unwrap().unwrap().cwd, None);
        assert_eq!(
            parse(&json!({"command": "ls", "cwd": "relative/dir"}))
                .unwrap()
                .unwrap()
                .cwd,
            None
        );
        assert_eq!(
            parse(&json!({"command": "ls", "cwd": ""}))
                .unwrap()
                .unwrap()
                .cwd,
            None
        );
        assert_eq!(
            parse(&json!({"command": "ls", "cwd": 5}))
                .unwrap()
                .unwrap()
                .cwd,
            None
        );
    }

    #[test]
    fn nothing_to_check() {
        assert_eq!(parse(&json!({})).unwrap(), None);
        assert_eq!(
            parse(&json!({"tool_name": "Read", "tool_input": {"file_path": "/x"}})).unwrap(),
            None
        );
        assert_eq!(
            parse(&json!({"command": null, "tool_input": null})).unwrap(),
            None
        );
    }

    #[test]
    fn wrong_shapes_are_errors_not_crashes() {
        assert!(parse(&json!([1, 2])).is_err());
        assert!(parse(&json!("text")).is_err());
        assert!(parse(&json!({"tool_input": "git switch x"})).is_err());
        assert!(parse(&json!({"command": 5})).is_err());
        assert!(parse(&json!({"tool_input": {"command": {"a": 1}}})).is_err());
        assert!(parse(&json!({"tool_input": {"command": ["git", 1]}})).is_err());
    }
}
