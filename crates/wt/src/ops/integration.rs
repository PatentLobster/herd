//! `wt integration show <claude|codex|cursor|instructions>`.
//!
//! Print only. `wt` does not edit a harness config or an instruction file: those belong to the
//! owner and are often kept in a dotfiles manager, and v1's installer replaced other tools'
//! hook entries. This prints the snippet and names the file it belongs in.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::ops::Outcome;
use crate::paths;

pub const USAGE: &str = "usage: wt integration show claude|codex|cursor|instructions";

/// Where each harness keeps its hook entries, relative to its state folder, and what `doctor`
/// looks for in it.
pub struct HookFile {
    pub harness: &'static str,
    pub file: &'static str,
}

pub const HOOK_FILES: &[HookFile] = &[
    HookFile {
        harness: "claude",
        file: "settings.json",
    },
    HookFile {
        harness: "codex",
        file: "hooks.json",
    },
    HookFile {
        harness: "cursor",
        file: "hooks.json",
    },
];

/// The hook file of a harness, when that harness is enabled and has a state folder.
pub fn hook_file(cfg: &Config, harness: &str) -> Option<PathBuf> {
    let spec = HOOK_FILES.iter().find(|h| h.harness == harness)?;
    let h = cfg.harness.get(harness)?;
    if !h.enabled {
        return None;
    }
    Some(h.state_dir.as_ref()?.join(spec.file))
}

/// The JSON to merge into a harness's hook file. `bin` is the absolute path of this binary; the
/// command strings are `<bin> guard`, `<bin> guard --cursor`, `<bin> hook create` and
/// `<bin> hook remove` and must stay the same across versions.
pub fn snippet(harness: &str, bin: &str) -> Option<Value> {
    let guard = format!("{bin} guard");
    Some(match harness {
        "claude" => json!({"hooks": {
            "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": guard, "timeout": 5}]}],
            "WorktreeCreate": [{"hooks": [{"type": "command", "command": format!("{bin} hook create"), "timeout": 120}]}],
            "WorktreeRemove": [{"hooks": [{"type": "command", "command": format!("{bin} hook remove"), "timeout": 120}]}],
        }}),
        // With a matcher, so the hook does not fire on patches.
        "codex" => json!({"hooks": {
            "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": guard, "timeout": 5}]}],
        }}),
        "cursor" => json!({"version": 1, "hooks": {
            "beforeShellExecution": [{"command": format!("{bin} guard --cursor")}],
        }}),
        _ => return None,
    })
}

/// The "Worktrees" section for agent instruction files, rendered from the config.
pub fn instructions(cfg: &Config) -> String {
    let home = cfg.home.as_deref();
    let show = |p: Option<&Path>| p.map(|p| paths::tilde(p, home)).unwrap_or_default();
    let worktrees = show(cfg.worktrees.as_deref());
    let repos = show(cfg.repos.as_deref());
    let remote = &cfg.remote;
    format!(
        "{marker}\n\
Git worktrees live in `{worktrees}/<repo>/<slug>`. Parent checkouts (`{repos}/<repo>`) stay on their default branch.\n\
- Start branch work with `wt new <repo> <branch>`. It fetches, branches off the default branch on {remote} (or opens the branch if it exists) and prints the worktree path; work there. Do not run `git worktree add` anywhere else, and do not switch branches in a parent checkout. A hook blocks both.\n\
- Only when the user asks to run or apply a branch from the parent folder (a tool or config bound to `{repos}/<repo>`): `wt promote <repo> <branch>`, then `wt demote <repo>` to put it back.\n\
- When the work is merged, remove its worktree with `wt rm <repo> <branch>`. It refuses while the worktree is in use (a process or a session inside it) and when anything is unsaved; the branch is kept. `wt ls` lists all worktrees; `wt clean` shows which ones can go.\n",
        marker = cfg.doctor.instruction_marker
    )
}

pub fn show(cfg: &Config, what: &str) -> Result<Outcome> {
    if what == "instructions" {
        let text = instructions(cfg);
        return Ok(Outcome::ok(
            text.clone(),
            json!({"what": what, "text": text, "file": null}),
        ));
    }
    let bin = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "wt".to_string());
    let Some(snip) = snippet(what, &bin) else {
        return Err(Error::usage(USAGE));
    };
    let file = hook_file(cfg, what);
    let pretty = serde_json::to_string_pretty(&snip).unwrap_or_else(|_| snip.to_string());
    let home = cfg.home.as_deref();
    let mut text = String::new();
    match &file {
        Some(f) => text.push_str(&format!(
            "# Merge this into {} (wt does not edit it):\n",
            paths::tilde(f, home)
        )),
        None => text.push_str(&format!(
            "# The {what} harness is switched off or has no state folder in the config. The snippet:\n"
        )),
    }
    text.push_str(&pretty);
    text.push('\n');
    match what {
        "claude" => text.push_str(
            "# Add to the lists that are already there; do not replace another tool's entries.\n",
        ),
        "codex" => text.push_str(
            "# Codex runs a hook only after you trusted its exact definition; a changed command is skipped until trusted again.\n",
        ),
        "cursor" => text.push_str(
            "# Cursor also loads Claude Code hooks by default, so the guard may run twice per command (same answer both times).\n",
        ),
        _ => {}
    }
    Ok(Outcome::ok(
        text,
        json!({"what": what, "file": file, "snippet": snip}),
    ))
}
