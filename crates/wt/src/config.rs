//! Config loading and validation.
//!
//! Precedence per value: `WT_*` variable, then the file, then the built-in default. There is no
//! built-in default for the two roots.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use regex_lite::Regex;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::paths;

/// The text `wt config init` writes.
pub const EXAMPLE: &str = include_str!("../config.example.toml");

/// Where environment variables come from. Tests pass a map; the binary reads the process.
#[derive(Debug, Clone)]
pub enum Env {
    Process,
    Map(BTreeMap<String, String>),
}

impl Env {
    pub fn from_pairs(pairs: &[(&str, &str)]) -> Env {
        Env::Map(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    /// The value when the variable is set (possibly empty).
    pub fn get(&self, key: &str) -> Option<String> {
        match self {
            Env::Process => std::env::var_os(key).map(|v| v.to_string_lossy().into_owned()),
            Env::Map(m) => m.get(key).cloned(),
        }
    }

    /// The value when the variable is set and not empty.
    pub fn non_empty(&self, key: &str) -> Option<String> {
        self.get(key).filter(|v| !v.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderItem {
    RemoteHead,
    Local(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Managed,
    Everywhere,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoftSignals {
    Warn,
    Block,
}

#[derive(Debug, Clone)]
pub struct JsonRef {
    pub file: String,
    pub keys: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct InUse {
    pub cwd: bool,
    pub processes: bool,
    pub open_files: bool,
    pub crontab: bool,
    /// Absolute glob patterns (`~` already expanded).
    pub config_files: Vec<String>,
    pub json_refs: Vec<JsonRef>,
    /// Command (argv) that prints a JSON snapshot of terminal panes. Empty: no pane source.
    pub pane_snapshot: Vec<String>,
    /// The caller's own pane id, read from the variable `in_use.pane_self_env` names.
    pub pane_self: Option<String>,
}

/// Optional checks of `wt doctor`. All empty by default.
#[derive(Debug, Clone, Default)]
pub struct Doctor {
    /// (TOML file, dotted key): the value must be a folder under the worktrees root.
    pub toml_dirs: Vec<(PathBuf, String)>,
    /// Symlinks that must point into the worktrees root.
    pub symlinks: Vec<PathBuf>,
    /// Files that must contain `instruction_marker`.
    pub instruction_files: Vec<PathBuf>,
    pub instruction_marker: String,
}

#[derive(Debug, Clone, Default)]
pub struct Harness {
    pub enabled: bool,
    pub state_dir: Option<PathBuf>,
    pub live_sessions: Option<String>,
    pub transcripts: Option<String>,
    pub own_line: Option<String>,
    pub resume_links: bool,
    pub process_names: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Pr {
    pub lookup: bool,
    pub hosts: Vec<String>,
    pub author: String,
    pub limit: u64,
    pub ttl_seconds: u64,
    pub timeout_seconds: u64,
}

#[derive(Debug, Clone)]
pub struct Guard {
    pub enabled: bool,
    pub scope: Scope,
    pub block_worktree_add: bool,
    pub block_worktree_move: bool,
    pub block_parent_switch: bool,
    pub block_gh_pr_checkout: bool,
    pub shell_tools: Vec<String>,
    pub deadline_ms: u64,
    pub msg_worktree_add: Option<String>,
    pub msg_parent_switch: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RepoOverride {
    pub default_branch: Option<String>,
    pub extra_worktree_dirs: Vec<String>,
    pub guard: bool,
}

/// The effective configuration.
#[derive(Debug, Clone)]
pub struct Config {
    /// The config file path that was looked at (it may not exist).
    pub file: Option<PathBuf>,
    pub file_loaded: bool,
    pub home: Option<PathBuf>,

    /// Canonical. None until the config or the environment names it.
    pub repos: Option<PathBuf>,
    /// Canonical. None until the config or the environment names it.
    pub worktrees: Option<PathBuf>,
    pub extra: Vec<PathBuf>,
    pub state: Option<PathBuf>,
    /// Compare paths without case (the repos root sits on a case-insensitive file system).
    pub fold_case: bool,

    pub max_depth: usize,
    pub exclude: Vec<String>,

    pub default_order: Vec<OrderItem>,
    pub remote: String,
    pub fallback: String,

    pub strip_prefixes: Vec<String>,
    pub new_patterns: Vec<Regex>,
    pub protected: Vec<String>,
    pub hook_passthrough: Vec<Regex>,
    pub hook_prefix: String,

    pub fetch: bool,
    pub fetch_timeout_seconds: u64,
    pub copy_worktreeinclude: bool,

    pub recent_hours: f64,
    pub regenerable_names: Vec<String>,
    pub regenerable_suffixes: Vec<String>,
    pub move_strays: bool,
    pub tidy_empty_dirs: Vec<String>,
    /// A lock is stale only when one of these matches its whole reason and the process id in
    /// the first group is gone. Each is compiled as `^(?:pattern)$`. Empty: no lock is stale.
    pub stale_lock_patterns: Vec<Regex>,

    pub rm_soft_signals: SoftSignals,
    pub in_use: InUse,
    pub harness: BTreeMap<String, Harness>,
    pub pr: Pr,
    pub guard: Guard,
    pub doctor: Doctor,
    pub repo: BTreeMap<String, RepoOverride>,

    pub offline: bool,
    pub actor: String,

    /// Where each shown value came from: `default`, `file` or `env:NAME`.
    pub sources: BTreeMap<String, String>,
    raw: BTreeMap<String, Value>,
}

// ── the file ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FileConfig {
    roots: FRoots,
    repos: FRepos,
    default_branch: FDefaultBranch,
    branch: FBranch,
    new: FNew,
    clean: FClean,
    rm: FRm,
    in_use: FInUse,
    harness: BTreeMap<String, FHarness>,
    pr: FPr,
    guard: FGuard,
    doctor: FDoctor,
    repo: BTreeMap<String, FRepo>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FDoctor {
    toml_dirs_under_worktrees: Option<Vec<String>>,
    symlinks_into_worktrees: Option<Vec<String>>,
    instruction_files: Option<Vec<String>>,
    instruction_marker: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FRoots {
    repos: Option<String>,
    worktrees: Option<String>,
    extra: Option<Vec<String>>,
    state: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FRepos {
    max_depth: Option<usize>,
    exclude: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FDefaultBranch {
    order: Option<Vec<String>>,
    remote: Option<String>,
    fallback: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FBranch {
    strip_prefixes: Option<Vec<String>>,
    new_patterns: Option<Vec<String>>,
    protected: Option<Vec<String>>,
    hook_passthrough: Option<Vec<String>>,
    hook_prefix: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FNew {
    fetch: Option<bool>,
    fetch_timeout_seconds: Option<u64>,
    copy_worktreeinclude: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FClean {
    recent_hours: Option<f64>,
    regenerable_names: Option<Vec<String>>,
    regenerable_suffixes: Option<Vec<String>>,
    move_strays: Option<bool>,
    tidy_empty_dirs: Option<Vec<String>>,
    stale_lock_patterns: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FRm {
    soft_signals: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FInUse {
    cwd: Option<bool>,
    processes: Option<bool>,
    open_files: Option<bool>,
    crontab: Option<bool>,
    config_files: Option<Vec<String>>,
    json_refs: Option<Vec<FJsonRef>>,
    pane_snapshot: Option<Vec<String>>,
    pane_self_env: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FJsonRef {
    file: String,
    keys: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FHarness {
    enabled: Option<bool>,
    state_dir: Option<String>,
    live_sessions: Option<String>,
    transcripts: Option<String>,
    own_line: Option<String>,
    resume_links: Option<bool>,
    process_names: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FPr {
    lookup: Option<String>,
    hosts: Option<Vec<String>>,
    author: Option<String>,
    limit: Option<u64>,
    ttl_seconds: Option<u64>,
    timeout_seconds: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FGuard {
    enabled: Option<bool>,
    scope: Option<String>,
    block_worktree_add: Option<bool>,
    block_worktree_move: Option<bool>,
    block_parent_switch: Option<bool>,
    block_gh_pr_checkout: Option<bool>,
    shell_tools: Option<Vec<String>>,
    deadline_ms: Option<u64>,
    messages: FMessages,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FMessages {
    worktree_add: Option<String>,
    parent_switch: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FRepo {
    default_branch: Option<String>,
    extra_worktree_dirs: Option<Vec<String>>,
    guard: Option<bool>,
}

// ── lookup ───────────────────────────────────────────────────────────────────────

/// The config file to use: (path, named explicitly through `WT_CONFIG`). None when `WT_CONFIG`
/// is set to the empty string ("no file") or no home folder is known.
pub fn config_path(env: &Env) -> Option<(PathBuf, bool)> {
    if let Some(v) = env.get("WT_CONFIG") {
        if v.is_empty() {
            return None;
        }
        let home = env.non_empty("HOME").map(PathBuf::from);
        return Some((paths::expand_tilde(&v, home.as_deref()), true));
    }
    let mut candidates = Vec::new();
    if let Some(x) = env.non_empty("XDG_CONFIG_HOME") {
        candidates.push(PathBuf::from(x).join("wt/config.toml"));
    }
    if let Some(h) = env.non_empty("HOME") {
        candidates.push(PathBuf::from(h).join(".config/wt/config.toml"));
    }
    let first = candidates.first().cloned()?;
    let found = candidates.into_iter().find(|p| p.is_file());
    Some((found.unwrap_or(first), false))
}

fn truthy(v: &str) -> bool {
    !matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "off" | "false" | "no"
    )
}

struct Picker {
    sources: BTreeMap<String, String>,
    raw: BTreeMap<String, Value>,
}

impl Picker {
    /// Choose env, then file, then default; remember where the value came from.
    fn pick<T: Clone + serde::Serialize>(
        &mut self,
        key: &str,
        env: Option<(&str, T)>,
        file: Option<T>,
        default: T,
    ) -> T {
        let (value, source) = match (env, file) {
            (Some((name, v)), _) => (v, format!("env:{name}")),
            (None, Some(v)) => (v, "file".to_string()),
            (None, None) => (default, "default".to_string()),
        };
        self.sources.insert(key.to_string(), source);
        self.raw.insert(
            key.to_string(),
            serde_json::to_value(&value).unwrap_or(Value::Null),
        );
        value
    }
}

fn root_path(key: &str, raw: &str, home: Option<&Path>, min_components: usize) -> Result<PathBuf> {
    if raw.starts_with('~') && home.is_none() {
        return Err(Error::config(format!(
            "{key} = {raw:?} needs a home folder, and HOME is not set"
        )));
    }
    let p = paths::expand_tilde(raw, home);
    if !p.is_absolute() {
        return Err(Error::config(format!(
            "{key} = {raw:?} must be an absolute path"
        )));
    }
    let p = paths::lexical(&p);
    let normal = p
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    if normal == 0 {
        return Err(Error::config(format!(
            "{key} must not be the file system root"
        )));
    }
    let c = paths::canon(&p);
    if let Some(h) = home {
        let hc = paths::canon(h);
        if c == hc || p == h {
            return Err(Error::config(format!("{key} must not be the home folder")));
        }
    }
    if normal < min_components {
        return Err(Error::config(format!(
            "{key} = {raw:?} is too close to the file system root; it needs at least {min_components} path components"
        )));
    }
    Ok(c)
}

fn compile(key: &str, patterns: &[String]) -> Result<Vec<Regex>> {
    patterns
        .iter()
        .map(|p| Regex::new(p).map_err(|e| Error::config(format!("{key}: bad pattern {p:?}: {e}"))))
        .collect()
}

/// As `compile`, with each pattern anchored at both ends: it has to match the whole text.
fn compile_whole(key: &str, patterns: &[String]) -> Result<Vec<Regex>> {
    patterns
        .iter()
        .map(|p| {
            Regex::new(&format!("^(?:{p})$"))
                .map_err(|e| Error::config(format!("{key}: bad pattern {p:?}: {e}")))
        })
        .collect()
}

fn expand_str(s: &str, home: Option<&Path>) -> String {
    paths::expand_tilde(s, home).to_string_lossy().into_owned()
}

fn builtin_harnesses(home: Option<&Path>) -> BTreeMap<String, Harness> {
    let dir = |s: &str| home.map(|h| h.join(s));
    let mut m = BTreeMap::new();
    m.insert(
        "claude".to_string(),
        Harness {
            enabled: true,
            state_dir: dir(".claude"),
            live_sessions: Some("sessions/*.json".to_string()),
            transcripts: Some("projects/*/{session_id}.jsonl".to_string()),
            own_line: Some("\"type\":\"assistant\"".to_string()),
            // Off until the owner turns it on: it writes into the harness's own folder.
            resume_links: false,
            process_names: Vec::new(),
        },
    );
    m.insert(
        "codex".to_string(),
        Harness {
            enabled: true,
            state_dir: dir(".codex"),
            transcripts: Some("sessions/**/*.jsonl*".to_string()),
            process_names: vec!["codex".to_string()],
            ..Harness::default()
        },
    );
    m.insert(
        "pi".to_string(),
        Harness {
            enabled: true,
            state_dir: dir(".pi/agent"),
            transcripts: Some("sessions/**/*.jsonl".to_string()),
            process_names: vec!["pi".to_string()],
            ..Harness::default()
        },
    );
    m.insert(
        "cursor".to_string(),
        Harness {
            enabled: true,
            state_dir: dir(".cursor"),
            ..Harness::default()
        },
    );
    m
}

const DEFAULT_CONFIG_FILES: &[&str] = &[
    "~/.codex/config.toml",
    "~/.cursor/mcp.json",
    "~/.config/herdr/config.toml",
    "~/.zshrc",
    "~/.zprofile",
    "~/.zshenv",
    "~/.bashrc",
    "~/.pi/agent/settings.json",
    "~/Library/Application Support/Claude/claude_desktop_config.json",
    "~/Library/LaunchAgents/*.plist",
];

const DEFAULT_REGEN_NAMES: &[&str] = &[
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    "target",
    "dist",
    "build",
    ".next",
    ".turbo",
    ".cache",
    "coverage",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".gradle",
    ".tox",
    ".DS_Store",
];

/// The lock reason a harness writes for its own worktrees: any text that ends in `(pid N)`.
/// Every other reason is somebody's "do not touch" and stays a live lock.
pub const DEFAULT_STALE_LOCK_PATTERNS: &[&str] = &[r".*\(pid (\d+)\)"];

const DEFAULT_REGEN_SUFFIXES: &[&str] = &[".pyc", ".tsbuildinfo", ".egg-info"];

const DEFAULT_SHELL_TOOLS: &[&str] = &["Bash", "Shell", "shell", "exec_command", "local_shell"];

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

impl Config {
    /// Load, merge and validate. Any problem is a `Code::Config` error (exit 8).
    pub fn load(env: &Env) -> Result<Config> {
        let home = env.non_empty("HOME").map(PathBuf::from);
        let home_ref = home.as_deref();
        let path = config_path(env);
        let mut file = FileConfig::default();
        let mut file_loaded = false;
        if let Some((p, explicit)) = &path {
            match std::fs::read_to_string(p) {
                Ok(text) => {
                    file = toml::from_str(&text)
                        .map_err(|e| Error::config(format!("{}: {}", p.display(), e.message())))?;
                    file_loaded = true;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && !explicit => {}
                Err(e) => {
                    return Err(Error::config(format!(
                        "cannot read config file {}: {e}",
                        p.display()
                    )))
                }
            }
        }
        let mut pk = Picker {
            sources: BTreeMap::new(),
            raw: BTreeMap::new(),
        };

        // roots
        let repos_raw = pk.pick(
            "roots.repos",
            env.non_empty("WT_REPOS_DIR")
                .map(|v| ("WT_REPOS_DIR", Some(v))),
            file.roots.repos.clone().map(Some),
            None,
        );
        let worktrees_raw = pk.pick(
            "roots.worktrees",
            env.non_empty("WT_ROOT").map(|v| ("WT_ROOT", Some(v))),
            file.roots.worktrees.clone().map(Some),
            None,
        );
        let extra_raw = pk.pick(
            "roots.extra",
            env.non_empty("WT_EXTRA_ROOTS").map(|v| {
                (
                    "WT_EXTRA_ROOTS",
                    v.split(':')
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect::<Vec<_>>(),
                )
            }),
            file.roots.extra.clone(),
            Vec::new(),
        );
        let state_default = env
            .non_empty("XDG_STATE_HOME")
            .map(|x| format!("{x}/wt"))
            .or_else(|| home_ref.map(|h| h.join(".local/state/wt").to_string_lossy().into_owned()));
        let state_raw = pk.pick(
            "roots.state",
            env.non_empty("WT_STATE").map(|v| ("WT_STATE", Some(v))),
            file.roots.state.clone().map(Some),
            state_default,
        );

        let repos = repos_raw
            .as_deref()
            .map(|r| root_path("roots.repos", r, home_ref, 2))
            .transpose()?;
        let worktrees = worktrees_raw
            .as_deref()
            .map(|r| root_path("roots.worktrees", r, home_ref, 2))
            .transpose()?;
        let mut extra = Vec::new();
        for e in &extra_raw {
            extra.push(root_path("roots.extra", e, home_ref, 1)?);
        }
        let state = state_raw
            .as_deref()
            .map(|r| root_path("roots.state", r, home_ref, 2))
            .transpose()?;
        let fold_case = repos
            .as_deref()
            .map(paths::case_insensitive)
            .unwrap_or(false);

        if let (Some(r), Some(w)) = (&repos, &worktrees) {
            if paths::same(r, w, fold_case) {
                return Err(Error::config(
                    "roots.worktrees must not be the same folder as roots.repos",
                ));
            }
            if paths::under(r, w, fold_case) {
                return Err(Error::config(
                    "roots.repos must not be inside roots.worktrees",
                ));
            }
            if paths::under(w, r, fold_case) {
                let mut cur = w.clone();
                while !paths::same(&cur, r, fold_case) {
                    if cur.join(".git").symlink_metadata().is_ok() {
                        return Err(Error::config(format!(
                            "roots.worktrees is inside a git checkout ({}); it must not be inside a parent",
                            cur.display()
                        )));
                    }
                    if !cur.pop() {
                        break;
                    }
                }
            }
        }

        // repos
        let max_depth = pk.pick("repos.max_depth", None, file.repos.max_depth, 1);
        if !(1..=8).contains(&max_depth) {
            return Err(Error::config("repos.max_depth must be between 1 and 8"));
        }
        let exclude = pk.pick(
            "repos.exclude",
            None,
            file.repos.exclude.clone(),
            Vec::new(),
        );

        // default branch
        let order_raw = pk.pick(
            "default_branch.order",
            None,
            file.default_branch.order.clone(),
            strings(&["remote-head", "local:main", "local:master"]),
        );
        let mut default_order = Vec::new();
        for o in &order_raw {
            if o == "remote-head" {
                default_order.push(OrderItem::RemoteHead);
            } else if let Some(name) = o.strip_prefix("local:").filter(|n| !n.is_empty()) {
                default_order.push(OrderItem::Local(name.to_string()));
            } else {
                return Err(Error::config(format!(
                    "default_branch.order: {o:?} is not \"remote-head\" or \"local:<branch>\""
                )));
            }
        }
        let remote = pk.pick(
            "default_branch.remote",
            env.non_empty("WT_REMOTE").map(|v| ("WT_REMOTE", v)),
            file.default_branch.remote.clone(),
            "origin".to_string(),
        );
        let fallback = pk.pick(
            "default_branch.fallback",
            None,
            file.default_branch.fallback.clone(),
            "main".to_string(),
        );
        for (key, v) in [
            ("default_branch.remote", &remote),
            ("default_branch.fallback", &fallback),
        ] {
            if v.is_empty() || v.starts_with('-') || v.contains(char::is_whitespace) {
                return Err(Error::config(format!("{key} = {v:?} is not a usable name")));
            }
        }

        // branch
        let strip_prefixes = pk.pick(
            "branch.strip_prefixes",
            env.non_empty("WT_STRIP_PREFIX").map(|v| {
                (
                    "WT_STRIP_PREFIX",
                    v.split(',')
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect::<Vec<_>>(),
                )
            }),
            file.branch.strip_prefixes.clone(),
            Vec::new(),
        );
        let new_patterns_raw = pk.pick(
            "branch.new_patterns",
            None,
            file.branch.new_patterns.clone(),
            Vec::new(),
        );
        let new_patterns = compile("branch.new_patterns", &new_patterns_raw)?;
        let protected = pk.pick(
            "branch.protected",
            None,
            file.branch.protected.clone(),
            Vec::new(),
        );
        let passthrough_raw = pk.pick(
            "branch.hook_passthrough",
            None,
            file.branch.hook_passthrough.clone(),
            Vec::new(),
        );
        let hook_passthrough = compile("branch.hook_passthrough", &passthrough_raw)?;
        let hook_prefix = pk.pick(
            "branch.hook_prefix",
            None,
            file.branch.hook_prefix.clone(),
            "worktree-".to_string(),
        );

        // new
        let fetch = pk.pick("new.fetch", None, file.new.fetch, true);
        let fetch_timeout_seconds = pk.pick(
            "new.fetch_timeout_seconds",
            None,
            file.new.fetch_timeout_seconds,
            60,
        );
        let copy_worktreeinclude = pk.pick(
            "new.copy_worktreeinclude",
            None,
            file.new.copy_worktreeinclude,
            false,
        );

        // clean
        let recent_env = match env.non_empty("WT_RECENT_HOURS") {
            Some(v) => Some((
                "WT_RECENT_HOURS",
                v.trim().parse::<f64>().map_err(|_| {
                    Error::config(format!("WT_RECENT_HOURS = {v:?} is not a number"))
                })?,
            )),
            None => None,
        };
        let recent_hours = pk.pick(
            "clean.recent_hours",
            recent_env,
            file.clean.recent_hours,
            24.0,
        );
        if !recent_hours.is_finite() || recent_hours < 0.0 {
            return Err(Error::config(
                "clean.recent_hours must be zero or a positive number",
            ));
        }
        let regenerable_names = pk.pick(
            "clean.regenerable_names",
            None,
            file.clean.regenerable_names.clone(),
            strings(DEFAULT_REGEN_NAMES),
        );
        let regenerable_suffixes = pk.pick(
            "clean.regenerable_suffixes",
            None,
            file.clean.regenerable_suffixes.clone(),
            strings(DEFAULT_REGEN_SUFFIXES),
        );
        let move_strays = pk.pick("clean.move_strays", None, file.clean.move_strays, true);
        let tidy_empty_dirs = pk.pick(
            "clean.tidy_empty_dirs",
            None,
            file.clean.tidy_empty_dirs.clone(),
            strings(&["{repos}/.worktrees", "{repo}/.claude/worktrees"]),
        );
        let stale_lock_raw = pk.pick(
            "clean.stale_lock_patterns",
            None,
            file.clean.stale_lock_patterns.clone(),
            strings(DEFAULT_STALE_LOCK_PATTERNS),
        );
        let stale_lock_patterns = compile_whole("clean.stale_lock_patterns", &stale_lock_raw)?;
        if let Some(i) = stale_lock_patterns
            .iter()
            .position(|re| re.captures_len() < 2)
        {
            return Err(Error::config(format!(
                "clean.stale_lock_patterns: {:?} has no group for the process id, for example \"agent .* \\(pid (\\d+)\\)\"",
                stale_lock_raw[i]
            )));
        }

        // rm
        let soft_raw = pk.pick(
            "rm.soft_signals",
            None,
            file.rm.soft_signals.clone(),
            "warn".to_string(),
        );
        let rm_soft_signals = match soft_raw.as_str() {
            "warn" => SoftSignals::Warn,
            "block" => SoftSignals::Block,
            other => {
                return Err(Error::config(format!(
                    "rm.soft_signals = {other:?} is not \"warn\" or \"block\""
                )))
            }
        };

        // in_use
        let config_files_raw = pk.pick(
            "in_use.config_files",
            None,
            file.in_use.config_files.clone(),
            strings(DEFAULT_CONFIG_FILES),
        );
        let json_refs = match &file.in_use.json_refs {
            Some(list) => list
                .iter()
                .map(|j| JsonRef {
                    file: expand_str(&j.file, home_ref),
                    keys: j.keys.clone(),
                })
                .collect(),
            None => vec![JsonRef {
                file: expand_str("~/.claude.json", home_ref),
                keys: strings(&["mcpServers", "projects.*.mcpServers"]),
            }],
        };
        let pane_snapshot = pk.pick(
            "in_use.pane_snapshot",
            None,
            file.in_use.pane_snapshot.clone(),
            Vec::new(),
        );
        let pane_self_env = pk.pick(
            "in_use.pane_self_env",
            None,
            file.in_use.pane_self_env.clone(),
            String::new(),
        );
        let in_use = InUse {
            pane_self: Some(pane_self_env.as_str())
                .filter(|n| !n.is_empty())
                .and_then(|n| env.non_empty(n)),
            pane_snapshot,
            cwd: pk.pick("in_use.cwd", None, file.in_use.cwd, true),
            processes: pk.pick("in_use.processes", None, file.in_use.processes, true),
            open_files: pk.pick("in_use.open_files", None, file.in_use.open_files, false),
            crontab: pk.pick("in_use.crontab", None, file.in_use.crontab, true),
            config_files: config_files_raw
                .iter()
                .map(|s| expand_str(s, home_ref))
                .collect(),
            json_refs,
        };

        // harness tables: a table in the file overrides the built-in keys it names.
        let mut harness = builtin_harnesses(home_ref);
        for (name, f) in &file.harness {
            let h = harness.entry(name.clone()).or_default();
            if let Some(v) = f.enabled {
                h.enabled = v;
            } else if !builtin_harnesses(None).contains_key(name) {
                h.enabled = true;
            }
            if let Some(v) = &f.state_dir {
                h.state_dir = Some(paths::expand_tilde(v, home_ref));
            }
            if let Some(v) = &f.live_sessions {
                h.live_sessions = Some(v.clone());
            }
            if let Some(v) = &f.transcripts {
                h.transcripts = Some(v.clone());
            }
            if let Some(v) = &f.own_line {
                h.own_line = Some(v.clone());
            }
            if let Some(v) = f.resume_links {
                h.resume_links = v;
            }
            if let Some(v) = &f.process_names {
                h.process_names = v.clone();
            }
            if let Some(d) = &h.state_dir {
                if !d.is_absolute() {
                    return Err(Error::config(format!(
                        "harness.{name}.state_dir must be an absolute path"
                    )));
                }
            }
        }

        // pr
        let lookup_raw = pk.pick(
            "pr.lookup",
            env.non_empty("WT_PR_LOOKUP").map(|v| ("WT_PR_LOOKUP", v)),
            file.pr.lookup.clone(),
            "gh".to_string(),
        );
        let lookup = match lookup_raw.as_str() {
            "gh" => true,
            "off" => false,
            other => {
                return Err(Error::config(format!(
                    "pr.lookup = {other:?} is not \"gh\" or \"off\""
                )))
            }
        };
        let pr = Pr {
            lookup,
            hosts: pk.pick(
                "pr.hosts",
                None,
                file.pr.hosts.clone(),
                strings(&["github.com"]),
            ),
            author: pk.pick("pr.author", None, file.pr.author.clone(), "@me".to_string()),
            limit: pk.pick("pr.limit", None, file.pr.limit, 600),
            ttl_seconds: pk.pick("pr.ttl_seconds", None, file.pr.ttl_seconds, 600),
            timeout_seconds: pk.pick("pr.timeout_seconds", None, file.pr.timeout_seconds, 30),
        };

        // guard
        let guard_enabled = pk.pick(
            "guard.enabled",
            env.get("WT_GUARD").map(|v| ("WT_GUARD", truthy(&v))),
            file.guard.enabled,
            true,
        );
        let scope_raw = pk.pick(
            "guard.scope",
            None,
            file.guard.scope.clone(),
            "managed".to_string(),
        );
        let scope = match scope_raw.as_str() {
            "managed" => Scope::Managed,
            "everywhere" => Scope::Everywhere,
            other => {
                return Err(Error::config(format!(
                    "guard.scope = {other:?} is not \"managed\" or \"everywhere\""
                )))
            }
        };
        let deadline_env = match env.non_empty("WT_GUARD_DEADLINE_MS") {
            Some(v) => Some((
                "WT_GUARD_DEADLINE_MS",
                v.trim().parse::<u64>().map_err(|_| {
                    Error::config(format!(
                        "WT_GUARD_DEADLINE_MS = {v:?} is not a whole number"
                    ))
                })?,
            )),
            None => None,
        };
        let guard = Guard {
            enabled: guard_enabled,
            scope,
            block_worktree_add: pk.pick(
                "guard.block_worktree_add",
                None,
                file.guard.block_worktree_add,
                true,
            ),
            block_worktree_move: pk.pick(
                "guard.block_worktree_move",
                None,
                file.guard.block_worktree_move,
                true,
            ),
            block_parent_switch: pk.pick(
                "guard.block_parent_switch",
                None,
                file.guard.block_parent_switch,
                true,
            ),
            block_gh_pr_checkout: pk.pick(
                "guard.block_gh_pr_checkout",
                None,
                file.guard.block_gh_pr_checkout,
                true,
            ),
            shell_tools: pk.pick(
                "guard.shell_tools",
                None,
                file.guard.shell_tools.clone(),
                strings(DEFAULT_SHELL_TOOLS),
            ),
            deadline_ms: pk.pick(
                "guard.deadline_ms",
                deadline_env,
                file.guard.deadline_ms,
                50,
            ),
            msg_worktree_add: file.guard.messages.worktree_add.clone(),
            msg_parent_switch: file.guard.messages.parent_switch.clone(),
        };
        if guard.deadline_ms == 0 {
            return Err(Error::config("guard.deadline_ms must be at least 1"));
        }

        // doctor: optional checks, all off by default
        let toml_dirs_raw = pk.pick(
            "doctor.toml_dirs_under_worktrees",
            None,
            file.doctor.toml_dirs_under_worktrees.clone(),
            Vec::new(),
        );
        let mut toml_dirs = Vec::new();
        for item in &toml_dirs_raw {
            match item.rsplit_once(':') {
                Some((f, key)) if !f.is_empty() && !key.is_empty() => {
                    toml_dirs.push((paths::expand_tilde(f, home_ref), key.to_string()))
                }
                _ => {
                    return Err(Error::config(format!(
                        "doctor.toml_dirs_under_worktrees: {item:?} is not \"<file>:<dotted.key>\""
                    )))
                }
            }
        }
        let doctor = Doctor {
            toml_dirs,
            symlinks: pk
                .pick(
                    "doctor.symlinks_into_worktrees",
                    None,
                    file.doctor.symlinks_into_worktrees.clone(),
                    Vec::new(),
                )
                .iter()
                .map(|s| paths::expand_tilde(s, home_ref))
                .collect(),
            instruction_files: pk
                .pick(
                    "doctor.instruction_files",
                    None,
                    file.doctor.instruction_files.clone(),
                    Vec::new(),
                )
                .iter()
                .map(|s| paths::expand_tilde(s, home_ref))
                .collect(),
            instruction_marker: pk.pick(
                "doctor.instruction_marker",
                None,
                file.doctor.instruction_marker.clone(),
                "# Worktrees".to_string(),
            ),
        };

        // per-repo overrides
        let mut repo = BTreeMap::new();
        for (name, f) in &file.repo {
            let dirs = f.extra_worktree_dirs.clone().unwrap_or_default();
            for d in &dirs {
                let p = Path::new(d);
                if d.is_empty()
                    || p.is_absolute()
                    || p.components().any(|c| matches!(c, Component::ParentDir))
                {
                    return Err(Error::config(format!(
                        "repo.{name}.extra_worktree_dirs: {d:?} must be a path inside the repo, without \"..\""
                    )));
                }
            }
            if let Some(b) = &f.default_branch {
                if b.is_empty() || b.starts_with('-') {
                    return Err(Error::config(format!(
                        "repo.{name}.default_branch = {b:?} is not a branch name"
                    )));
                }
            }
            repo.insert(
                name.clone(),
                RepoOverride {
                    default_branch: f.default_branch.clone(),
                    extra_worktree_dirs: dirs,
                    guard: f.guard.unwrap_or(true),
                },
            );
        }

        let offline = pk.pick(
            "offline",
            env.get("WT_OFFLINE").map(|v| ("WT_OFFLINE", truthy(&v))),
            None,
            false,
        );
        let actor = pk.pick(
            "actor",
            env.non_empty("WT_ACTOR").map(|v| ("WT_ACTOR", v)),
            None,
            "cli".to_string(),
        );

        let cfg = Config {
            file: path.map(|(p, _)| p),
            file_loaded,
            home,
            repos,
            worktrees,
            extra,
            state,
            fold_case,
            max_depth,
            exclude,
            default_order,
            remote,
            fallback,
            strip_prefixes,
            new_patterns,
            protected,
            hook_passthrough,
            hook_prefix,
            fetch,
            fetch_timeout_seconds,
            copy_worktreeinclude,
            recent_hours,
            regenerable_names,
            regenerable_suffixes,
            move_strays,
            tidy_empty_dirs,
            stale_lock_patterns,
            rm_soft_signals,
            in_use,
            harness,
            pr,
            guard,
            doctor,
            repo,
            offline,
            actor,
            sources: pk.sources,
            raw: pk.raw,
        };
        cfg.check_sandbox(env)?;
        Ok(cfg)
    }

    /// The test interlock: with `WT_SANDBOX` set, every configured path must be
    /// under that folder.
    fn check_sandbox(&self, env: &Env) -> Result<()> {
        let Some(sb) = env.non_empty("WT_SANDBOX") else {
            return Ok(());
        };
        let sb = paths::canon(Path::new(&sb));
        // (what, path); a missing path is itself a violation.
        let mut items: Vec<(String, Option<PathBuf>)> = vec![
            ("HOME".to_string(), self.home.clone()),
            ("roots.state".to_string(), self.state.clone()),
        ];
        if let Some(f) = &self.file {
            items.push(("the config file".to_string(), Some(f.clone())));
        }
        if let Some(p) = &self.repos {
            items.push(("roots.repos".to_string(), Some(p.clone())));
        }
        if let Some(p) = &self.worktrees {
            items.push(("roots.worktrees".to_string(), Some(p.clone())));
        }
        for p in &self.extra {
            items.push(("roots.extra".to_string(), Some(p.clone())));
        }
        for (name, h) in &self.harness {
            if let Some(d) = &h.state_dir {
                items.push((format!("harness.{name}.state_dir"), Some(d.clone())));
            }
        }
        for pat in &self.in_use.config_files {
            items.push(("in_use.config_files".to_string(), Some(glob_prefix(pat))));
        }
        for j in &self.in_use.json_refs {
            items.push(("in_use.json_refs".to_string(), Some(PathBuf::from(&j.file))));
        }
        for (f, _) in &self.doctor.toml_dirs {
            items.push((
                "doctor.toml_dirs_under_worktrees".to_string(),
                Some(f.clone()),
            ));
        }
        for f in &self.doctor.symlinks {
            // The link itself, not what it points at.
            let parent = f.parent().map(Path::to_path_buf).unwrap_or_default();
            items.push(("doctor.symlinks_into_worktrees".to_string(), Some(parent)));
        }
        for f in &self.doctor.instruction_files {
            items.push(("doctor.instruction_files".to_string(), Some(f.clone())));
        }
        let bad: Vec<String> = items
            .into_iter()
            .filter_map(|(what, path)| match path {
                None => Some(format!("{what} (not set)")),
                Some(p) if !paths::under(&paths::canon(&p), &sb, false) => {
                    Some(format!("{what} ({})", p.display()))
                }
                Some(_) => None,
            })
            .collect();
        if bad.is_empty() {
            Ok(())
        } else {
            Err(Error::config(format!(
                "WT_SANDBOX is {} but these paths are outside it: {}",
                sb.display(),
                bad.join(", ")
            )))
        }
    }

    /// Both roots, or the "config missing" error with the `wt config init` hint.
    pub fn roots(&self) -> Result<(&Path, &Path)> {
        match (&self.repos, &self.worktrees) {
            (Some(r), Some(w)) => Ok((r, w)),
            _ => Err(Error::config("roots.repos and roots.worktrees are not set")
                .hint("run `wt config init`, then set both roots in the file (or WT_REPOS_DIR and WT_ROOT)")),
        }
    }

    pub fn state_dir(&self) -> Result<&Path> {
        self.state.as_deref().ok_or_else(|| {
            Error::config("the state folder is not set (roots.state, WT_STATE or HOME)")
        })
    }

    /// Extra worktree folders of one repo as absolute paths under `repo_top`.
    pub fn extra_dirs_of(&self, repo_name: &str, repo_top: &Path) -> Vec<PathBuf> {
        self.repo
            .get(repo_name)
            .map(|r| {
                r.extra_worktree_dirs
                    .iter()
                    .map(|d| paths::canon(&repo_top.join(d)))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A branch that belongs in a parent: the default branch plus `branch.protected`.
    pub fn is_protected(&self, branch: &str, default_branch: &str) -> bool {
        branch == default_branch || self.protected.iter().any(|g| crate::glob::wild(g, branch))
    }

    /// A parent checkout: under the repos root within `repos.max_depth`, not under the
    /// worktrees root, folder name not excluded. `top` must be canonical.
    pub fn is_parent_path(&self, top: &Path) -> bool {
        let (Some(repos), Some(worktrees)) = (&self.repos, &self.worktrees) else {
            return false;
        };
        let Some(depth) = paths::depth_below(top, repos, self.fold_case) else {
            return false;
        };
        if depth == 0 || depth > self.max_depth || paths::under(top, worktrees, self.fold_case) {
            return false;
        }
        match top.file_name() {
            Some(n) => !self
                .exclude
                .iter()
                .any(|e| e.as_str() == n.to_string_lossy()),
            None => false,
        }
    }

    /// Every shown value with its source, for `wt config show`.
    pub fn entries(&self) -> Vec<(String, Value, String)> {
        let mut out: Vec<(String, Value, String)> = self
            .raw
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.clone(),
                    self.sources.get(k).cloned().unwrap_or_default(),
                )
            })
            .collect();
        let file_or_default = |present: bool| if present { "file" } else { "default" }.to_string();
        for (name, h) in &self.harness {
            out.push((
                format!("harness.{name}"),
                json!({
                    "enabled": h.enabled,
                    "state_dir": h.state_dir,
                    "live_sessions": h.live_sessions,
                    "transcripts": h.transcripts,
                    "own_line": h.own_line,
                    "resume_links": h.resume_links,
                    "process_names": h.process_names,
                }),
                "default+file".to_string(),
            ));
        }
        for (name, r) in &self.repo {
            out.push((
                format!("repo.{name}"),
                json!({
                    "default_branch": r.default_branch,
                    "extra_worktree_dirs": r.extra_worktree_dirs,
                    "guard": r.guard,
                }),
                "file".to_string(),
            ));
        }
        out.push((
            "in_use.json_refs".to_string(),
            Value::Array(
                self.in_use
                    .json_refs
                    .iter()
                    .map(|j| json!({"file": j.file, "keys": j.keys}))
                    .collect(),
            ),
            "default+file".to_string(),
        ));
        out.push((
            "guard.messages.worktree_add".to_string(),
            json!(self.guard.msg_worktree_add),
            file_or_default(self.guard.msg_worktree_add.is_some()),
        ));
        out.push((
            "guard.messages.parent_switch".to_string(),
            json!(self.guard.msg_parent_switch),
            file_or_default(self.guard.msg_parent_switch.is_some()),
        ));
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
}

/// The part of a glob pattern before its first wildcard component.
fn glob_prefix(pattern: &str) -> PathBuf {
    let mut out = PathBuf::from("/");
    for seg in pattern.split('/').filter(|s| !s.is_empty()) {
        if seg.contains('*') || seg.contains('?') {
            break;
        }
        out.push(seg);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Code;

    struct World {
        _tmp: tempfile::TempDir,
        root: PathBuf,
    }

    fn world() -> World {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["home", "repos", "repos/worktrees", "state"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        World { _tmp: tmp, root }
    }

    impl World {
        fn env(&self, config: Option<&str>, extra: &[(&str, &str)]) -> Env {
            let home = self.root.join("home");
            let cfg_path = self.root.join("config.toml");
            let mut m: BTreeMap<String, String> = BTreeMap::new();
            m.insert("HOME".into(), home.display().to_string());
            m.insert("WT_SANDBOX".into(), self.root.display().to_string());
            match config {
                Some(text) => {
                    let text = text.replace("{root}", &self.root.display().to_string());
                    std::fs::write(&cfg_path, text).unwrap();
                    m.insert("WT_CONFIG".into(), cfg_path.display().to_string());
                }
                None => {
                    m.insert("WT_CONFIG".into(), String::new());
                }
            }
            m.insert(
                "WT_STATE".into(),
                self.root.join("state").display().to_string(),
            );
            for (k, v) in extra {
                m.insert(
                    k.to_string(),
                    v.replace("{root}", &self.root.display().to_string()),
                );
            }
            Env::Map(m)
        }
    }

    const BASIC: &str =
        "[roots]\nrepos = \"{root}/repos\"\nworktrees = \"{root}/repos/worktrees\"\n";

    #[test]
    fn loads_a_minimal_file_with_defaults() {
        let w = world();
        let cfg = Config::load(&w.env(Some(BASIC), &[])).unwrap();
        assert_eq!(cfg.repos.as_deref(), Some(w.root.join("repos").as_path()));
        assert_eq!(
            cfg.worktrees.as_deref(),
            Some(w.root.join("repos/worktrees").as_path())
        );
        assert_eq!(cfg.max_depth, 1);
        assert_eq!(cfg.remote, "origin");
        assert_eq!(cfg.fallback, "main");
        assert_eq!(cfg.recent_hours, 24.0);
        assert!(cfg.guard.enabled);
        assert_eq!(cfg.guard.scope, Scope::Managed);
        assert_eq!(cfg.guard.deadline_ms, 50);
        assert!(cfg.pr.lookup);
        assert!(
            cfg.strip_prefixes.is_empty(),
            "no personal prefix is built in"
        );
        assert_eq!(cfg.sources["roots.repos"], "file");
        assert_eq!(cfg.sources["default_branch.remote"], "default");
        assert!(cfg.harness.contains_key("claude") && cfg.harness.contains_key("codex"));
    }

    #[test]
    fn no_file_and_no_variables_means_no_roots() {
        let w = world();
        let cfg = Config::load(&w.env(None, &[])).unwrap();
        assert!(cfg.repos.is_none() && cfg.worktrees.is_none());
        let err = cfg.roots().unwrap_err();
        assert_eq!(err.code, Code::Config);
        assert!(err.hint.unwrap().contains("wt config init"));
    }

    #[test]
    fn variables_override_the_file() {
        let w = world();
        std::fs::create_dir_all(w.root.join("other/wt")).unwrap();
        let env = w.env(
            Some(BASIC),
            &[
                ("WT_REPOS_DIR", "{root}/other"),
                ("WT_ROOT", "{root}/other/wt"),
                ("WT_STRIP_PREFIX", "user/,team/"),
                ("WT_RECENT_HOURS", "2.5"),
                ("WT_REMOTE", "upstream"),
                ("WT_PR_LOOKUP", "off"),
                ("WT_OFFLINE", "1"),
                ("WT_GUARD", "off"),
                ("WT_GUARD_DEADLINE_MS", "80"),
                ("WT_ACTOR", "daemon"),
                ("WT_EXTRA_ROOTS", "{root}/x:{root}/y"),
            ],
        );
        let cfg = Config::load(&env).unwrap();
        assert_eq!(cfg.repos.as_deref(), Some(w.root.join("other").as_path()));
        assert_eq!(
            cfg.worktrees.as_deref(),
            Some(w.root.join("other/wt").as_path())
        );
        assert_eq!(cfg.strip_prefixes, vec!["user/", "team/"]);
        assert_eq!(cfg.recent_hours, 2.5);
        assert_eq!(cfg.remote, "upstream");
        assert!(!cfg.pr.lookup);
        assert!(cfg.offline);
        assert!(!cfg.guard.enabled);
        assert_eq!(cfg.guard.deadline_ms, 80);
        assert_eq!(cfg.actor, "daemon");
        assert_eq!(cfg.extra.len(), 2);
        assert_eq!(cfg.sources["roots.repos"], "env:WT_REPOS_DIR");
        assert_eq!(cfg.sources["clean.recent_hours"], "env:WT_RECENT_HOURS");
    }

    fn err_of(w: &World, text: &str, extra: &[(&str, &str)]) -> String {
        let e = Config::load(&w.env(Some(text), extra)).unwrap_err();
        assert_eq!(e.code, Code::Config, "{e}");
        e.message
    }

    #[test]
    fn unknown_keys_are_errors() {
        let w = world();
        let m = err_of(&w, &format!("{BASIC}[guard]\nenabeld = false\n"), &[]);
        assert!(m.contains("enabeld"), "{m}");
        let m = err_of(&w, &format!("{BASIC}[gaurd]\nenabled = false\n"), &[]);
        assert!(m.contains("gaurd"), "{m}");
        let m = err_of(&w, &format!("{BASIC}[repo.x]\ngard = false\n"), &[]);
        assert!(m.contains("gard"), "{m}");
    }

    #[test]
    fn roots_are_validated() {
        let w = world();
        assert!(err_of(
            &w,
            "[roots]\nrepos = \"relative/path\"\nworktrees = \"{root}/repos/worktrees\"\n",
            &[]
        )
        .contains("absolute"));
        assert!(err_of(
            &w,
            "[roots]\nrepos = \"/\"\nworktrees = \"{root}/repos/worktrees\"\n",
            &[]
        )
        .contains("root"));
        assert!(err_of(
            &w,
            "[roots]\nrepos = \"/onlyone\"\nworktrees = \"{root}/repos/worktrees\"\n",
            &[]
        )
        .contains("too close"));
        assert!(err_of(
            &w,
            "[roots]\nrepos = \"~\"\nworktrees = \"{root}/repos/worktrees\"\n",
            &[]
        )
        .contains("home folder"));
        assert!(err_of(
            &w,
            "[roots]\nrepos = \"{root}/repos\"\nworktrees = \"{root}/repos\"\n",
            &[]
        )
        .contains("same folder"));
        assert!(err_of(&w, "[roots]\nrepos = \"{root}/repos/worktrees/inner\"\nworktrees = \"{root}/repos/worktrees\"\n", &[])
            .contains("inside roots.worktrees"));
    }

    #[test]
    fn worktrees_root_inside_a_parent_is_refused() {
        let w = world();
        std::fs::create_dir_all(w.root.join("repos/app/.git")).unwrap();
        let m = err_of(
            &w,
            "[roots]\nrepos = \"{root}/repos\"\nworktrees = \"{root}/repos/app/wt\"\n",
            &[],
        );
        assert!(m.contains("inside a git checkout"), "{m}");
    }

    #[test]
    fn bad_values_are_errors() {
        let w = world();
        assert!(err_of(
            &w,
            &format!("{BASIC}[branch]\nnew_patterns = [\"(\"]\n"),
            &[]
        )
        .contains("bad pattern"));
        assert!(
            err_of(&w, &format!("{BASIC}[guard]\nscope = \"all\"\n"), &[]).contains("guard.scope")
        );
        assert!(err_of(&w, &format!("{BASIC}[pr]\nlookup = \"hub\"\n"), &[]).contains("pr.lookup"));
        assert!(
            err_of(&w, &format!("{BASIC}[rm]\nsoft_signals = \"maybe\"\n"), &[])
                .contains("rm.soft_signals")
        );
        assert!(err_of(
            &w,
            &format!("{BASIC}[default_branch]\norder = [\"guess\"]\n"),
            &[]
        )
        .contains("default_branch.order"));
        assert!(err_of(
            &w,
            &format!("{BASIC}[repo.x]\nextra_worktree_dirs = [\"../out\"]\n"),
            &[]
        )
        .contains("inside the repo"));
        assert!(err_of(&w, &format!("{BASIC}[repos]\nmax_depth = 0\n"), &[]).contains("max_depth"));
        assert!(err_of(&w, BASIC, &[("WT_RECENT_HOURS", "soon")]).contains("WT_RECENT_HOURS"));
        assert!(err_of(&w, &format!("{BASIC}this is not toml"), &[]).contains("config.toml"));
        // a stale-lock pattern must compile and must have a group for the process id
        assert!(err_of(
            &w,
            &format!("{BASIC}[clean]\nstale_lock_patterns = [\"(\"]\n"),
            &[]
        )
        .contains("clean.stale_lock_patterns: bad pattern"));
        assert!(err_of(
            &w,
            &format!("{BASIC}[clean]\nstale_lock_patterns = [\"agent .*\"]\n"),
            &[]
        )
        .contains("has no group for the process id"));
    }

    #[test]
    fn stale_lock_patterns_default_to_the_harness_form_and_match_the_whole_reason() {
        let w = world();
        let cfg = Config::load(&w.env(Some(BASIC), &[])).unwrap();
        assert_eq!(cfg.stale_lock_patterns.len(), 1);
        let re = &cfg.stale_lock_patterns[0];
        assert!(re.is_match("claude agent agent-1 (pid 4242)"));
        assert!(!re.is_match("long process 3 of 5, keep"));
        assert!(!re.is_match("agent (pid 4242) and more"));
        assert_eq!(cfg.sources["clean.stale_lock_patterns"], "default");
        let own = format!("{BASIC}[clean]\nstale_lock_patterns = ['job (\\d+)']\n");
        let cfg = Config::load(&w.env(Some(&own), &[])).unwrap();
        assert!(cfg.stale_lock_patterns[0].is_match("job 7"));
        assert!(!cfg.stale_lock_patterns[0].is_match("my job 7"), "anchored");
        assert!(!cfg.stale_lock_patterns[0].is_match("agent (pid 4242)"));
        let none = format!("{BASIC}[clean]\nstale_lock_patterns = []\n");
        assert!(Config::load(&w.env(Some(&none), &[]))
            .unwrap()
            .stale_lock_patterns
            .is_empty());
    }

    #[test]
    fn resume_links_are_off_until_the_config_turns_them_on() {
        let w = world();
        let cfg = Config::load(&w.env(Some(BASIC), &[])).unwrap();
        assert!(
            cfg.harness.values().all(|h| !h.resume_links),
            "no harness folder is written to by default"
        );
        let on = format!("{BASIC}[harness.claude]\nresume_links = true\n");
        let cfg = Config::load(&w.env(Some(&on), &[])).unwrap();
        assert!(cfg.harness["claude"].resume_links);
    }

    #[test]
    fn an_explicit_config_file_that_is_missing_is_an_error() {
        let w = world();
        let mut env = w.env(None, &[]);
        if let Env::Map(m) = &mut env {
            m.insert(
                "WT_CONFIG".into(),
                w.root.join("nope.toml").display().to_string(),
            );
        }
        let e = Config::load(&env).unwrap_err();
        assert_eq!(e.code, Code::Config);
        assert!(e.message.contains("cannot read"));
    }

    #[test]
    fn sandbox_refuses_paths_outside_it() {
        let w = world();
        let outside = tempfile::tempdir().unwrap();
        let o = std::fs::canonicalize(outside.path()).unwrap();
        std::fs::create_dir_all(o.join("repos/worktrees")).unwrap();
        // roots outside the sandbox
        let text = format!(
            "[roots]\nrepos = \"{0}/repos\"\nworktrees = \"{0}/repos/worktrees\"\n",
            o.display()
        );
        let m = err_of(&w, &text, &[]);
        assert!(
            m.contains("WT_SANDBOX") && m.contains("roots.repos") && m.contains("roots.worktrees"),
            "{m}"
        );
        // state outside the sandbox
        let m = err_of(
            &w,
            BASIC,
            &[("WT_STATE", &o.join("state").display().to_string())],
        );
        assert!(m.contains("roots.state"), "{m}");
        // HOME outside the sandbox
        let m = err_of(&w, BASIC, &[("HOME", &o.display().to_string())]);
        assert!(m.contains("HOME"), "{m}");
        // a harness folder outside the sandbox
        let text = format!(
            "{BASIC}[harness.claude]\nstate_dir = \"{}/claude\"\n",
            o.display()
        );
        let m = err_of(&w, &text, &[]);
        assert!(m.contains("harness.claude.state_dir"), "{m}");
    }

    #[test]
    fn harness_tables_merge_over_the_built_in_ones() {
        let w = world();
        let text = format!("{BASIC}[harness.codex]\nenabled = false\n[harness.other]\nstate_dir = \"{{root}}/home/.other\"\ntranscripts = \"s/*.jsonl\"\nprocess_names = [\"other\"]\n");
        let cfg = Config::load(&w.env(Some(&text), &[])).unwrap();
        assert!(!cfg.harness["codex"].enabled);
        assert_eq!(
            cfg.harness["codex"].process_names,
            vec!["codex"],
            "unnamed keys keep the built-in value"
        );
        assert!(cfg.harness["other"].enabled);
        assert_eq!(cfg.harness["other"].process_names, vec!["other"]);
        assert!(cfg.harness["claude"].enabled);
    }

    #[test]
    fn the_pane_source_is_off_by_default_and_plain_data_when_set() {
        let w = world();
        let cfg = Config::load(&w.env(Some(BASIC), &[])).unwrap();
        assert!(
            cfg.in_use.pane_snapshot.is_empty(),
            "no program is built in"
        );
        assert_eq!(cfg.in_use.pane_self, None);
        let text = format!(
            "{BASIC}[in_use]\npane_snapshot = [\"some-multiplexer\", \"api\", \"snapshot\"]\npane_self_env = \"SOME_PANE_ID\"\n"
        );
        let cfg = Config::load(&w.env(Some(&text), &[])).unwrap();
        assert_eq!(
            cfg.in_use.pane_snapshot,
            vec!["some-multiplexer", "api", "snapshot"]
        );
        assert_eq!(cfg.in_use.pane_self, None, "the variable is not set");
        let cfg = Config::load(&w.env(Some(&text), &[("SOME_PANE_ID", "w1:p3")])).unwrap();
        assert_eq!(cfg.in_use.pane_self.as_deref(), Some("w1:p3"));
    }

    #[test]
    fn doctor_checks_are_empty_by_default_and_validated() {
        let w = world();
        let cfg = Config::load(&w.env(Some(BASIC), &[])).unwrap();
        assert!(cfg.doctor.toml_dirs.is_empty());
        assert!(cfg.doctor.symlinks.is_empty());
        assert!(cfg.doctor.instruction_files.is_empty());
        assert_eq!(cfg.doctor.instruction_marker, "# Worktrees");
        let text = format!(
            "{BASIC}[doctor]\ntoml_dirs_under_worktrees = [\"{{root}}/home/.config/mux/config.toml:worktrees.directory\"]\ninstruction_files = [\"~/AGENTS.md\"]\n"
        );
        let cfg = Config::load(&w.env(Some(&text), &[])).unwrap();
        assert_eq!(
            cfg.doctor.toml_dirs,
            vec![(
                w.root.join("home/.config/mux/config.toml"),
                "worktrees.directory".to_string()
            )]
        );
        assert_eq!(
            cfg.doctor.instruction_files,
            vec![w.root.join("home/AGENTS.md")]
        );
        // a file without a key is a config error
        let bad = format!("{BASIC}[doctor]\ntoml_dirs_under_worktrees = [\"no-key-here\"]\n");
        let e = Config::load(&w.env(Some(&bad), &[])).unwrap_err();
        assert_eq!(e.code, Code::Config);
        // the test interlock covers the doctor files too
        let outside =
            format!("{BASIC}[doctor]\ninstruction_files = [\"/somewhere/else/AGENTS.md\"]\n");
        let e = Config::load(&w.env(Some(&outside), &[])).unwrap_err();
        assert!(
            e.message.contains("doctor.instruction_files"),
            "{}",
            e.message
        );
    }

    #[test]
    fn the_example_file_loads() {
        let w = world();
        std::fs::create_dir_all(w.root.join("home/src/worktrees")).unwrap();
        let cfg = Config::load(&w.env(Some(EXAMPLE), &[])).unwrap();
        assert_eq!(
            cfg.repos.as_deref(),
            Some(w.root.join("home/src").as_path())
        );
        assert!(cfg.protected.is_empty());
        assert!(cfg.repo.is_empty());
        // The example states the defaults: the same values as a file without those keys.
        let plain = Config::load(&w.env(Some(BASIC), &[])).unwrap();
        let patterns = |c: &Config| -> Vec<String> {
            c.stale_lock_patterns
                .iter()
                .map(|r| r.as_str().to_string())
                .collect()
        };
        assert_eq!(patterns(&cfg), patterns(&plain));
        assert_eq!(patterns(&cfg), [r"^(?:.*\(pid (\d+)\))$"]);
        for (name, h) in &cfg.harness {
            assert_eq!(
                h.resume_links, plain.harness[name].resume_links,
                "harness.{name}.resume_links"
            );
            assert!(!h.resume_links);
        }
    }

    #[test]
    fn parent_path_rule() {
        let w = world();
        let text = format!("{BASIC}[repos]\nmax_depth = 2\nexclude = [\"scratch\"]\n");
        let cfg = Config::load(&w.env(Some(&text), &[])).unwrap();
        let r = w.root.join("repos");
        assert!(cfg.is_parent_path(&r.join("app")));
        assert!(cfg.is_parent_path(&r.join("group/app")));
        assert!(!cfg.is_parent_path(&r.join("a/b/c")));
        assert!(!cfg.is_parent_path(&r));
        assert!(!cfg.is_parent_path(&r.join("worktrees/app")));
        assert!(!cfg.is_parent_path(&r.join("scratch")));
        assert!(!cfg.is_parent_path(Path::new("/elsewhere/app")));
    }

    #[test]
    fn protected_branches() {
        let w = world();
        let text = format!("{BASIC}[branch]\nprotected = [\"release/*\", \"develop\"]\n");
        let cfg = Config::load(&w.env(Some(&text), &[])).unwrap();
        assert!(cfg.is_protected("main", "main"));
        assert!(cfg.is_protected("release/1.2", "main"));
        assert!(cfg.is_protected("develop", "main"));
        assert!(!cfg.is_protected("feature/x", "main"));
    }

    #[test]
    fn e3_state_folder_default_follows_xdg() {
        let home = "/vroot/home/user";
        let base = [("HOME", home), ("WT_CONFIG", "")];
        let cfg = Config::load(&Env::from_pairs(&base)).unwrap();
        assert_eq!(
            cfg.state.as_deref(),
            Some(Path::new("/vroot/home/user/.local/state/wt"))
        );
        assert_eq!(cfg.sources["roots.state"], "default");
        let mut with_xdg = base.to_vec();
        with_xdg.push(("XDG_STATE_HOME", "/vroot/xdg/state"));
        let cfg = Config::load(&Env::from_pairs(&with_xdg)).unwrap();
        assert_eq!(cfg.state.as_deref(), Some(Path::new("/vroot/xdg/state/wt")));
        with_xdg.push(("WT_STATE", "/vroot/custom/state"));
        let cfg = Config::load(&Env::from_pairs(&with_xdg)).unwrap();
        assert_eq!(cfg.state.as_deref(), Some(Path::new("/vroot/custom/state")));
        assert_eq!(cfg.sources["roots.state"], "env:WT_STATE");
    }

    #[test]
    fn config_path_lookup_order() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("home/.config/wt")).unwrap();
        std::fs::create_dir_all(root.join("xdg/wt")).unwrap();
        let home = root.join("home").display().to_string();
        let xdg = root.join("xdg").display().to_string();
        // nothing exists: the XDG path is the place to create
        let env = Env::from_pairs(&[("HOME", &home), ("XDG_CONFIG_HOME", &xdg)]);
        assert_eq!(
            config_path(&env),
            Some((root.join("xdg/wt/config.toml"), false))
        );
        // only ~/.config exists
        std::fs::write(root.join("home/.config/wt/config.toml"), "").unwrap();
        assert_eq!(
            config_path(&env),
            Some((root.join("home/.config/wt/config.toml"), false))
        );
        // both exist: XDG wins
        std::fs::write(root.join("xdg/wt/config.toml"), "").unwrap();
        assert_eq!(
            config_path(&env),
            Some((root.join("xdg/wt/config.toml"), false))
        );
        // WT_CONFIG wins over both; empty means no file
        let env = Env::from_pairs(&[("HOME", &home), ("WT_CONFIG", "/somewhere/c.toml")]);
        assert_eq!(
            config_path(&env),
            Some((PathBuf::from("/somewhere/c.toml"), true))
        );
        let env = Env::from_pairs(&[("HOME", &home), ("WT_CONFIG", "")]);
        assert_eq!(config_path(&env), None);
    }
}
