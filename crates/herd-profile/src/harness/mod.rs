//! Harness manifests (harness.md sections 2, 3 and 6): the data that turns a role, a
//! permission mode and herd's identifiers into the argv of herdr's `agent.start`.
//!
//! The built-in manifests are `manifests/{claude,codex,pi,cursor}.toml`, the blocks of harness.md
//! section 6 verbatim (a test compares them). A profile's `harness/<id>.toml` replaces a
//! built-in one with the same id as a whole; `harness/<id>.override.toml` sets only
//! `[probe].tested`, `[probe].newer` and `notes` of a built-in one.

pub mod dialect;

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use herd_protocol::{BlockedKind, PermMode, Role};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::files::{closest, from_toml, path_problem, ProfileError};

/// The `manifest` schema number this build reads.
pub const MANIFEST_SCHEMA: u32 = 0;

const BUILTIN: &[(&str, &str)] = &[
    ("claude", include_str!("../../manifests/claude.toml")),
    ("codex", include_str!("../../manifests/codex.toml")),
    ("pi", include_str!("../../manifests/pi.toml")),
    ("cursor", include_str!("../../manifests/cursor.toml")),
];

/// The text of a built-in manifest, by id.
pub fn builtin_text(id: &str) -> Option<&'static str> {
    BUILTIN.iter().find(|(i, _)| *i == id).map(|(_, t)| *t)
}

/// One harness manifest: every key of harness.md section 2.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Required: the schema version of this file.
    pub manifest: u32,
    /// Required: `[a-z0-9-]+`.
    pub id: String,
    /// A name for people.
    #[serde(default)]
    pub display: String,
    /// Required: a kind herdr knows.
    pub herdr_kind: String,
    /// Roles this harness can fill.
    #[serde(default)]
    pub roles: Vec<Role>,
    /// Known limits.
    #[serde(default)]
    pub notes: Vec<String>,
    /// `[probe]`.
    #[serde(default)]
    pub probe: Probe,
    /// `[launch]`.
    #[serde(default)]
    pub launch: Launch,
    /// `[contract]`.
    #[serde(default)]
    pub contract: ContractCfg,
    /// `[permissions]`.
    #[serde(default)]
    pub permissions: Permissions,
    /// `[role_args]`: other argv per role, after the permission argv.
    #[serde(default)]
    pub role_args: BTreeMap<Role, Vec<String>>,
    /// `[session]`.
    #[serde(default)]
    pub session: SessionCfg,
    /// `[wake]`.
    #[serde(default)]
    pub wake: WakeCfg,
    /// `[hooks]`.
    #[serde(default)]
    pub hooks: Hooks,
    /// `[install]`.
    #[serde(default)]
    pub install: Install,
}

/// `[probe]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Probe {
    /// The program herdr runs for `herdr_kind`, looked up on `PATH`; empty = `herdr_kind`.
    /// The version probe runs it, and the start compares the pane's argv\[0\] with it.
    pub executable: String,
    /// Arguments that print the version.
    pub version_args: Vec<String>,
    /// `=x.y.z`: the version with a capture set; outside it nothing is typed (T2).
    pub tested: String,
    /// How far past `tested` herd may run the harness on `tested`'s checks; None: only
    /// `tested` itself ([`Manifest::checks_for`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newer: Option<Newer>,
    /// How many arguments the program's launcher may put between argv\[0\] and herd's own
    /// arguments in the pane's process (Cursor's script re-executes `node` with its script).
    /// herd's arguments must still be the whole rest of the argv. 0 to 4.
    pub launcher_args: usize,
}

impl Default for Probe {
    fn default() -> Self {
        Probe {
            executable: String::new(),
            version_args: vec!["--version".into()],
            tested: String::new(),
            newer: None,
            launcher_args: 0,
        }
    }
}

/// `[probe].newer`: the later versions herd may type into with the checks of `tested`.
/// Ordered from narrow to wide.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Newer {
    /// A later third number only: with `tested` 2.1.351, 2.1.353 but not 2.2.0.
    Patch,
    /// A later second or third number: with `tested` 2.1.351, 2.2.0 but not 3.0.0.
    Minor,
}

impl Newer {
    /// The value as the manifest writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Newer::Patch => "patch",
            Newer::Minor => "minor",
        }
    }
}

/// `x.y.z` with an optional build suffix after `-` (`2026.09.02-c22c1a3`), as the version
/// probe reads it: the three numbers and the suffix. None for anything else.
fn version_parts(v: &str) -> Option<([u64; 3], Option<&str>)> {
    let (core, suffix) = match v.split_once('-') {
        Some((c, s)) if !s.is_empty() => (c, Some(s)),
        Some(_) => return None,
        None => (v, None),
    };
    let mut parts = core.split('.');
    let mut out = [0u64; 3];
    for slot in &mut out {
        let p = parts.next()?;
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = p.parse().ok()?;
    }
    parts.next().is_none().then_some((out, suffix))
}

/// Whether `running` is a later version than `tested` within `limit`. Both must read as
/// `x.y.z`, both with a build suffix or both without, and only the numbers count: a suffix is
/// a build (Cursor) or a prerelease (`2.1.353-beta`), so the same numbers with another suffix
/// are not later, and a suffix on one side only is never covered. Anything else is not later.
pub fn newer_within(tested: &str, running: &str, limit: Newer) -> bool {
    let (Some((t, ts)), Some((r, rs))) = (version_parts(tested), version_parts(running)) else {
        return false;
    };
    if ts.is_some() != rs.is_some() || r[0] != t[0] {
        return false;
    }
    match limit {
        Newer::Patch => r[1] == t[1] && r[2] > t[2],
        Newer::Minor => (r[1], r[2]) > (t[1], t[2]),
    }
}

/// How the first prompt is delivered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptMode {
    /// `agent.prompt` after the start checks.
    #[default]
    Type,
    /// As an argument.
    Arg,
    /// As a file named in a fixed argument line.
    File,
}

/// Where the session starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CwdMode {
    /// The profile's `worker_cwd`.
    #[default]
    WorkerCwd,
    /// A worktree herd makes first.
    Worktree,
}

/// What confines a harness in a dim or dark lane (profile.md section 5, "Sandbox").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxKind {
    /// The harness's own sandbox, switched on with `sandbox_args` (Claude Code's).
    Own,
    /// Anthropic's sandbox-runtime, `srt`, around the whole harness.
    Srt,
}

/// `[launch]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Launch {
    /// Extra argv for `agent.start`; never permission argv.
    pub args: Vec<String>,
    /// Extra environment for the pane.
    pub env: BTreeMap<String, String>,
    /// Appended when a model is chosen.
    pub model_args: Vec<String>,
    /// Appended for a start in a dim or dark lane, which runs in the harness's own sandbox
    /// (profile.md section 5, "Sandbox"); empty: herd starts the harness inside `srt` there.
    pub sandbox_args: Vec<String>,
    /// `type` | `arg` | `file`.
    pub prompt: PromptMode,
    /// With `arg` and `file`; must begin with `--`.
    pub prompt_args: Vec<String>,
    /// `worker_cwd` | `worktree`.
    pub cwd: CwdMode,
    /// herdr accepts 3001 to 300000.
    pub ready_timeout_ms: u64,
}

impl Default for Launch {
    fn default() -> Self {
        Launch {
            args: Vec::new(),
            env: BTreeMap::new(),
            model_args: Vec::new(),
            sandbox_args: Vec::new(),
            prompt: PromptMode::Type,
            prompt_args: Vec::new(),
            cwd: CwdMode::WorkerCwd,
            ready_timeout_ms: 20_000,
        }
    }
}

/// The contract's primary route.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContractRoute {
    /// A launch flag names the contract file.
    Flag,
    /// The session-start hook prints it.
    Hook,
    /// The first prompt's first line points at `herd contract`.
    #[default]
    FirstPrompt,
}

/// `[contract]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ContractCfg {
    /// `flag` | `hook` | `first_prompt`.
    pub route: ContractRoute,
    /// Used when `route = "flag"`.
    pub flag_args: Vec<String>,
}

/// One complete permission argv per mode; a missing key means "not available".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PermSet {
    /// Mode `ask`.
    pub ask: Option<Vec<String>>,
    /// Mode `reviewed`.
    pub reviewed: Option<Vec<String>>,
    /// Mode `unattended`.
    pub unattended: Option<Vec<String>>,
}

impl PermSet {
    /// The argv of one mode.
    pub fn get(&self, perm: PermMode) -> Option<&[String]> {
        match perm {
            PermMode::Ask => self.ask.as_deref(),
            PermMode::Reviewed => self.reviewed.as_deref(),
            PermMode::Unattended => self.unattended.as_deref(),
        }
    }

    fn all(&self) -> impl Iterator<Item = &Vec<String>> {
        [&self.ask, &self.reviewed, &self.unattended]
            .into_iter()
            .flatten()
    }
}

/// `[permissions]` and the per-role `[permissions.<role>]` tables, each replacing the top
/// level as a whole for its role.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Permissions {
    /// Mode `ask`.
    pub ask: Option<Vec<String>>,
    /// Mode `reviewed`.
    pub reviewed: Option<Vec<String>>,
    /// Mode `unattended`.
    pub unattended: Option<Vec<String>>,
    /// `[permissions.planner]`.
    pub planner: Option<PermSet>,
    /// `[permissions.worker]`.
    pub worker: Option<PermSet>,
    /// `[permissions.reviewer]`.
    pub reviewer: Option<PermSet>,
    /// `[permissions.desk]`.
    pub desk: Option<PermSet>,
    /// `[permissions.routine]`.
    pub routine: Option<PermSet>,
}

impl Permissions {
    fn role_table(&self, role: Role) -> Option<&PermSet> {
        match role {
            Role::Planner => self.planner.as_ref(),
            Role::Worker => self.worker.as_ref(),
            Role::Reviewer => self.reviewer.as_ref(),
            Role::Desk => self.desk.as_ref(),
            Role::Routine => self.routine.as_ref(),
        }
    }
}

/// The first source of the harness session id.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdSource {
    /// herd pre-assigns it with `preassign_args`.
    Preassign,
    /// The harness exports it in `id_env`.
    Env,
    /// The session-start hook reports it.
    Hook,
    /// herdr reports it.
    #[default]
    Herdr,
}

/// The form of a harness session id.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdFormat {
    /// 8-4-4-4-12 hexadecimal.
    #[default]
    Uuid,
    /// `[A-Za-z0-9._-]+`.
    Safe,
}

/// `exit = { prompt = "/exit" }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExitCfg {
    /// The line typed for a clean exit.
    pub prompt: String,
}

/// `[session]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SessionCfg {
    /// `preassign` | `env` | `hook` | `herdr`.
    pub id: IdSource,
    /// The variable the harness exports into shell commands.
    pub id_env: String,
    /// With `id = "preassign"`.
    pub preassign_args: Vec<String>,
    /// `uuid` | `safe`.
    pub id_format: IdFormat,
    /// Arguments that resume a session.
    pub resume_args: Vec<String>,
    /// True: `resume_args` go before every other argument (a subcommand).
    pub resume_first: bool,
    /// True: without a `{harness_session_path}` file herd starts again with `preassign_args`.
    pub resume_needs_file: bool,
    /// A verified clean exit; absent = herd closes the pane through herdr.
    pub exit: Option<ExitCfg>,
    /// How long a clean exit may take.
    pub exit_timeout_ms: u64,
}

impl Default for SessionCfg {
    fn default() -> Self {
        SessionCfg {
            id: IdSource::Herdr,
            id_env: String::new(),
            preassign_args: Vec::new(),
            id_format: IdFormat::Uuid,
            resume_args: Vec::new(),
            resume_first: false,
            resume_needs_file: false,
            exit: None,
            exit_timeout_ms: 10_000,
        }
    }
}

/// Which screen read a pattern runs on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadKind {
    /// herdr's detection read.
    #[default]
    Detection,
    /// The visible screen, plain.
    Visible,
    /// The visible screen with ANSI codes.
    VisibleAnsi,
}

/// `[wake]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct WakeCfg {
    /// The harness's own agent-to-agent tool; only switches the contract fragment.
    pub peer_tool: String,
    /// Names `contracts/fragments/wait/<name>.md`; `""` = none.
    pub wait_loop: String,
    /// The read `composer_empty` runs on.
    pub composer_read: ReadKind,
    /// Must match before typing; empty = nothing is ever typed (T2).
    pub composer_empty: String,
    /// The read `composer_busy` runs on.
    pub busy_read: ReadKind,
    /// Must not match before typing.
    pub composer_busy: String,
    /// After typing: how long until a turn must have started.
    pub start_timeout_ms: u64,
    /// How herd's messages reach a session: typed (`keys`) or through the harness's hooks
    /// (`hook`, harness.md section 5).
    pub deliver: Deliver,
}

/// How herd's messages (nudges, wakes, replies) reach a session (`[wake].deliver`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Deliver {
    /// Typed into the pane after the composer check (T1 to T9).
    #[default]
    Keys,
    /// Through the harness's hooks: herd's waiter wakes a resting session with the message,
    /// and with Claude Code the stop hook also blocks a stop with it. Needs `[hooks] dialect
    /// = "claude_json"` (Claude's `Stop` hooks) or `"pi_extension"` (herd's Pi extension
    /// runs the waiter). Typed, as with `keys`, whenever no hook is there to take it.
    Hook,
}

impl Deliver {
    /// The wire form.
    pub fn as_str(self) -> &'static str {
        match self {
            Deliver::Keys => "keys",
            Deliver::Hook => "hook",
        }
    }
}

impl Default for WakeCfg {
    fn default() -> Self {
        WakeCfg {
            peer_tool: String::new(),
            wait_loop: String::new(),
            composer_read: ReadKind::Detection,
            composer_empty: String::new(),
            busy_read: ReadKind::Detection,
            composer_busy: String::new(),
            start_timeout_ms: 5000,
            deliver: Deliver::Keys,
        }
    }
}

/// A compiled hook adapter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dialect {
    /// Claude Code's JSON hooks.
    ClaudeJson,
    /// herd's Pi extension.
    PiExtension,
    /// No hook.
    #[default]
    None,
}

/// `[hooks.fields]`: names in the native payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HookFields {
    /// The harness session id.
    pub session: String,
    /// The transcript path.
    pub transcript: String,
    /// The start source.
    pub source: String,
    /// The permission mode.
    pub perm: String,
}

impl Default for HookFields {
    fn default() -> Self {
        HookFields {
            session: "session_id".into(),
            transcript: "transcript_path".into(),
            source: "source".into(),
            perm: "permission_mode".into(),
        }
    }
}

/// The herd event a native hook maps to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    /// `session_start`.
    SessionStart,
    /// `blocked`.
    Blocked,
    /// `turn_failed`: a turn ended on an error of the model's service, such as a usage
    /// limit.
    TurnFailed,
}

impl HookEvent {
    /// The wire form.
    pub fn as_str(self) -> &'static str {
        match self {
            HookEvent::SessionStart => "session_start",
            HookEvent::Blocked => "blocked",
            HookEvent::TurnFailed => "turn_failed",
        }
    }
}

/// One `[[hooks.on]]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookOn {
    /// The native event name.
    pub native: String,
    /// Optional native matcher, written by the installer.
    #[serde(default, rename = "match")]
    pub match_: String,
    /// The herd event.
    pub event: HookEvent,
    /// With `event = "blocked"`: `permission` | `question`.
    #[serde(default)]
    pub blocked_kind: Option<BlockedKind>,
}

/// `[hooks]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Hooks {
    /// `claude_json` | `pi_extension` | `none`.
    pub dialect: Dialect,
    /// `[hooks.fields]`.
    pub fields: HookFields,
    /// Native mode → herd mode; any other value stores NULL and raises a notice.
    pub perm_map: BTreeMap<String, PermMode>,
    /// `[[hooks.on]]`.
    pub on: Vec<HookOn>,
}

/// `[install]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Install {
    /// The directory the harness reads skills from.
    pub skills: String,
}

/// `harness/<id>.override.toml`: only `[probe].tested`, `[probe].newer` and `notes`
/// (harness.md section 1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestOverride {
    /// `[probe]` with `tested` and `newer` only.
    #[serde(default)]
    pub probe: Option<OverrideProbe>,
    /// Replaces the notes.
    #[serde(default)]
    pub notes: Option<Vec<String>>,
}

/// `[probe]` of an override file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverrideProbe {
    /// The tested version.
    pub tested: Option<String>,
    /// Later versions herd may run on the tested version's checks.
    pub newer: Option<Newer>,
}

/// Why an argv cannot be built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArgvError {
    /// A value failed its check (`bad_request`).
    BadValue {
        /// The variable or input.
        var: String,
        /// Why.
        why: String,
    },
    /// A template variable has no value.
    MissingVar(String),
    /// The manifest has no permission argv for this mode and role.
    Unavailable {
        /// The mode.
        perm: PermMode,
        /// The role.
        role: Role,
    },
    /// The manifest does not list the role.
    RoleNotListed(Role),
}

impl fmt::Display for ArgvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArgvError::BadValue { var, why } => write!(f, "{{{var}}}: {why}"),
            ArgvError::MissingVar(v) => write!(f, "{{{v}}} has no value"),
            ArgvError::Unavailable { perm, role } => {
                write!(f, "no permission arguments for mode {perm} in role {role}")
            }
            ArgvError::RoleNotListed(r) => write!(f, "the manifest does not list role {r}"),
        }
    }
}

impl std::error::Error for ArgvError {}

/// The values of the template variables of harness.md section 2. Paths must be given
/// canonical (symbolic links resolved: [`canonical`] does that).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Vars {
    /// `{name}`: the herdr agent name.
    pub name: Option<String>,
    /// `{herd_session}`: herd's session id.
    pub herd_session: Option<String>,
    /// `{harness_session}`: the harness's own session id.
    pub harness_session: Option<String>,
    /// `{harness_session_path}`: the harness's session file.
    pub harness_session_path: Option<String>,
    /// `{contract_file}`.
    pub contract_file: Option<String>,
    /// `{prompt_file}`.
    pub prompt_file: Option<String>,
    /// `{prompt}`.
    pub prompt: Option<String>,
    /// `{integration_dir}`.
    pub integration_dir: Option<String>,
    /// `{herd_home}`.
    pub herd_home: Option<String>,
    /// `{socket}`.
    pub socket: Option<String>,
    /// `{spool_dir}`.
    pub spool_dir: Option<String>,
    /// `{git_common_dir}`.
    pub git_common_dir: Option<String>,
    /// `{model}`; also decides whether `model_args` are appended.
    pub model: Option<String>,
    /// `{cwd}`: the canonical start directory.
    pub cwd: Option<String>,
    /// `{sandbox_file}`: the rendered sandbox settings; also decides whether
    /// `sandbox_args` are appended. Set only for a start in a dim or dark lane.
    pub sandbox_file: Option<String>,
}

/// The variable names of harness.md section 2.
pub const VARIABLES: &[&str] = &[
    "name",
    "herd_session",
    "harness_session",
    "harness_session_path",
    "contract_file",
    "prompt_file",
    "prompt",
    "integration_dir",
    "herd_home",
    "socket",
    "spool_dir",
    "git_common_dir",
    "model",
    "cwd",
    "sandbox_file",
];

const PATH_VARIABLES: &[&str] = &[
    "harness_session_path",
    "contract_file",
    "prompt_file",
    "integration_dir",
    "herd_home",
    "socket",
    "spool_dir",
    "git_common_dir",
    "cwd",
    "sandbox_file",
];

impl Vars {
    /// The value of one variable.
    pub fn get(&self, var: &str) -> Option<&str> {
        let v = match var {
            "name" => &self.name,
            "herd_session" => &self.herd_session,
            "harness_session" => &self.harness_session,
            "harness_session_path" => &self.harness_session_path,
            "contract_file" => &self.contract_file,
            "prompt_file" => &self.prompt_file,
            "prompt" => &self.prompt,
            "integration_dir" => &self.integration_dir,
            "herd_home" => &self.herd_home,
            "socket" => &self.socket,
            "spool_dir" => &self.spool_dir,
            "git_common_dir" => &self.git_common_dir,
            "model" => &self.model,
            "cwd" => &self.cwd,
            "sandbox_file" => &self.sandbox_file,
            _ => return None,
        };
        v.as_deref()
    }
}

/// A path resolved for an argv: symbolic links resolved (Codex refuses a writable root
/// through a link) and checked for `"`, `\` and control characters. Reads only `p`.
pub fn canonical(p: &Path) -> Result<String, ArgvError> {
    let c = p.canonicalize().map_err(|e| ArgvError::BadValue {
        var: p.display().to_string(),
        why: format!("cannot resolve: {e}"),
    })?;
    let s = c.to_str().ok_or_else(|| ArgvError::BadValue {
        var: p.display().to_string(),
        why: "not UTF-8".into(),
    })?;
    if let Some(why) = path_problem(s, true) {
        return Err(ArgvError::BadValue {
            var: p.display().to_string(),
            why,
        });
    }
    Ok(s.to_string())
}

fn is_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && parts
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(p, n)| p.len() == n && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// A herdr agent name: `[a-z][a-z0-9_-]{0,31}`.
pub fn is_agent_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

/// One token of a template text: literal text or `{[a-z_]+}`.
pub(crate) enum Token<'a> {
    Lit(&'a str),
    Var(&'a str),
}

/// Splits `text` into literals and variables. Only `{` + `[a-z_]+` + `}` is a variable;
/// every other brace is literal (the TOML tables in Codex's argv).
pub(crate) fn tokens(text: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let b = text.as_bytes();
    let mut lit_start = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'{' {
            let mut j = i + 1;
            while j < b.len() && (b[j].is_ascii_lowercase() || b[j] == b'_') {
                j += 1;
            }
            if j > i + 1 && j < b.len() && b[j] == b'}' {
                if lit_start < i {
                    out.push(Token::Lit(&text[lit_start..i]));
                }
                out.push(Token::Var(&text[i + 1..j]));
                i = j + 1;
                lit_start = i;
                continue;
            }
        }
        i += 1;
    }
    if lit_start < b.len() {
        out.push(Token::Lit(&text[lit_start..]));
    }
    out
}

impl Manifest {
    /// Parses and validates one manifest file (`file` names it in errors).
    pub fn parse(file: &str, text: &str) -> Result<Manifest, Vec<ProfileError>> {
        let m: Manifest = from_toml(file, text)?;
        let errors = m.validate(file);
        if errors.is_empty() {
            Ok(m)
        } else {
            Err(errors)
        }
    }

    /// The checks of harness.md section 2 the types do not make.
    pub fn validate(&self, file: &str) -> Vec<ProfileError> {
        let mut out = Vec::new();
        let err = |k: &str, m: String| ProfileError::new(file, Some(k), m);
        if self.manifest != MANIFEST_SCHEMA {
            out.push(err(
                "manifest",
                format!(
                    "manifest {} is not the schema this herd reads ({MANIFEST_SCHEMA})",
                    self.manifest
                ),
            ));
        }
        if herd_protocol::ids::harness_id(&self.id).is_err() {
            out.push(err("id", format!("{:?} is not [a-z0-9-]+", self.id)));
        }
        let kind_ok = !self.herdr_kind.is_empty()
            && self
                .herdr_kind
                .bytes()
                .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'));
        if !kind_ok {
            out.push(err("herdr_kind", "required: [a-z0-9_-]+".into()));
        }
        if !(3001..=300_000).contains(&self.launch.ready_timeout_ms) {
            out.push(err(
                "launch.ready_timeout_ms",
                "herdr accepts 3001 to 300000".into(),
            ));
        }
        if self.launch.prompt != PromptMode::Type
            && self.launch.prompt_args.first().map(String::as_str) != Some("--")
        {
            out.push(err(
                "launch.prompt_args",
                "with prompt = \"arg\" or \"file\" it must begin with \"--\"".into(),
            ));
        }
        if self.contract.route == ContractRoute::Flag && self.contract.flag_args.is_empty() {
            out.push(err(
                "contract.flag_args",
                "required with route = \"flag\"".into(),
            ));
        }
        if self.session.id == IdSource::Preassign && self.session.preassign_args.is_empty() {
            out.push(err(
                "session.preassign_args",
                "required with id = \"preassign\"".into(),
            ));
        }
        let mut lists: Vec<(String, &Vec<String>)> = vec![
            ("launch.args".into(), &self.launch.args),
            ("launch.model_args".into(), &self.launch.model_args),
            ("launch.sandbox_args".into(), &self.launch.sandbox_args),
            ("launch.prompt_args".into(), &self.launch.prompt_args),
            ("contract.flag_args".into(), &self.contract.flag_args),
            (
                "session.preassign_args".into(),
                &self.session.preassign_args,
            ),
            ("session.resume_args".into(), &self.session.resume_args),
        ];
        let top = [
            &self.permissions.ask,
            &self.permissions.reviewed,
            &self.permissions.unattended,
        ];
        for a in top.into_iter().flatten() {
            lists.push(("permissions".into(), a));
        }
        for role in Role::ALL {
            if let Some(t) = self.permissions.role_table(*role) {
                for a in t.all() {
                    lists.push((format!("permissions.{role}"), a));
                }
            }
        }
        for (role, a) in &self.role_args {
            lists.push((format!("role_args.{role}"), a));
        }
        for (key, list) in lists {
            for el in list {
                for t in tokens(el) {
                    if let Token::Var(v) = t {
                        if !VARIABLES.contains(&v) {
                            let mut e = err(&key, format!("unknown template variable {{{v}}}"));
                            if let Some(s) = closest(v, VARIABLES.iter().copied()) {
                                e = e.suggest(s);
                            }
                            out.push(e);
                        }
                    }
                }
                if el.chars().any(char::is_control) {
                    out.push(err(&key, "an argument holds a control character".into()));
                }
            }
        }
        for (k, v) in &self.launch.env {
            let name_ok = !k.is_empty()
                && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                && !k.as_bytes()[0].is_ascii_digit();
            if !name_ok || v.chars().any(char::is_control) {
                out.push(err(
                    "launch.env",
                    format!("{k:?} is not a variable name or its value holds a control character"),
                ));
            }
            if matches!(k.as_str(), "HERD_SESSION" | "HERD_HOME" | "PATH") {
                out.push(err("launch.env", format!("{k} is set by herd")));
            }
        }
        for (k, pat) in [
            ("wake.composer_empty", &self.wake.composer_empty),
            ("wake.composer_busy", &self.wake.composer_busy),
        ] {
            if !pat.is_empty() {
                if let Err(e) = regex::Regex::new(pat) {
                    out.push(err(k, format!("not a valid pattern: {e}")));
                }
            }
        }
        let name_ok = |s: &str| {
            s.bytes()
                .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
        };
        if !name_ok(&self.wake.wait_loop) {
            out.push(err("wake.wait_loop", "must be [a-z0-9_-]*".into()));
        }
        if self.wake.deliver == Deliver::Hook
            && !matches!(
                self.hooks.dialect,
                Dialect::ClaudeJson | Dialect::PiExtension
            )
        {
            out.push(err(
                "wake.deliver",
                "\"hook\" needs [hooks] dialect = \"claude_json\" or \"pi_extension\": only Claude Code's hooks and herd's Pi extension can carry a message".into(),
            ));
        }
        for (i, h) in self.hooks.on.iter().enumerate() {
            if h.native.is_empty() {
                out.push(err(&format!("hooks.on[{i}].native"), "required".into()));
            }
            match (h.event, h.blocked_kind) {
                (HookEvent::Blocked, None) => out.push(err(
                    &format!("hooks.on[{i}].blocked_kind"),
                    "required with event = \"blocked\"".into(),
                )),
                (HookEvent::SessionStart | HookEvent::TurnFailed, Some(_)) => out.push(err(
                    &format!("hooks.on[{i}].blocked_kind"),
                    "only with event = \"blocked\"".into(),
                )),
                _ => {}
            }
        }
        let exe_ok = self.probe.executable.is_empty()
            || self
                .probe
                .executable
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
                && !self.probe.executable.starts_with(['-', '.']);
        if !exe_ok {
            out.push(err(
                "probe.executable",
                "a program name looked up on PATH: [A-Za-z0-9._-]+, no path".into(),
            ));
        }
        if self.probe.launcher_args > 4 {
            out.push(err("probe.launcher_args", "0 to 4".into()));
        }
        if !self.probe.tested.is_empty() && !self.probe.tested.starts_with('=') {
            out.push(err(
                "probe.tested",
                "only an exact version \"=x.y.z\" is supported".into(),
            ));
        }
        out
    }

    /// The permission argv for (mode, role): `[permissions.<role>]` when the manifest has
    /// it (as a whole: a mode missing there is not available), else `[permissions]`.
    pub fn perm_argv(&self, role: Role, perm: PermMode) -> Option<&[String]> {
        match self.permissions.role_table(role) {
            Some(t) => t.get(perm),
            None => match perm {
                PermMode::Ask => self.permissions.ask.as_deref(),
                PermMode::Reviewed => self.permissions.reviewed.as_deref(),
                PermMode::Unattended => self.permissions.unattended.as_deref(),
            },
        }
    }

    /// The modes this manifest offers for `role`, lowest first: those with a permission argv
    /// (a missing key means "not available"). Codex offers `unattended` only.
    pub fn offered_modes(&self, role: Role) -> Vec<PermMode> {
        PermMode::ALL
            .iter()
            .copied()
            .filter(|p| self.perm_argv(role, *p).is_some())
            .collect()
    }

    /// Whether the manifest lists the role.
    pub fn allows_role(&self, role: Role) -> bool {
        self.roles.contains(&role)
    }

    /// The program herdr runs for this manifest: `[probe].executable`, else `herdr_kind`.
    pub fn executable(&self) -> &str {
        if self.probe.executable.is_empty() {
            &self.herdr_kind
        } else {
            &self.probe.executable
        }
    }

    /// What confines this harness in a dim or dark lane: its own sandbox when the manifest
    /// has `sandbox_args`, else `srt`.
    pub fn sandbox_kind(&self) -> SandboxKind {
        if self.launch.sandbox_args.is_empty() {
            SandboxKind::Srt
        } else {
            SandboxKind::Own
        }
    }

    /// Whether a pane's process argv is the one herd asked for: argv\[0\]'s base name
    /// is [`Manifest::executable`], herd's `args` are the whole end of the argv, and at most
    /// `[probe].launcher_args` arguments stand between the two.
    pub fn argv_matches(&self, argv: &[String], args: &[String]) -> bool {
        let Some(a0) = argv.first() else {
            return false;
        };
        let base = a0.rsplit('/').next().unwrap_or(a0);
        if base != self.executable() || argv.len() < 1 + args.len() {
            return false;
        }
        let inserted = argv.len() - 1 - args.len();
        inserted <= self.probe.launcher_args && argv[argv.len() - args.len()..] == args[..]
    }

    /// The tested version without its `=`: `"=2.1.325"` → `"2.1.325"`.
    pub fn tested_version(&self) -> Option<&str> {
        let t = self.probe.tested.trim();
        let v = t.strip_prefix('=').unwrap_or(t).trim();
        (!v.is_empty()).then_some(v)
    }

    /// The version whose screen checks herd uses to type into the harness at `running`
    /// (harness.md section 5, T2): the tested version when `running` is that version, and with
    /// `[probe].newer` also when `running` is later within its limit ([`newer_within`]).
    /// None: herd types nothing. Whether herd has checks for the version it returns is the
    /// caller's question.
    pub fn checks_for(&self, running: &str) -> Option<&str> {
        let tested = self.tested_version()?;
        if running == tested {
            return Some(tested);
        }
        let limit = self.probe.newer?;
        newer_within(tested, running, limit).then_some(tested)
    }

    /// The herd permission mode of a native one, through `[hooks.perm_map]`.
    pub fn map_perm(&self, native: &str) -> Option<PermMode> {
        self.hooks.perm_map.get(native).copied()
    }

    /// The `[[hooks.on]]` entry of a native event.
    pub fn hook_on(&self, native: &str) -> Option<&HookOn> {
        self.hooks.on.iter().find(|h| h.native == native)
    }

    fn check_value(&self, var: &str, value: &str) -> Result<(), ArgvError> {
        let bad = |why: &str| ArgvError::BadValue {
            var: var.to_string(),
            why: why.to_string(),
        };
        if value.is_empty() {
            return Err(ArgvError::MissingVar(var.to_string()));
        }
        if value.starts_with('-') {
            return Err(bad("a value may not start with '-'"));
        }
        if PATH_VARIABLES.contains(&var) {
            if let Some(why) = path_problem(value, true) {
                return Err(bad(&why));
            }
            let normal = !value.contains("//")
                && !value.split('/').any(|c| c == "." || c == "..")
                && (value == "/" || !value.ends_with('/'));
            if !normal {
                return Err(bad("the path is not canonical"));
            }
        }
        match var {
            "harness_session" => {
                let ok = match self.session.id_format {
                    IdFormat::Uuid => is_uuid(value),
                    IdFormat::Safe => is_safe_id(value),
                };
                if !ok {
                    return Err(bad("does not match the manifest's id_format"));
                }
            }
            "model" => {
                if herd_protocol::ids::model(value).is_err() {
                    return Err(bad("not [A-Za-z0-9._:/-]{1,64}"));
                }
            }
            "name" => {
                if !is_agent_name(value) {
                    return Err(bad("not a herdr agent name [a-z][a-z0-9_-]{0,31}"));
                }
            }
            "herd_session" if herd_protocol::ids::session_id(value).is_err() => {
                return Err(bad("not a herd session id"));
            }
            _ => {}
        }
        if value.chars().any(char::is_control) {
            return Err(bad("holds a control character or a newline"));
        }
        Ok(())
    }

    /// Renders one argv list.
    fn render_list(
        &self,
        list: &[String],
        vars: &Vars,
        out: &mut Vec<String>,
    ) -> Result<(), ArgvError> {
        for el in list {
            let mut s = String::new();
            for t in tokens(el) {
                match t {
                    Token::Lit(l) => s.push_str(l),
                    Token::Var(v) => {
                        if !VARIABLES.contains(&v) {
                            return Err(ArgvError::BadValue {
                                var: v.to_string(),
                                why: "unknown template variable".into(),
                            });
                        }
                        let value = vars
                            .get(v)
                            .ok_or_else(|| ArgvError::MissingVar(v.to_string()))?;
                        self.check_value(v, value)?;
                        s.push_str(value);
                    }
                }
            }
            if s.chars().any(char::is_control) {
                return Err(ArgvError::BadValue {
                    var: "argv".into(),
                    why: "a rendered argument holds a control character".into(),
                });
            }
            out.push(s);
        }
        Ok(())
    }

    fn head(&self, role: Role, perm: PermMode) -> Result<(&[String], &[String]), ArgvError> {
        if !self.allows_role(role) {
            return Err(ArgvError::RoleNotListed(role));
        }
        let perm_args = self
            .perm_argv(role, perm)
            .ok_or(ArgvError::Unavailable { perm, role })?;
        let role_args = self.role_args.get(&role).map(Vec::as_slice).unwrap_or(&[]);
        Ok((perm_args, role_args))
    }

    fn flag_args(&self) -> &[String] {
        if self.contract.route == ContractRoute::Flag {
            &self.contract.flag_args
        } else {
            &[]
        }
    }

    fn model_args(&self, vars: &Vars) -> &[String] {
        if vars.model.is_some() {
            &self.launch.model_args
        } else {
            &[]
        }
    }

    /// `launch.sandbox_args` for a start in a dim or dark lane (a `{sandbox_file}` is set);
    /// nothing otherwise, so a Lit start's argv is what it always was.
    fn sandbox_args(&self, vars: &Vars) -> &[String] {
        if vars.sandbox_file.is_some() {
            &self.launch.sandbox_args
        } else {
            &[]
        }
    }

    /// The argv of `agent.start` in the order of harness.md section 3 step 5:
    /// `launch.args`, the permission argv for (mode, role), `role_args`,
    /// `contract.flag_args`, `session.preassign_args`, `launch.model_args`,
    /// `launch.sandbox_args` in a dim or dark lane, then `prompt_args` unless
    /// `prompt = "type"`.
    pub fn start_args(
        &self,
        role: Role,
        perm: PermMode,
        vars: &Vars,
    ) -> Result<Vec<String>, ArgvError> {
        let (perm_args, role_args) = self.head(role, perm)?;
        let mut out = Vec::new();
        self.render_list(&self.launch.args, vars, &mut out)?;
        self.render_list(perm_args, vars, &mut out)?;
        self.render_list(role_args, vars, &mut out)?;
        self.render_list(self.flag_args(), vars, &mut out)?;
        if self.session.id == IdSource::Preassign {
            self.render_list(&self.session.preassign_args, vars, &mut out)?;
        }
        self.render_list(self.model_args(vars), vars, &mut out)?;
        self.render_list(self.sandbox_args(vars), vars, &mut out)?;
        if self.launch.prompt != PromptMode::Type {
            self.render_list(&self.launch.prompt_args, vars, &mut out)?;
        }
        Ok(out)
    }

    /// The short resume line for people (the board's "Copy resume"): the executable, then
    /// `session.resume_args` rendered with `vars`. None when the manifest has no
    /// `resume_args` or a variable they name is missing.
    pub fn resume_line(&self, vars: &Vars) -> Option<Vec<String>> {
        if self.session.resume_args.is_empty() {
            return None;
        }
        let mut out = vec![self.executable().to_string()];
        self.render_list(&self.session.resume_args, vars, &mut out)
            .ok()?;
        Some(out)
    }

    /// The argv of a resume (harness.md section 3, "Resuming"): (`resume_args` if
    /// `resume_first`), `launch.args`, the permission argv, `role_args`,
    /// `contract.flag_args`, `model_args`, `sandbox_args` in a dim or dark lane, then
    /// `resume_args` otherwise. No `preassign_args`, no prompt.
    pub fn resume_args(
        &self,
        role: Role,
        perm: PermMode,
        vars: &Vars,
    ) -> Result<Vec<String>, ArgvError> {
        let (perm_args, role_args) = self.head(role, perm)?;
        if self.session.resume_args.is_empty() {
            return Err(ArgvError::BadValue {
                var: "resume_args".into(),
                why: "the manifest has no resume_args".into(),
            });
        }
        let mut out = Vec::new();
        if self.session.resume_first {
            self.render_list(&self.session.resume_args, vars, &mut out)?;
        }
        self.render_list(&self.launch.args, vars, &mut out)?;
        self.render_list(perm_args, vars, &mut out)?;
        self.render_list(role_args, vars, &mut out)?;
        self.render_list(self.flag_args(), vars, &mut out)?;
        self.render_list(self.model_args(vars), vars, &mut out)?;
        self.render_list(self.sandbox_args(vars), vars, &mut out)?;
        if !self.session.resume_first {
            self.render_list(&self.session.resume_args, vars, &mut out)?;
        }
        Ok(out)
    }
}

/// Manifests by id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifests {
    by_id: BTreeMap<String, Manifest>,
}

impl Manifests {
    /// The four built-in manifests.
    pub fn builtin() -> Self {
        let by_id = BUILTIN
            .iter()
            .map(|(id, text)| {
                let m = Manifest::parse(&format!("manifests/{id}.toml"), text)
                    .unwrap_or_else(|e| panic!("built-in manifest {id} is invalid: {e:?}"));
                (id.to_string(), m)
            })
            .collect();
        Manifests { by_id }
    }

    /// The built-ins with a profile's `harness/` directory applied: `<id>.toml` replaces or
    /// adds a manifest (its `id` must equal the file name), `<id>.override.toml` sets
    /// `[probe].tested`, `[probe].newer` and `notes` of a built-in one. A missing directory
    /// is no change.
    pub fn with_dir(dir: &Path) -> Result<Self, Vec<ProfileError>> {
        let mut out = Manifests::builtin();
        let mut errors = Vec::new();
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => {
                return Err(vec![ProfileError::new(
                    "harness",
                    None,
                    format!("cannot read: {e}"),
                )])
            }
        };
        let mut files: Vec<(String, std::path::PathBuf)> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().to_str()?.to_string();
                (name.ends_with(".toml") && !name.starts_with('.')).then(|| (name, e.path()))
            })
            .collect();
        files.sort();
        let mut overrides = Vec::new();
        for (name, path) in files {
            let rel = format!("harness/{name}");
            let text = match std::fs::read_to_string(&path) {
                Ok(t) => t,
                Err(e) => {
                    errors.push(ProfileError::new(&rel, None, format!("cannot read: {e}")));
                    continue;
                }
            };
            if let Some(id) = name.strip_suffix(".override.toml") {
                overrides.push((rel, id.to_string(), text));
                continue;
            }
            let id = name.trim_end_matches(".toml");
            match Manifest::parse(&rel, &text) {
                Ok(m) if m.id != id => errors.push(ProfileError::new(
                    &rel,
                    Some("id"),
                    format!("the id {:?} is not the file name {id:?}", m.id),
                )),
                Ok(m) => {
                    out.by_id.insert(m.id.clone(), m);
                }
                Err(e) => errors.extend(e),
            }
        }
        for (rel, id, text) in overrides {
            match parse_override(&rel, &text) {
                Ok(o) => match (builtin_text(&id), out.by_id.get_mut(&id)) {
                    (Some(_), Some(m)) => apply_override(m, o),
                    _ => errors.push(ProfileError::new(
                        &rel,
                        None,
                        format!("{id} is not a built-in manifest"),
                    )),
                },
                Err(e) => errors.extend(e),
            }
        }
        if errors.is_empty() {
            Ok(out)
        } else {
            Err(errors)
        }
    }

    /// A manifest by id.
    pub fn get(&self, id: &str) -> Option<&Manifest> {
        self.by_id.get(id)
    }

    /// The manifest for a herdr kind: the one whose id is the kind, else the first by id.
    pub fn by_herdr_kind(&self, kind: &str) -> Option<&Manifest> {
        self.by_id
            .get(kind)
            .filter(|m| m.herdr_kind == kind)
            .or_else(|| self.by_id.values().find(|m| m.herdr_kind == kind))
    }

    /// Every manifest, by id.
    pub fn iter(&self) -> impl Iterator<Item = &Manifest> {
        self.by_id.values()
    }
}

/// Parses a `harness/<id>.override.toml`.
pub fn parse_override(file: &str, text: &str) -> Result<ManifestOverride, Vec<ProfileError>> {
    let o: ManifestOverride = from_toml(file, text)?;
    if let Some(t) = o.probe.as_ref().and_then(|p| p.tested.as_ref()) {
        if !t.is_empty() && !t.starts_with('=') {
            return Err(vec![ProfileError::new(
                file,
                Some("probe.tested"),
                "only an exact version \"=x.y.z\" is supported",
            )]);
        }
    }
    Ok(o)
}

fn apply_override(m: &mut Manifest, o: ManifestOverride) {
    if let Some(p) = o.probe {
        if let Some(t) = p.tested {
            m.probe.tested = t;
        }
        if let Some(n) = p.newer {
            m.probe.newer = Some(n);
        }
    }
    if let Some(n) = o.notes {
        m.notes = n;
    }
}

/// The 4-character hash suffix of a cut name.
fn hash4(s: &str) -> String {
    let d = Sha256::digest(s.as_bytes());
    format!("{:02x}{:02x}", d[0], d[1])
}

/// The herdr agent name of a session (harness.md section 2): worker `{plan}-{item_key}`,
/// reviewer `{plan}-{item_key}-rev`, planner `{plan}-plan`, desk `desk`, routine
/// `r-{rule}`; lowercased, every character outside `[a-z0-9_-]` replaced by `-`, prefixed
/// with `h` unless it starts with a letter, cut to 32 characters with a 4-character hash
/// suffix when cut, and suffixed `-2`, `-3`, … while `taken` says the name is held.
pub fn agent_name(
    role: Role,
    plan: Option<&str>,
    item_key: Option<&str>,
    rule: Option<&str>,
    taken: &dyn Fn(&str) -> bool,
) -> String {
    let plan = plan.unwrap_or("none");
    let key = item_key.unwrap_or("none");
    let raw = match role {
        Role::Worker => format!("{plan}-{key}"),
        Role::Reviewer => format!("{plan}-{key}-rev"),
        Role::Planner => format!("{plan}-plan"),
        Role::Desk => "desk".to_string(),
        Role::Routine => format!("r-{}", rule.unwrap_or("none")),
    };
    let mut name: String = raw
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if !name.starts_with(|c: char| c.is_ascii_lowercase()) {
        name.insert(0, 'h');
    }
    if name.len() > 32 {
        let h = hash4(&name);
        name.truncate(27);
        name.push('-');
        name.push_str(&h);
    }
    if !taken(&name) {
        return name;
    }
    for n in 2u32.. {
        let suffix = format!("-{n}");
        let mut base = name.clone();
        base.truncate(32 - suffix.len());
        let candidate = format!("{base}{suffix}");
        if !taken(&candidate) {
            return candidate;
        }
    }
    unreachable!("the suffix loop ends")
}
