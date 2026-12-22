//! The three TOML files of a profile (profile.md sections 2, 3 and 6): typed, validated,
//! with every key's default.
//!
//! Rules every file follows (P2): a `schema = 0` key; an unknown key is an error that names
//! the key and, when one is close, suggests the key that was meant. Path values refuse `"`,
//! `\` and control characters (harness.md section 2: paths are inserted without escaping).
//! Nothing here reads a file: the callers pass the text.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use herd_protocol::{CommandClass, CommandKind, DoneRule, LaneLight, Level, Light, PermMode, Role};
use serde::{Deserialize, Serialize};

use crate::policy;

/// The schema number this build reads.
pub const SCHEMA: u32 = 0;

/// The lowest `[watch].herdr_poll_ms` (profile.md section 2: measured, the floor).
pub const HERDR_POLL_MS_FLOOR: u64 = 250;
/// The highest `[watch].herdr_poll_ms` this build accepts.
pub const HERDR_POLL_MS_MAX: u64 = 60_000;

/// One problem in one profile file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProfileError {
    /// The file, relative to `profile/` (for example `policy.toml`, `templates/nudges/ci.txt`).
    pub file: String,
    /// The dotted key, when the problem is one key.
    pub key: Option<String>,
    /// What is wrong, for a person.
    pub message: String,
    /// The key or value probably meant (P2).
    pub suggestion: Option<String>,
    /// The 1-based line of the file the problem is on, when herd can tell.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

impl ProfileError {
    /// A new error.
    pub fn new(file: &str, key: Option<&str>, message: impl Into<String>) -> ProfileError {
        ProfileError {
            file: file.to_string(),
            key: key.map(str::to_string),
            message: message.into(),
            suggestion: None,
            line: None,
        }
    }

    /// The same error on a line of its file.
    pub fn at_line(mut self, line: u32) -> ProfileError {
        self.line = Some(line);
        self
    }

    /// The same error with a suggestion.
    pub fn suggest(mut self, s: impl Into<String>) -> ProfileError {
        self.suggestion = Some(s.into());
        self
    }
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.file)?;
        if let Some(k) = &self.key {
            write!(f, " [{k}]")?;
        }
        write!(f, ": {}", self.message)?;
        if let Some(s) = &self.suggestion {
            write!(f, " (did you mean `{s}`?)")?;
        }
        Ok(())
    }
}

impl std::error::Error for ProfileError {}

// ------------------------------------------------------------------------------ profile.toml

/// `profile.toml` (profile.md section 2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileToml {
    /// Must be 0.
    pub schema: u32,
    /// Required: stamped in `hello` and on events.
    pub name: String,
    /// Required table: `repos_root` and `worktrees_root` have no default.
    pub paths: Paths,
    /// Plan sources, zero or more (`[[plans]]`).
    #[serde(default)]
    pub plans: Vec<PlanSourceCfg>,
    /// `[forge]`.
    #[serde(default)]
    pub forge: ForgeCfg,
    /// `[tickets]`.
    #[serde(default)]
    pub tickets: TicketsCfg,
    /// `[git]`.
    #[serde(default)]
    pub git: GitCfg,
    /// `[review]`.
    #[serde(default)]
    pub review: ReviewCfg,
    /// `[roles.*]`.
    #[serde(default)]
    pub roles: Roles,
    /// `[layout]`.
    #[serde(default)]
    pub layout: LayoutCfg,
    /// Required table: `herdr_session` has no default.
    pub watch: WatchCfg,
    /// `[web]`.
    #[serde(default)]
    pub web: WebCfg,
    /// `[digest]`.
    #[serde(default)]
    pub digest: DigestCfg,
    /// `[sandbox]`.
    #[serde(default)]
    pub sandbox: SandboxCfg,
    /// `[phone]`, a table herd no longer has: it pushed decision cards to ntfy. A copy that
    /// still has it loads and herd ignores the table; the profile check and herdd's start
    /// say to delete it ([`retired_warnings`]).
    #[serde(
        default,
        rename = "phone",
        deserialize_with = "present",
        skip_serializing
    )]
    pub retired_phone: bool,
    /// `[notices]`.
    #[serde(default)]
    pub notices: NoticesCfg,
    /// `[prices]`: the owner's price table, US dollars per million tokens, per model name
    /// exactly as the transcripts write it. herd ships no prices and asks no service.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub prices: BTreeMap<String, PriceCfg>,
    /// `[transcripts]`: where herd reads the harnesses' own session files.
    #[serde(default)]
    pub transcripts: TranscriptsCfg,
    /// `[linear]`.
    #[serde(default)]
    pub linear: LinearCfg,
    /// `[intake]`.
    #[serde(default)]
    pub intake: IntakeCfg,
}

/// `[paths]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Paths {
    /// Required: where repositories are cloned.
    pub repos_root: String,
    /// Required: the only place worktrees are created or removed.
    pub worktrees_root: String,
    /// Where a worker starts when it creates its own worktree; `""` = `repos_root`.
    #[serde(default)]
    pub worker_cwd: String,
    /// Where generated files may be written besides `state/generated/`.
    #[serde(default)]
    pub write_roots: Vec<String>,
    /// Exported as `ARTIFACTS_CONFIG`; `""` = artifacts' own default.
    #[serde(default)]
    pub artifacts_config: String,
}

impl Paths {
    /// `worker_cwd`, or `repos_root` when it is empty.
    pub fn worker_cwd(&self) -> &str {
        if self.worker_cwd.is_empty() {
            &self.repos_root
        } else {
            &self.worker_cwd
        }
    }
}

/// One `[[plans]]` entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanSourceCfg {
    /// `markdown_dir`.
    #[serde(default = "d_markdown_dir")]
    pub kind: String,
    /// Required: the folder holding one folder per plan.
    pub path: String,
    /// The hub note inside each plan folder.
    #[serde(default = "d_hub")]
    pub hub: String,
    /// Generated per plan under a write root; `""` = `state/generated/`.
    #[serde(default = "d_status_file")]
    pub status_file: String,
    /// Note files never read.
    #[serde(default)]
    pub skip: Vec<String>,
}

/// `[forge]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ForgeCfg {
    /// `github` | `none`.
    pub kind: String,
    /// The forge host.
    pub host: String,
    /// The `gh` account, always passed explicitly.
    pub account: String,
    /// Owner for a bare repository name.
    pub default_owner: String,
    /// Only these owners are read at all.
    pub owners: Vec<String>,
    /// Poll interval while active, seconds.
    pub poll_active_s: u64,
    /// Poll interval while quiet, seconds.
    pub poll_quiet_s: u64,
}

impl Default for ForgeCfg {
    fn default() -> Self {
        ForgeCfg {
            kind: "github".into(),
            host: "github.com".into(),
            account: String::new(),
            default_owner: String::new(),
            owners: Vec::new(),
            poll_active_s: 60,
            poll_quiet_s: 600,
        }
    }
}

/// `[tickets]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TicketsCfg {
    /// `pattern` | `none`. Default `none`: a ticket pattern is the owner's data.
    pub kind: String,
    /// A `regex` pattern, required with `kind = "pattern"`.
    pub pattern: String,
}

impl Default for TicketsCfg {
    fn default() -> Self {
        TicketsCfg {
            kind: "none".into(),
            pattern: String::new(),
        }
    }
}

/// `[git]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GitCfg {
    /// The `{user}` of the branch template.
    pub user: String,
    /// Branch name template.
    pub branch_template: String,
    /// `rebase` | `merge`.
    pub update: String,
    /// Who creates branch and worktree: `worker` | `herd`.
    pub create: String,
    /// Who lands a `commit_on_default` item: `owner` | `worker`.
    pub land: String,
}

impl Default for GitCfg {
    fn default() -> Self {
        GitCfg {
            user: String::new(),
            branch_template: "{user}/{ticket_lower}-{slug}".into(),
            update: "rebase".into(),
            create: "worker".into(),
            land: "owner".into(),
        }
    }
}

/// `[review]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ReviewCfg {
    /// Handles no agent and no herd write may mention.
    pub never_mention: Vec<String>,
    /// `collaborators` | `anyone`.
    pub thread_authors: String,
    /// Bot accounts whose threads count as well.
    pub allow_bots: Vec<String>,
    /// Minutes of quiet before comments count.
    pub comments_quiet_min: u32,
    /// True lifts the public-repository cap on comment nudges.
    pub public_auto: bool,
}

impl Default for ReviewCfg {
    fn default() -> Self {
        ReviewCfg {
            never_mention: Vec::new(),
            thread_authors: "collaborators".into(),
            allow_bots: Vec::new(),
            comments_quiet_min: 5,
            public_auto: false,
        }
    }
}

/// `[roles.planner]`, `[roles.worker]`, … : one entry per role.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Roles {
    /// `[roles.planner]`.
    pub planner: RoleCfg,
    /// `[roles.worker]`.
    pub worker: RoleCfg,
    /// `[roles.reviewer]`.
    pub reviewer: RoleCfg,
    /// `[roles.desk]`.
    pub desk: RoleCfg,
    /// `[roles.routine]`.
    pub routine: RoleCfg,
}

impl Default for Roles {
    fn default() -> Self {
        let r = |perm: &[(&str, PermMode)], ws: Option<&str>, max: Option<u32>| RoleCfg {
            default: "claude".into(),
            allow: perm.iter().map(|(h, p)| (h.to_string(), *p)).collect(),
            models: BTreeMap::new(),
            workspace: ws.map(str::to_string),
            max_minutes: max,
            by_worker: BTreeMap::new(),
        };
        Roles {
            planner: r(&[("claude", PermMode::Ask)], None, None),
            worker: r(&[("claude", PermMode::Reviewed)], None, None),
            // No Codex: it offers only `unattended`, which is never a
            // default; a profile allows it per role (the example's reviewer does).
            reviewer: r(&[("claude", PermMode::Ask)], None, None),
            desk: r(&[("claude", PermMode::Ask)], Some("Desk"), None),
            routine: r(
                &[("claude", PermMode::Reviewed)],
                Some("Routines"),
                Some(30),
            ),
        }
    }
}

impl Roles {
    /// The entry of one role.
    pub fn get(&self, role: Role) -> &RoleCfg {
        match role {
            Role::Planner => &self.planner,
            Role::Worker => &self.worker,
            Role::Reviewer => &self.reviewer,
            Role::Desk => &self.desk,
            Role::Routine => &self.routine,
        }
    }
}

/// One role's harnesses and permission modes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleCfg {
    /// The harness used when a request names none.
    #[serde(default = "d_claude")]
    pub default: String,
    /// Harness → highest permission mode allowed.
    #[serde(default)]
    pub allow: BTreeMap<String, PermMode>,
    /// Harness → model when the request and the item name none.
    #[serde(default)]
    pub models: BTreeMap<String, String>,
    /// The herdr workspace label for this role's sessions.
    #[serde(default)]
    pub workspace: Option<String>,
    /// After this many minutes herd suggests closing the session (routines).
    #[serde(default)]
    pub max_minutes: Option<u32>,
    /// The worker's harness → the harness its reviewer uses when a review names none
    /// (`[roles.reviewer]` only; profile.md section 2).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub by_worker: BTreeMap<String, String>,
}

impl RoleCfg {
    /// The highest permission mode allowed for this harness, if any.
    pub fn allowed(&self, harness: &str) -> Option<PermMode> {
        self.allow.get(harness).copied()
    }
}

/// `[layout]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LayoutCfg {
    /// Smallest pane width.
    pub min_cols: u32,
    /// Smallest pane height.
    pub min_rows: u32,
    /// 0 = no cap.
    pub max_panes_per_tab: u32,
}

impl Default for LayoutCfg {
    fn default() -> Self {
        LayoutCfg {
            min_cols: 90,
            min_rows: 20,
            max_panes_per_tab: 0,
        }
    }
}

/// `[watch]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchCfg {
    /// Required, no default: the herdr session this instance watches.
    pub herdr_session: String,
    /// Absolute path of that session's herdr socket; `""` = no herdr connection.
    #[serde(default)]
    pub herdr_socket: String,
    /// `agent.list` poll interval; at least [`HERDR_POLL_MS_FLOOR`].
    #[serde(default = "d_poll")]
    pub herdr_poll_ms: u64,
    /// Minutes idle before a session counts as stuck.
    #[serde(default = "d_20")]
    pub idle_stuck_min: u32,
    /// Days before an item counts as stale.
    #[serde(default = "d_3")]
    pub stale_days: u32,
    /// Fact freshness limit, seconds.
    #[serde(default = "d_120")]
    pub facts_max_age_s: u32,
    /// Hours a suggestion stays.
    #[serde(default = "d_8")]
    pub suggestion_ttl_h: u32,
    /// News older than this in a resting session makes a `session.wake`.
    #[serde(default = "d_20")]
    pub wake_grace_s: u32,
    /// Unread news older than this shows under needs_you.
    #[serde(default = "d_15")]
    pub unread_min: u32,
    /// Days a spool file is kept.
    #[serde(default = "d_7")]
    pub spool_max_age_d: u32,
}

/// `[web]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct WebCfg {
    /// The port of the board (host name `127.0.0.1`) and of the pages agents made (host name
    /// `localhost`); 0 = any free port (tests).
    pub port: u16,
    /// Days a web session lasts.
    pub session_days: u32,
}

impl Default for WebCfg {
    fn default() -> Self {
        WebCfg {
            port: DEFAULT_WEB_PORT,
            session_days: 7,
        }
    }
}

/// The compiled default of `[web].port`: 4848, one port for the board and the pages, so a v1
/// page link `http://localhost:4848/a/...` keeps working.
pub const DEFAULT_WEB_PORT: u16 = 4848;

/// `[notices]`: each notice given to a program of the owner's, such as one that puts it in
/// an assistant's inbox or posts it to a webhook (profile.md section 2). Off by default: with
/// no `argv` no notice leaves herd.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NoticesCfg {
    /// The program and its arguments, run without a shell (C1); `[]` = none.
    pub argv: Vec<String>,
    /// Seconds before the program is killed, 1 to [`NOTICES_TIMEOUT_MAX_S`].
    pub timeout_s: u64,
}

impl Default for NoticesCfg {
    fn default() -> Self {
        NoticesCfg {
            argv: Vec::new(),
            timeout_s: 10,
        }
    }
}

/// The longest `[notices]` `timeout_s`.
pub const NOTICES_TIMEOUT_MAX_S: u64 = 60;

/// `[digest]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DigestCfg {
    /// `""` = `state/generated/digest.md`; otherwise under a write root.
    pub file: String,
    /// `HH:MM` local time; `""` = no digest.
    pub at: String,
}

impl Default for DigestCfg {
    fn default() -> Self {
        DigestCfg {
            file: String::new(),
            at: "08:00".into(),
        }
    }
}

/// `[sandbox]`: what a session herd starts in a dim or dark lane gets besides the sandbox
/// settings of `templates/sandbox/` (profile.md section 5, "Sandbox").
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SandboxCfg {
    /// Where the session's `GH_TOKEN` comes from; `None`: nowhere, so a sandboxed start
    /// fails.
    pub gh_token: Option<TokenSource>,
}

/// Where a token comes from, never the token itself: a variable of herdd's environment, or
/// what a program prints. herd reads it at each start that needs it and passes it only to
/// the session's environment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", try_from = "toml::Value")]
pub enum TokenSource {
    /// `{ env = "NAME" }`.
    Env(String),
    /// `{ argv = ["/abs/program", …] }`: run without a shell; its output is the token.
    Argv(Vec<String>),
}

/// The one message for a `gh_token` that is not a source. It never repeats the value, which
/// may be a token pasted by mistake.
const TOKEN_SOURCE_SHAPE: &str =
    "must be { env = \"NAME\" } or { argv = [\"/path/to/program\", …] }: \
     where the token comes from, never the token itself";

impl TryFrom<toml::Value> for TokenSource {
    type Error = String;

    fn try_from(v: toml::Value) -> Result<TokenSource, String> {
        let shape = || TOKEN_SOURCE_SHAPE.to_string();
        let toml::Value::Table(t) = v else {
            return Err(shape());
        };
        if t.len() != 1 {
            return Err(shape());
        }
        match t.into_iter().next() {
            Some((k, toml::Value::String(name))) if k == "env" => Ok(TokenSource::Env(name)),
            Some((k, toml::Value::Array(a))) if k == "argv" => a
                .into_iter()
                .map(|x| match x {
                    toml::Value::String(s) => Ok(s),
                    _ => Err(shape()),
                })
                .collect::<Result<Vec<_>, _>>()
                .map(TokenSource::Argv),
            _ => Err(shape()),
        }
    }
}

/// An amount of US dollars, kept in millionths of a dollar so the profile types stay `Eq`.
/// Written in TOML as a number (`5`, `0.25`); never negative.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(try_from = "toml::Value", into = "f64")]
pub struct Usd(pub u64);

/// The most dollars one amount may hold (prices and budgets are far below it).
pub const USD_MAX: f64 = 1_000_000.0;

impl Usd {
    /// The amount in millionths of a dollar.
    pub const fn micros(self) -> u64 {
        self.0
    }

    /// The amount in dollars.
    pub fn dollars(self) -> f64 {
        self.0 as f64 / 1e6
    }

    /// Dollars as an amount: `None` for a negative, infinite or too large number.
    pub fn from_dollars(d: f64) -> Option<Usd> {
        (d.is_finite() && (0.0..=USD_MAX).contains(&d)).then(|| Usd((d * 1e6).round() as u64))
    }
}

impl From<Usd> for f64 {
    fn from(u: Usd) -> f64 {
        u.dollars()
    }
}

impl TryFrom<toml::Value> for Usd {
    type Error = String;

    fn try_from(v: toml::Value) -> Result<Usd, String> {
        let d = match v {
            toml::Value::Integer(i) => i as f64,
            toml::Value::Float(f) => f,
            _ => return Err("must be a number of US dollars".into()),
        };
        Usd::from_dollars(d).ok_or_else(|| format!("must be 0 to {USD_MAX} US dollars"))
    }
}

impl fmt::Display for Usd {
    /// `$5.00`; an amount under a cent shows its own digits (`$0.0042`), never `$0.00`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 == 0 || self.0 >= 10_000 {
            return write!(f, "${:.2}", self.dollars());
        }
        let s = format!("{:.6}", self.dollars());
        write!(f, "${}", s.trim_end_matches('0'))
    }
}

/// One model's line of `[prices]`: US dollars per million tokens of each kind. All four are
/// required, so a price the owner forgot is an error, not a free kind of token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceCfg {
    /// Input tokens read without the cache.
    pub input: Usd,
    /// Output tokens (reasoning included).
    pub output: Usd,
    /// Input tokens read from the cache.
    pub cache_read: Usd,
    /// Input tokens written to the cache.
    pub cache_write: Usd,
}

impl PriceCfg {
    /// What these tokens cost, in millionths of a dollar, rounded to the nearest.
    pub fn micros(&self, input: u64, output: u64, cache_read: u64, cache_write: u64) -> u64 {
        let sum: u128 = [
            (input, self.input),
            (output, self.output),
            (cache_read, self.cache_read),
            (cache_write, self.cache_write),
        ]
        .iter()
        .map(|(n, p)| u128::from(*n) * u128::from(p.micros()))
        .sum();
        u64::try_from((sum + 500_000) / 1_000_000).unwrap_or(u64::MAX)
    }
}

/// `[transcripts]`: the folders herd reads each harness's own session files from, to count
/// tokens. `""`: herd reads none of that harness; it never guesses a folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TranscriptsCfg {
    /// Claude Code's projects folder (one folder per working directory, a `.jsonl` file per
    /// session).
    pub claude: String,
    /// Codex's sessions folder (`YYYY/MM/DD/rollout-…-<id>.jsonl`).
    pub codex: String,
    /// Pi's sessions folder (one folder per working directory, `<time>_<id>.jsonl`).
    pub pi: String,
}

impl TranscriptsCfg {
    /// The folder of one harness: `None` for a harness herd reads no transcript of, `Some("")`
    /// for one whose folder is not set.
    pub fn folder(&self, harness: &str) -> Option<&str> {
        match harness {
            "claude" => Some(&self.claude),
            "codex" => Some(&self.codex),
            "pi" => Some(&self.pi),
            _ => None,
        }
    }
}

/// A token read from a [`TokenSource`]. No `Debug` shows it, and herd hands it only to the
/// one place it is for: a pane's environment, or the request it authorizes.
pub struct Secret(String);

impl Secret {
    /// Wraps a token.
    pub fn new(token: String) -> Secret {
        Secret(token)
    }

    /// The value, for the one place it is for.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// `[linear]`: issues delegated or assigned to herd's agent user in Linear become items of
/// one plan, and the issue's agent session shows what herd does with it (configuring.md,
/// "Take work from Linear"). Off while `team` is empty.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LinearCfg {
    /// The key of the team whose issues herd reads; `""` = off.
    pub team: String,
    /// The name of herd's agent user in Linear: the token must be that user's.
    pub agent: String,
    /// Where the token comes from, never the token itself.
    pub token: Option<TokenSource>,
    /// The owner's Linear account, by display name or user id: a stop from it is the owner's
    /// own act; a stop from anyone else is refused.
    pub owner: String,
    /// The plan the items go into.
    pub plan: String,
    /// The kind of item an issue becomes: `pr`, `direct`, `research` or `task`.
    pub kind: String,
    /// The repository of every new item, `owner/name`; `""` = none.
    pub repo: String,
    /// Seconds between reads (10 to 3600).
    pub poll_s: u32,
}

impl Default for LinearCfg {
    fn default() -> Self {
        LinearCfg {
            team: String::new(),
            agent: String::new(),
            token: None,
            owner: String::new(),
            plan: "linear".into(),
            kind: "pr".into(),
            repo: String::new(),
            poll_s: 60,
        }
    }
}

/// `[intake]`: open issues on the forge that carry a label become items of one plan, and herd
/// posts a short status line on each (configuring.md, "Hand an issue to herd"). Off while
/// `label` is empty.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct IntakeCfg {
    /// The label that hands an issue to herd; `""` = off.
    pub label: String,
    /// The plan the items go into.
    pub plan: String,
    /// The kind of item an issue becomes: `pr`, `direct`, `research` or `task`.
    pub kind: String,
    /// Seconds between reads (30 to 3600).
    pub poll_s: u32,
    /// The GitHub logins, besides `[forge] account`, whose label hands an issue to herd. herd
    /// takes an issue only when the newest time the label was put on it was by one of these.
    pub labellers: Vec<String>,
}

impl Default for IntakeCfg {
    fn default() -> Self {
        IntakeCfg {
            label: String::new(),
            plan: "issues".into(),
            kind: "pr".into(),
            poll_s: 120,
            labellers: Vec::new(),
        }
    }
}

impl IntakeCfg {
    /// Whether `login` may hand an issue to herd: the forge's `account`, or one of
    /// `labellers` (GitHub compares logins without case).
    pub fn trusts(&self, account: &str, login: &str) -> bool {
        !login.is_empty()
            && (login.eq_ignore_ascii_case(account)
                || self.labellers.iter().any(|l| l.eq_ignore_ascii_case(login)))
    }
}

/// A GitHub login: letters, digits and single `-` between them, at most 39 characters.
pub fn is_login(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 39
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !s.contains("--")
}

fn d_markdown_dir() -> String {
    "markdown_dir".into()
}
fn d_hub() -> String {
    "{plan}.md".into()
}
fn d_status_file() -> String {
    "_status.md".into()
}
fn d_claude() -> String {
    "claude".into()
}
fn d_poll() -> u64 {
    1000
}
fn d_3() -> u32 {
    3
}
fn d_7() -> u32 {
    7
}
fn d_8() -> u32 {
    8
}
fn d_15() -> u32 {
    15
}
fn d_20() -> u32 {
    20
}
fn d_120() -> u32 {
    120
}

// ------------------------------------------------------------------------------- policy.toml

/// `policy.toml` (profile.md section 3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyToml {
    /// Must be 0.
    pub schema: u32,
    /// One line per leveled act kind; a missing kind has its compiled default.
    #[serde(default)]
    pub levels: BTreeMap<CommandKind, Level>,
    /// What an away window may raise to `auto`.
    #[serde(default)]
    pub away: AwayCfg,
    /// Per-session caps; a missing table means the compiled caps.
    #[serde(default = "default_caps")]
    pub caps: BTreeMap<CommandKind, CapCfg>,
    /// Deny-lists.
    #[serde(default)]
    pub deny: DenyCfg,
    /// `[hints]`, a table herd no longer has. A copy that still has it loads, so an older
    /// acknowledged policy keeps working, and the profile checker asks the owner to delete
    /// it ([`retired_errors`]).
    #[serde(
        default,
        rename = "hints",
        deserialize_with = "present",
        skip_serializing
    )]
    pub retired_hints: bool,
    /// What a `local` caller may start.
    #[serde(default)]
    pub local: LocalCfg,
    /// `[dispatch]`. With the table herdd files `dispatch.next` for items that become ready,
    /// within the limits it holds; without it herdd files none. herd starts an item by
    /// itself only when the table sets `max_workers` ([`DispatchCfg::starts`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<DispatchCfg>,
    /// `[cleanup]`. With the table herdd files `close.done` for each session that is safe to
    /// close and, once that close ran, `worktree.remove` for the session's worktree; without
    /// it herdd files neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<CleanupCfg>,
    /// `[hard_stops]`: files that force an item Lit whatever its lane says.
    #[serde(default, skip_serializing_if = "HardStopsCfg::is_empty")]
    pub hard_stops: HardStopsCfg,
    /// `[breakers]`: when a looping or stalled worker hands its item back to the owner. A
    /// missing table or key means the compiled values.
    #[serde(default)]
    pub breakers: BreakersCfg,
    /// `[backpressure]`: how many pull requests and items may wait for the owner before a
    /// start of new work in a dim or dark lane waits too. None: no backpressure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backpressure: Option<BackpressureCfg>,
    /// `[budget]`: what each lane, everything together and each item may spend. None: no
    /// budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<BudgetCfg>,
    /// `[grades]`: the bar a lane's grades are held to. None: herd grades no lane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grades: Option<GradesCfg>,
    /// `[[lane]]` tables, in file order (profile.md section 3, "Lanes"). None: herd knows no
    /// lane and every item is Lit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lane: Vec<LaneCfg>,
    /// `[presets]`: the owner's own sets of lights (profile.md section 3, "Presets").
    #[serde(default, skip_serializing_if = "PresetsCfg::is_empty")]
    pub presets: PresetsCfg,
    /// `[merge]`: what `pr.merge` does in each repository. A repository it names in neither
    /// list herd merges nothing in.
    #[serde(default, skip_serializing_if = "MergeCfg::is_empty")]
    pub merge: MergeCfg,
    /// `[reviews]`. With the table herdd files `review.start` for each head of a ready item
    /// that has no verdict yet, up to `rounds` per item; without it herdd files none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<ReviewsCfg>,
    /// `[band_labels]`: the label prefixes the lanes' bands read.
    #[serde(default, skip_serializing_if = "BandLabelsCfg::is_default")]
    pub band_labels: BandLabelsCfg,
    /// `[hand_back]`: what a hand back does with the acts herd parked while the owner held
    /// the session. A missing table means `parked = "cards"`.
    #[serde(default, skip_serializing_if = "HandBackCfg::is_default")]
    pub hand_back: HandBackCfg,
}

impl PolicyToml {
    /// The lane an item belongs to: the first in file order whose match fits it. `None`:
    /// the item is in no lane and always Lit.
    pub fn lane_of(&self, item: &LaneItem<'_>) -> Option<&LaneCfg> {
        self.lane.iter().find(|l| l.match_.fits(item))
    }

    /// The lane with this name.
    pub fn lane_named(&self, name: &str) -> Option<&LaneCfg> {
        self.lane.iter().find(|l| l.name == name)
    }

    /// The lane a change moved an item into: `Some` when `after` is in a lane that `before`
    /// was not in, with the lane it left, if it was in one. A move out of every lane is no
    /// entry (the item is Lit there), and neither is a change that keeps the item's lane.
    pub fn lane_entered(
        &self,
        before: &LaneItem<'_>,
        after: &LaneItem<'_>,
    ) -> Option<(Option<&LaneCfg>, &LaneCfg)> {
        let to = self.lane_of(after)?;
        let from = self.lane_of(before);
        (from.map(|l| l.name.as_str()) != Some(to.name.as_str())).then_some((from, to))
    }

    /// The light a preset gives every lane, in file order: the light `[presets]` gives a lane
    /// it names, and Lit to any other. `today` turns every lane Lit. `None`: `[presets]` does
    /// not have that preset.
    pub fn preset(&self, name: &str) -> Option<Vec<(&str, LaneLight)>> {
        let named = match name {
            herd_protocol::PRESET_TODAY => None,
            n => Some(&self.presets.0.get(n)?.lights),
        };
        Some(
            self.lane
                .iter()
                .map(|l| {
                    let light = named
                        .and_then(|n| n.get(&l.name))
                        .copied()
                        .unwrap_or(LaneLight::Lit);
                    (l.name.as_str(), light)
                })
                .collect(),
        )
    }
}

impl Default for PolicyToml {
    /// The policy of an acknowledged profile without a `policy.toml`: compiled levels, the
    /// compiled away set and caps, no deny entries, the `click` cap on a local start, no
    /// dispatch, no lane.
    fn default() -> Self {
        PolicyToml {
            schema: SCHEMA,
            levels: BTreeMap::new(),
            away: AwayCfg::default(),
            caps: default_caps(),
            deny: DenyCfg::default(),
            retired_hints: false,
            local: LocalCfg::default(),
            dispatch: None,
            cleanup: None,
            hard_stops: HardStopsCfg::default(),
            breakers: BreakersCfg::default(),
            backpressure: None,
            budget: None,
            grades: None,
            lane: Vec::new(),
            presets: PresetsCfg::default(),
            merge: MergeCfg::default(),
            reviews: None,
            band_labels: BandLabelsCfg::default(),
            hand_back: HandBackCfg::default(),
        }
    }
}

/// The compiled caps (profile.md section 3). The numbers are not tuned yet (profile.md, Known
/// limits, item 2).
pub fn default_caps() -> BTreeMap<CommandKind, CapCfg> {
    BTreeMap::from([
        (CommandKind::NudgeContinue, CapCfg { per_session: 2 }),
        (CommandKind::NudgeComments, CapCfg { per_session: 3 }),
        (CommandKind::SessionWake, CapCfg { per_session: 2 }),
    ])
}

/// `[away]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AwayCfg {
    /// Kinds an away window raises to `auto`.
    pub kinds: Vec<CommandKind>,
    /// Added only when the window is opened with `--new-work`.
    pub new_work: Vec<CommandKind>,
    /// Longest window.
    pub max_hours: u32,
}

impl Default for AwayCfg {
    fn default() -> Self {
        use CommandKind::*;
        AwayCfg {
            kinds: vec![
                NudgeCi,
                NudgeConflict,
                NudgeComments,
                NudgeContinue,
                CloseDone,
                SessionWake,
            ],
            new_work: vec![DispatchNext],
            max_hours: 16,
        }
    }
}

/// One `[caps]` entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapCfg {
    /// Commands of the kind per session; past it the kind is `refused` (`cap`).
    pub per_session: u32,
}

/// `[deny]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DenyCfg {
    /// `owner/name` repositories no forge or git act touches without a grant naming them.
    pub repos: Vec<String>,
}

/// True for a table that is there, whatever it holds.
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(d).map(|_| true)
}

/// The errors of a policy that loads but still has a table herd no longer has. herd checks
/// them in the live file only, so an acknowledged copy with the table keeps loading.
pub fn retired_errors(p: &PolicyToml) -> Vec<ProfileError> {
    let mut out = Vec::new();
    if p.retired_hints {
        out.push(ProfileError::new(
            "policy.toml",
            Some("hints"),
            "herd no longer has this table and never used `promote_after`: delete it. A lane \
             earns a darker light from `[grades]` now, and the notice that says so has a \
             button that sets the light",
        ));
    }
    out
}

/// The warnings of a profile that loads but still has a table herd no longer has: herd
/// ignores the table, and the warning asks the owner to delete it. Unlike
/// [`retired_errors`] they never keep a copy from being acknowledged.
pub fn retired_warnings(p: &ProfileToml) -> Vec<ProfileError> {
    let mut out = Vec::new();
    if p.retired_phone {
        out.push(ProfileError::new(
            "profile.toml",
            Some("phone"),
            "herd no longer has [phone] and ignores it: delete the table. herd pushes no \
             cards to ntfy and serves no phone page now; to get notices on your phone, name \
             a program under [notices] (examples/notices/ntfy.sh forwards each one to ntfy)",
        ));
    }
    out
}

/// `[local]`: a `local` caller is any process on the socket without a herd pane
/// context (wire.md section 5): the owner's shell, a script, a command rule's own `herd`
/// call, and also an agent that dropped its pane variables.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LocalCfg {
    /// The cap on a `local` caller's `session.start`: `click` (the default) or `auto`
    /// (no cap, the start runs at the level `[levels]` and grants give it, as a
    /// planner's does). Raising it is guarded; lowering it tightens.
    pub start: Level,
}

impl Default for LocalCfg {
    fn default() -> Self {
        LocalCfg {
            start: Level::Click,
        }
    }
}

/// `[hard_stops]` (profile.md section 3, "Lanes"): path globs. While the acknowledged policy
/// has a lane, herdd puts a hold on an open item whose pull request changes a file one of them
/// matches, once for each new head, so no lane's switch reaches the item until the owner
/// clears it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HardStopsCfg {
    /// The globs ([`crate::paths::glob_matches`]).
    pub paths: Vec<String>,
}

impl HardStopsCfg {
    /// No hard stop.
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }
}

/// `[merge]` (profile.md section 3, "`[merge]`"): what `pr.merge` does, per repository. herd
/// merges nothing in a repository neither list names.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MergeCfg {
    /// `owner/name` of repositories with a merge queue: herd adds the pull request to the
    /// queue once it is approved, and never merges it itself.
    pub queue: Vec<String>,
    /// `owner/name` of repositories herd may merge in directly, on the head the ready gate
    /// passed, with the method GitHub gives as the default there.
    pub direct: Vec<String>,
}

/// What `pr.merge` does in one repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MergeAct {
    /// Add the pull request to the merge queue.
    Queue,
    /// Merge it now.
    Direct,
}

impl MergeAct {
    /// `queue` or `direct`.
    pub fn as_str(self) -> &'static str {
        match self {
            MergeAct::Queue => "queue",
            MergeAct::Direct => "direct",
        }
    }
}

impl MergeCfg {
    /// No repository named.
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty() && self.direct.is_empty()
    }

    /// What `pr.merge` does in `repo`; `None` when neither list names it.
    pub fn act(&self, repo: &str) -> Option<MergeAct> {
        if self.queue.iter().any(|r| r == repo) {
            Some(MergeAct::Queue)
        } else if self.direct.iter().any(|r| r == repo) {
            Some(MergeAct::Direct)
        } else {
            None
        }
    }
}

/// `[breakers]` (profile.md section 3, "`[breakers]`"): when herd stops working an item by
/// itself and hands it back to the owner. Each count trips the item's breaker when it is
/// reached; `0` turns that breaker off. A usage limit and a pull request back at an earlier
/// state trip it whatever these say. A breaker only takes away, so a lower count, or a
/// switch turned on, tightens.
///
/// The last four trip only an item a lane's switch reaches (dim or dark), so with no lane
/// they do nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct BreakersCfg {
    /// CI rounds an item gets on one failure signature: the round that reaches it trips
    /// the breaker (`session.looping`) instead of a `nudge.ci`.
    pub ci_rounds: u32,
    /// Turns a worker may finish without a new commit on its branch, in a stretch herd typed
    /// into: the one that reaches it trips the breaker (`session.no_progress`).
    pub no_progress: u32,
    /// Heads of an item's pull request a reviewer may give a counted `fix` verdict for: the
    /// one that reaches it trips the breaker (`item.fix_rounds`).
    pub fix_rounds: u32,
    /// A commit on the item's pull request that the forge account didn't make trips the
    /// breaker (`pr.foreign_commit`).
    pub foreign_commits: bool,
    /// Failing checks on the head of the branch the item's pull request merges into trip
    /// the breaker (`pr.base_red`).
    pub red_base: bool,
    /// A new head that changes a file outside the paths of the lane the item was in trips
    /// the breaker (`pr.out_of_scope`).
    pub out_of_scope: bool,
}

impl Default for BreakersCfg {
    fn default() -> Self {
        BreakersCfg {
            ci_rounds: 2,
            no_progress: 4,
            fix_rounds: 2,
            foreign_commits: true,
            red_base: true,
            out_of_scope: true,
        }
    }
}

impl BreakersCfg {
    /// A count as how much it lets through: `0` (off) lets everything through.
    pub fn reach(n: u32) -> u32 {
        if n == 0 {
            u32::MAX
        } else {
            n
        }
    }
}

/// `[backpressure]` (profile.md section 3, "`[backpressure]`"): review backpressure. While at
/// least `waiting` pull requests and items wait for the owner, a start of new work in a dim
/// or dark lane drops to `suggest`. It only takes away, so a new or lower number tightens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackpressureCfg {
    /// How many waiting entries turn it on; 1 or more.
    pub waiting: u32,
}

impl BackpressureCfg {
    /// Whether `queue` entries waiting for the owner hold starts in dim and dark lanes.
    pub fn on(self, queue: u32) -> bool {
        queue >= self.waiting
    }
}

/// `[budget]` (profile.md section 3, "`[budget]`"): what each lane's sessions may spend in a
/// local day, what everything herd counts may spend in a local day (`total`), and what one
/// item's sessions may spend in all (`item`), by the ledger herd reads from their transcripts
/// and what its own calls report. At `warn_percent` of a daily budget herd tells the owner; at
/// all of it a start of new work there drops to `suggest` until local midnight. An item past
/// its budget is held, as a breaker holds it. It only takes away, so a new or lower number
/// tightens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetCfg {
    /// The share of a daily budget, in percent, at which herd warns; 1 to 100.
    #[serde(default = "d_80")]
    pub warn_percent: u32,
    /// US dollars a day per lane, by the lane's name.
    #[serde(default)]
    pub lanes: BTreeMap<String, Usd>,
    /// US dollars a day for everything herd counts: every lane, items in no lane, sessions
    /// with no item and herd's own calls. None: no total.
    #[serde(default)]
    pub total: Option<Usd>,
    /// US dollars one item's sessions may spend in all, on any day. None: no item budget.
    #[serde(default)]
    pub item: Option<Usd>,
}

fn d_80() -> u32 {
    80
}

/// The most dollars a budget may hold.
pub const BUDGET_MAX_USD: f64 = 10_000.0;

impl BudgetCfg {
    /// The budget of one lane, if it has one.
    pub fn lane(&self, name: &str) -> Option<Usd> {
        self.lanes.get(name).copied()
    }

    /// The spend at which herd warns about a budget.
    pub fn warn_at(&self, budget: Usd) -> Usd {
        Usd(budget.micros().saturating_mul(u64::from(self.warn_percent)) / 100)
    }
}

/// `[grades]` (profile.md section 3, "`[grades]`"): the bar each lane's grades are held to,
/// over its last [`GRADE_WINDOW`] runs. A lane that has at least `runs` runs is graded: it
/// meets the bar when independent review passed more than `pass` percent of them, fewer than
/// `false_positives` percent were false positives and fewer than `overrides` percent had an
/// override of the owner's. A switched lane below the bar loses its switch; a lane that meets
/// it gets one card. `audit` holds herd's own `pr.merge` in a lane at `click` until that many
/// of the lane's items are done. A missing key is Pulumi's bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GradesCfg {
    /// How many runs a lane needs before herd grades it; 1 to [`GRADE_WINDOW`].
    #[serde(default = "d_20")]
    pub runs: u32,
    /// Independent review must pass more than this percent of the runs; 0 to 99.
    #[serde(default = "d_90")]
    pub pass: u32,
    /// Fewer than this percent of the runs may be false positives; 1 to 100.
    #[serde(default = "d_5")]
    pub false_positives: u32,
    /// Fewer than this percent of the runs may have an override; 1 to 100.
    #[serde(default = "d_10")]
    pub overrides: u32,
    /// How many of a lane's items must be done before herd's own `pr.merge` may run there
    /// above `click`; 0: no such hold.
    #[serde(default = "d_50")]
    pub audit: u32,
}

/// How many of a lane's latest runs its grades cover.
pub const GRADE_WINDOW: usize = 30;

fn d_90() -> u32 {
    90
}
fn d_5() -> u32 {
    5
}
fn d_10() -> u32 {
    10
}
fn d_50() -> u32 {
    50
}

impl Default for GradesCfg {
    /// Pulumi's bar: 20 runs, more than 90% pass, fewer than 5% false positives and 10%
    /// overrides, and herd's merges in a lane wait for the owner until 50 of its items are
    /// done.
    fn default() -> Self {
        GradesCfg {
            runs: d_20(),
            pass: d_90(),
            false_positives: d_5(),
            overrides: d_10(),
            audit: d_50(),
        }
    }
}

/// What herd counted over a lane's window of runs (profile.md section 3, "`[grades]`").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GradeCounts {
    /// Runs in the window, at most [`GRADE_WINDOW`].
    pub runs: u32,
    /// Runs whose first counted verdict from a reviewer was `merge`.
    pub passed: u32,
    /// Runs where the owner gave a counted `fix` for a head a reviewer had passed.
    pub false_positives: u32,
    /// Runs with an override of the owner's.
    pub overrides: u32,
    /// Runs whose merged pull request a commit on its base branch reverted. Each is one of
    /// `false_positives` too.
    pub reverts: u32,
}

/// Where a lane stands against the bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GradeStanding {
    /// Fewer runs than the bar asks: herd does not grade the lane yet.
    Few,
    /// Every measure clears the bar.
    Meets,
    /// At least one measure falls short; each sentence says which.
    Below(Vec<String>),
}

impl GradeStanding {
    /// `few`, `meets` or `below`.
    pub fn as_str(&self) -> &'static str {
        match self {
            GradeStanding::Few => "few",
            GradeStanding::Meets => "meets",
            GradeStanding::Below(_) => "below",
        }
    }
}

/// How many of the false positives were reverts, for the grades' sentences: ", 1 reverted"
/// after the share; empty for none.
pub fn reverted_words(reverts: u32) -> String {
    if reverts == 0 {
        String::new()
    } else {
        format!(", {reverts} reverted")
    }
}

/// A share in whole percent, rounded down, for the sentences only: the bar compares counts.
pub fn percent(n: u32, of: u32) -> u32 {
    (n * 100).checked_div(of).unwrap_or(0)
}

impl GradesCfg {
    /// Where `c` stands against this bar. The comparisons are on the counts, so 90% of 20
    /// runs (18) does not pass "more than 90".
    pub fn judge(&self, c: &GradeCounts) -> GradeStanding {
        if c.runs == 0 || c.runs < self.runs {
            return GradeStanding::Few;
        }
        let mut short = Vec::new();
        if c.passed * 100 <= self.pass * c.runs {
            short.push(format!(
                "independent review passed {} of {} runs ({}%), not more than the {}% the bar asks",
                c.passed,
                c.runs,
                percent(c.passed, c.runs),
                self.pass
            ));
        }
        if c.false_positives * 100 >= self.false_positives * c.runs {
            short.push(format!(
                "{} of {} runs were false positives ({}%{}), not fewer than {}%",
                c.false_positives,
                c.runs,
                percent(c.false_positives, c.runs),
                reverted_words(c.reverts),
                self.false_positives
            ));
        }
        if c.overrides * 100 >= self.overrides * c.runs {
            short.push(format!(
                "you overrode {} of {} runs ({}%), not fewer than {}%",
                c.overrides,
                c.runs,
                percent(c.overrides, c.runs),
                self.overrides
            ));
        }
        if short.is_empty() {
            GradeStanding::Meets
        } else {
            GradeStanding::Below(short)
        }
    }
}

/// `[presets]` (profile.md section 3, "Presets"): the owner's named sets of lights, by name.
/// `today` (every lane Lit) is herd's own and never written. A preset raises nothing by
/// itself: applying one is a `lane.switch`, the owner's click like any switch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PresetsCfg(pub BTreeMap<String, PresetCfg>);

impl PresetsCfg {
    /// No preset written.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// One preset: the light of each lane it names (a lane it doesn't name is Lit), and how long
/// the switches it makes last, when it says. Written as a table with `lights` and `until` or
/// `for`, or as the lights alone (`night = { docs = "dark" }`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PresetCfg {
    /// Lane name to its light.
    pub lights: BTreeMap<String, LaneLight>,
    /// The switches end the next time the local clock shows this time, `HH:MM`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// The switches last this long: `90m`, `8h`, `1d`.
    #[serde(rename = "for", skip_serializing_if = "Option::is_none")]
    pub for_: Option<String>,
}

/// How long a preset's switches last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetLength {
    /// Until the next time the local clock shows this minute of the day.
    Until(u32),
    /// This many milliseconds.
    For(i64),
}

impl PresetCfg {
    /// Its length, when it has one that reads.
    pub fn length(&self) -> Option<PresetLength> {
        match (&self.until, &self.for_) {
            (Some(u), None) => crate::schedule::hhmm_minutes(u).map(PresetLength::Until),
            (None, Some(f)) => crate::schedule::interval_ms(f).map(PresetLength::For),
            _ => None,
        }
    }
}

/// The table form of a preset.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetTable {
    lights: BTreeMap<String, LaneLight>,
    #[serde(default)]
    until: Option<String>,
    #[serde(default, rename = "for")]
    for_: Option<String>,
}

impl<'de> Deserialize<'de> for PresetCfg {
    /// A table with `lights` is the table form; any other table is the lights alone.
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let t = toml::Table::deserialize(d)?;
        if t.get("lights").is_some_and(toml::Value::is_table) {
            let p = PresetTable::deserialize(toml::Value::Table(t)).map_err(D::Error::custom)?;
            return Ok(PresetCfg {
                lights: p.lights,
                until: p.until,
                for_: p.for_,
            });
        }
        let lights = BTreeMap::<String, LaneLight>::deserialize(toml::Value::Table(t))
            .map_err(D::Error::custom)?;
        Ok(PresetCfg {
            lights,
            until: None,
            for_: None,
        })
    }
}

/// A lane's `schedule` (profile.md section 3, "Schedules"): on each of `days`, at `from`, the
/// lane opens by itself at `light` until `until`, in `timezone` (the machine's when left out).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleCfg {
    /// The days it opens on: `mon` … `sun`.
    pub days: Vec<String>,
    /// When it opens, `HH:MM`.
    pub from: String,
    /// When it closes, `HH:MM`; at or before `from` means the next day.
    pub until: String,
    /// `dim` or `dark`.
    pub light: Light,
    /// An IANA time zone name, such as `Europe/Paris`; none: the machine's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
}

impl ScheduleCfg {
    /// When it opens: the minute of the day and the days (Monday first). `None` for a
    /// schedule that doesn't validate.
    pub fn opens(&self) -> Option<(u32, [bool; 7])> {
        let minute = crate::schedule::hhmm_minutes(&self.from)?;
        let mut days = [false; 7];
        for d in &self.days {
            days[crate::schedule::DAYS.iter().position(|x| x == d)?] = true;
        }
        days.iter().any(|d| *d).then_some((minute, days))
    }

    /// How long each opening lasts, in minutes: from `from` to the next `until`.
    pub fn minutes(&self) -> Option<u32> {
        let from = crate::schedule::hhmm_minutes(&self.from)?;
        let until = crate::schedule::hhmm_minutes(&self.until)?;
        Some(match until > from {
            true => until - from,
            false => until + 24 * 60 - from,
        })
    }
}

/// One `[[lane]]`: a named set of work, and what each light may raise there (profile.md
/// section 3, "Lanes"). A lane changes nothing until the owner switches it: the tables bound
/// what a lane grant raises, as `[away]` bounds an away window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaneCfg {
    /// Required, unique: `[a-z0-9][a-z0-9-]{0,31}`.
    pub name: String,
    /// Which items are in the lane; absent: every item.
    #[serde(default, rename = "match", skip_serializing_if = "LaneMatch::is_all")]
    pub match_: LaneMatch,
    /// What Dim raises here: kind to `click` or `auto`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dim: BTreeMap<CommandKind, Level>,
    /// What Dark raises here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dark: BTreeMap<CommandKind, Level>,
    /// The longest a switch of this lane may stay on.
    pub max_hours: u32,
    /// The highest `risk:N` label of an item's pull request this lane's switch still takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_risk: Option<u32>,
    /// The highest `complexity:N` label it still takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_complexity: Option<u32>,
    /// The most files an item's pull request may change for this lane's switch to take it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_files: Option<u32>,
    /// The most lines it may change, added and deleted together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lines: Option<u32>,
    /// Shadow: while the lane is not dark, each command about one of its items records what
    /// the dark light would have given it. It never changes what herd does.
    #[serde(default, skip_serializing_if = "is_false")]
    pub shadow: bool,
    /// Whether a start of one of its items while the lane is dim or dark runs in the
    /// harness's sandbox (profile.md section 5, "Sandbox"). On unless the lane says
    /// `sandbox = false`; turning it off waits for the owner, turning it on applies at once.
    #[serde(default = "d_true", skip_serializing_if = "is_true")]
    pub sandbox: bool,
    /// When the lane opens by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<ScheduleCfg>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_true(b: &bool) -> bool {
    *b
}

fn d_true() -> bool {
    true
}

impl LaneCfg {
    /// The table of one light.
    pub fn table(&self, light: Light) -> &BTreeMap<CommandKind, Level> {
        match light {
            Light::Dim => &self.dim,
            Light::Dark => &self.dark,
        }
    }

    /// The bands this lane sets, `(what, bound)`: `risk` and `complexity` read labels,
    /// `files` and `lines` the size of the change.
    pub fn bands(&self) -> impl Iterator<Item = (&'static str, u32)> {
        [
            ("risk", self.max_risk),
            ("complexity", self.max_complexity),
            ("files", self.max_files),
            ("lines", self.max_lines),
        ]
        .into_iter()
        .filter_map(|(k, n)| n.map(|n| (k, n)))
    }

    /// Why an item of this lane is outside its band and stays Lit, or `None`. A lane with a
    /// band takes an item whose pull request herd read with no label above a bound on labels
    /// (a pull request without a label of that kind changes nothing) and no more files or
    /// lines than a bound on size: no pull request, or labels or a size not read keep the
    /// item Lit.
    pub fn outside_band(&self, item: &LaneItem<'_>, labels: &BandLabelsCfg) -> Option<String> {
        self.bands()
            .find_map(|(what, max)| self.reading(what, max, item.pr, labels))
            .map(|o| o.why)
    }

    /// Why the pull request `pr` drops an item of this lane to Lit for good, or `None`: a
    /// label read above a bound, or more files or lines than one. herd holds the item for
    /// it (source `band`) until the owner clears it. A label or a size herd hasn't read
    /// keeps the item Lit only while it stays unread ([`LaneCfg::outside_band`]).
    pub fn over_band(&self, pr: &crate::paths::LanePr, labels: &BandLabelsCfg) -> Option<String> {
        self.bands()
            .filter_map(|(what, max)| self.reading(what, max, Some(pr), labels))
            .find(|o| o.over)
            .map(|o| o.why)
    }

    /// Where `pr` stands against one band: `None` inside it.
    fn reading(
        &self,
        what: &str,
        max: u32,
        pr: Option<&crate::paths::LanePr>,
        labels: &BandLabelsCfg,
    ) -> Option<Outside> {
        let lane = &self.name;
        let prefix = match what {
            "risk" => Some(labels.risk.as_str()),
            "complexity" => Some(labels.complexity.as_str()),
            _ => None,
        };
        let bound = match prefix {
            Some(_) => format!("{what} up to {max}"),
            None => format!("up to {max} changed {what}"),
        };
        let Some(p) = pr else {
            return Some(Outside::unread(format!(
                "lane {lane} takes {bound}, and herd has read no pull request of the item"
            )));
        };
        let n = match prefix {
            Some(prefix) => match (&p.labels, p.band(prefix)) {
                (None, _) => {
                    return Some(Outside::unread(format!(
                        "lane {lane} takes {bound}, and herd has not read the labels of {}",
                        p.name
                    )))
                }
                // No label of this kind: the band says nothing about the pull request, and
                // the lane's switch reaches it as it would without the bound.
                (Some(_), None) => return None,
                (Some(_), Some(n)) => u64::from(n),
            },
            None => match if what == "files" {
                p.changed_files()
            } else {
                p.lines
            } {
                None => {
                    return Some(Outside::unread(format!(
                        "lane {lane} takes {bound}, and herd has not read how many {what} {} \
                         changes",
                        p.name
                    )))
                }
                Some(n) => n,
            },
        };
        if n <= u64::from(max) {
            return None;
        }
        Some(Outside {
            why: match prefix {
                Some(prefix) => format!(
                    "{} is labelled {prefix}{n}, above the {max} lane {lane} takes",
                    p.name
                ),
                None => format!(
                    "{} changes {n} {what} at {}, more than the {max} lane {lane} takes",
                    p.name,
                    p.short_head()
                ),
            },
            over: true,
        })
    }
}

/// Why an item is outside its lane's band ([`LaneCfg::outside_band`]).
struct Outside {
    why: String,
    /// herd read the pull request past the band: the drop is for good.
    over: bool,
}

impl Outside {
    fn unread(why: String) -> Outside {
        Outside { why, over: false }
    }
}

/// `[band_labels]` (profile.md section 3, "Bands"): the label prefixes a lane's `max_risk` and
/// `max_complexity` read. A label is the prefix then a number, as `risk:30`. Nothing is
/// compiled in but these defaults.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct BandLabelsCfg {
    /// The prefix of the labels `max_risk` reads; `risk:` by default.
    pub risk: String,
    /// The prefix of the labels `max_complexity` reads; `complexity:` by default.
    pub complexity: String,
}

impl Default for BandLabelsCfg {
    fn default() -> Self {
        BandLabelsCfg {
            risk: "risk:".into(),
            complexity: "complexity:".into(),
        }
    }
}

impl BandLabelsCfg {
    /// The defaults, as an untouched profile has them.
    pub fn is_default(&self) -> bool {
        *self == BandLabelsCfg::default()
    }
}

/// `match` of a lane: every key given must fit; none given fits every item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LaneMatch {
    /// Only items of this repository, `owner/name`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Only items of this plan.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Only items of this kind: `pr`, `direct`, `research` or `task`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Only items whose pull request changes at least one file at its head, and only files
    /// one of these globs matches ([`crate::paths::glob_matches`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
}

impl LaneMatch {
    /// No key: the lane covers everything.
    pub fn is_all(&self) -> bool {
        self.repo.is_none() && self.plan.is_none() && self.kind.is_none() && self.paths.is_none()
    }

    /// Whether the item is in a lane with this match. `paths` fits only an item whose pull
    /// request herd read with every file it changes: one whose files herd doesn't know is
    /// in no lane that matches on paths.
    pub fn fits(&self, item: &LaneItem<'_>) -> bool {
        self.repo.as_deref().is_none_or(|r| item.repo == Some(r))
            && self.plan.as_deref().is_none_or(|p| item.plan == p)
            && self
                .kind
                .as_deref()
                .is_none_or(|k| DoneRule::from_input_kind(k) == Ok(item.done_rule))
            && self.paths.as_deref().is_none_or(|globs| {
                item.pr.and_then(|p| p.all_files()).is_some_and(|files| {
                    !files.is_empty()
                        && files
                            .iter()
                            .all(|f| crate::paths::first_match(globs, f).is_some())
                })
            })
    }
}

/// An item as the lanes see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaneItem<'a> {
    /// The item's plan.
    pub plan: &'a str,
    /// The item's repository, `owner/name`.
    pub repo: Option<&'a str>,
    /// The item's kind, as its done rule.
    pub done_rule: DoneRule,
    /// The holds that force the item Lit. While it has one, no lane grant applies to it.
    pub holds: &'a [herd_protocol::types::Hold],
    /// The item's holds could not be read. It then counts as forced Lit, with no hold to
    /// show.
    pub holds_unread: bool,
    /// The item's pull request as herd last read it; `None`: it records none, or herd has
    /// read none. Lanes match its files (`match.paths`) and bound its labels (the bands).
    pub pr: Option<&'a crate::paths::LanePr>,
}

impl LaneItem<'_> {
    /// Whether the item is forced Lit: it has a hold, or its holds could not be read.
    pub fn forced_lit(&self) -> bool {
        !self.holds.is_empty() || self.holds_unread
    }
}

/// `[dispatch]`. The table itself is the switch for filing: herdd files `dispatch.next` only
/// while the approved `policy.toml` has it ([`PolicyToml::dispatch`]). `max_workers` is the
/// switch for starting: herd starts an item by itself (a `dispatch.next` that runs at `auto`)
/// only when the table sets it to 1 or more ([`DispatchCfg::starts`]); without it every
/// `dispatch.next` herd files is a card.
///
/// Both keys also say how many workers may run at once before `dispatch.next` waits. A worker
/// counts while its session is `starting` or `live` and its item is neither `done` nor
/// `closed`, whoever started it. Past a limit herd files no `dispatch.next` and runs none; it
/// does when a worker ends or its item finishes. `session.start` is not held by it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DispatchCfg {
    /// Workers at once across every plan. 0 (or no key): herd starts no item by itself, and
    /// nothing is held by this key.
    pub max_workers: u32,
    /// Workers at once in one plan; 0 = no limit in one plan. It only narrows `max_workers`:
    /// alone it lets herd start nothing by itself.
    pub max_workers_per_plan: u32,
}

impl DispatchCfg {
    /// A limit as the number it holds: `None` for 0, no limit.
    pub fn limit(n: u32) -> Option<u32> {
        (n > 0).then_some(n)
    }

    /// Whether herd may start an item by itself: `max_workers` is 1 or more. `decide()` caps
    /// every `dispatch.next` but the owner's own at `click` otherwise.
    pub fn starts(self) -> bool {
        self.max_workers >= 1
    }
}

/// `[cleanup]`. The table is the switch: herdd closes the sessions that are safe to close and
/// removes their worktrees only while the approved `policy.toml` has it. The levels of
/// `close.done` and `worktree.remove` say what each act does. Before herd removes a worktree
/// it keeps a rescue of it (profile.md section 3, "Rescues"): a ref to its head in the
/// repository and a copy of its ignored files under `state/rescue/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CleanupCfg {
    /// Days herd keeps a rescue (1 to 3650); past them it drops the ref and the folder.
    pub rescue_days: u32,
    /// The most of a worktree's ignored files herd copies, in megabytes (0 to 4096); the
    /// smallest files go first, and the rest are listed in `left-out.txt`.
    pub rescue_max_mb: u32,
}

impl Default for CleanupCfg {
    fn default() -> Self {
        CleanupCfg {
            rescue_days: 30,
            rescue_max_mb: 64,
        }
    }
}

/// `[reviews]` (profile.md section 3, "`[reviews]`"). The table is the switch: herdd files
/// `review.start` only while the approved `policy.toml` has it ([`PolicyToml::reviews`]).
/// `rounds` is how many reviewers herd starts for one item; past it herd files none and tells
/// the owner. It only takes away, so a lower number tightens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ReviewsCfg {
    /// Reviewers herd starts for one item, one per head; 1 or more.
    pub rounds: u32,
}

impl Default for ReviewsCfg {
    fn default() -> Self {
        ReviewsCfg { rounds: 2 }
    }
}

/// `[hand_back]` (profile.md section 3, "`[hand_back]`"; wire.md section 8, "Take over and
/// hand back"): what herd does, after the owner hands a session back, with its own acts it
/// parked while the owner held it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HandBackCfg {
    /// `cards`, `type` or `drop`; `cards` by default.
    pub parked: HandBackParked,
}

impl HandBackCfg {
    fn is_default(&self) -> bool {
        *self == HandBackCfg::default()
    }
}

/// What a hand back does with each act herd parked, once the owner's note (if any) is typed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HandBackParked {
    /// Nothing is filed again: the owner's note is all the session gets.
    Drop,
    /// herd files each again as a card that waits for the owner's click, whatever its level
    /// says; nothing is typed after the note by itself.
    #[default]
    Cards,
    /// herd files each again at its level, so one at `auto` is typed after the note by
    /// itself. The loosest: changing to it waits for the owner.
    Type,
}

impl HandBackParked {
    /// The name `policy.toml` writes.
    pub fn as_str(self) -> &'static str {
        match self {
            HandBackParked::Drop => "drop",
            HandBackParked::Cards => "cards",
            HandBackParked::Type => "type",
        }
    }
}

// -------------------------------------------------------------------------------- rules.toml

/// `rules.toml` (profile.md section 6). Parsed and validated; never fired in the skeleton.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RulesToml {
    /// Must be 0.
    pub schema: u32,
    /// `[[rule]]` entries.
    #[serde(default)]
    pub rule: Vec<RuleCfg>,
    /// `[judge]`: the program herd asks before it nudges a worker to continue.
    #[serde(default)]
    pub judge: Option<JudgeCfg>,
    /// `[supervisor]`: the program herd wakes on a signal worth the owner's attention.
    #[serde(default)]
    pub supervisor: Option<SupervisorCfg>,
}

/// `[judge]` (profile.md section 6, "The judge"). Its program runs as a command rule's does
/// (C1, C2, C4).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JudgeCfg {
    /// An array, `argv[0]` absolute (C1).
    pub argv: Vec<String>,
    /// Seconds before the program is killed; [`JUDGE_TIMEOUT_S`] when not set.
    #[serde(default)]
    pub timeout_s: Option<u64>,
}

/// The judge's timeout without `timeout_s`.
pub const JUDGE_TIMEOUT_S: u64 = 30;

/// The longest `timeout_s` a judge may have.
pub const JUDGE_TIMEOUT_MAX_S: u64 = 600;

/// `[supervisor]` (profile.md section 6, "The supervisor"). Its program runs as the judge's
/// does, once per wake, and the budget bounds how often herd wakes it in a day.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupervisorCfg {
    /// An array, `argv[0]` absolute (C1).
    pub argv: Vec<String>,
    /// Seconds before the program is killed; [`SUPERVISOR_TIMEOUT_S`] when not set.
    #[serde(default)]
    pub timeout_s: Option<u64>,
    /// US dollars a day; past it herd wakes the supervisor no more that day.
    /// [`SUPERVISOR_BUDGET_USD`] when not set.
    #[serde(default)]
    pub budget_usd: Option<f64>,
    /// Wakes a day; past it herd wakes the supervisor no more that day.
    /// [`SUPERVISOR_MAX_WAKES`] when not set.
    #[serde(default)]
    pub max_wakes: Option<u32>,
    /// Cards it may post in any hour; at it herd wakes it no more until an hour after the
    /// oldest of them. [`SUPERVISOR_MAX_TELLS`] when not set.
    #[serde(default)]
    pub max_tells_per_hour: Option<u32>,
    /// The signals that wake it beside the four it always has ([`SUPERVISOR_WAKE_ON`]):
    /// none when not set.
    #[serde(default)]
    pub wake_on: Vec<String>,
}

impl SupervisorCfg {
    /// The daily budget in US dollars.
    pub fn budget(&self) -> f64 {
        self.budget_usd.unwrap_or(SUPERVISOR_BUDGET_USD)
    }

    /// The most wakes a day.
    pub fn wakes(&self) -> u32 {
        self.max_wakes.unwrap_or(SUPERVISOR_MAX_WAKES)
    }

    /// Seconds before the program is killed.
    pub fn timeout(&self) -> u64 {
        self.timeout_s.unwrap_or(SUPERVISOR_TIMEOUT_S)
    }

    /// The most cards in any hour.
    pub fn tells(&self) -> u32 {
        self.max_tells_per_hour.unwrap_or(SUPERVISOR_MAX_TELLS)
    }

    /// Whether `signal`, one of [`SUPERVISOR_WAKE_ON`], wakes it.
    pub fn wakes_on(&self, signal: &str) -> bool {
        self.wake_on.iter().any(|s| s == signal)
    }
}

/// The supervisor's cards an hour without `max_tells_per_hour`.
pub const SUPERVISOR_MAX_TELLS: u32 = 6;

/// The highest `max_tells_per_hour` a profile may set.
pub const SUPERVISOR_TELLS_MAX: u32 = 60;

/// The signals `wake_on` may name: a session that finished a turn and rests, and the judge's
/// `blocked`. Neither wakes the supervisor unless named.
pub const SUPERVISOR_WAKE_ON: [&str; 2] = ["turn_done", "judge_blocked"];

/// The supervisor's timeout without `timeout_s`.
pub const SUPERVISOR_TIMEOUT_S: u64 = 60;

/// The supervisor's daily budget without `budget_usd`.
pub const SUPERVISOR_BUDGET_USD: f64 = 2.0;

/// The supervisor's wakes a day without `max_wakes`.
pub const SUPERVISOR_MAX_WAKES: u32 = 40;

/// The highest `budget_usd` a profile may set.
pub const SUPERVISOR_BUDGET_MAX_USD: f64 = 100.0;

/// The highest `max_wakes` a profile may set.
pub const SUPERVISOR_WAKES_MAX: u32 = 1000;

/// One `[[rule]]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleCfg {
    /// Required, unique: `[a-z0-9-]+`.
    pub id: String,
    /// An event kind in `events.read`'s `kinds` syntax (a trailing `.*` matches a prefix).
    #[serde(default)]
    pub on: Option<String>,
    /// An interval: `<n>s`, `<n>m`, `<n>h` or `<n>d`.
    #[serde(default)]
    pub every: Option<String>,
    /// A local time `HH:MM`, with `days`.
    #[serde(default)]
    pub at: Option<String>,
    /// `mon` … `sun`, with `at`.
    #[serde(default)]
    pub days: Vec<String>,
    /// With `on` only: equality on the event's `plan`, `item`, `session` or `repo`.
    #[serde(default, rename = "where")]
    pub where_: Option<BTreeMap<String, String>>,
    /// An act kind with its params (`kind` plus the kind's params).
    #[serde(default, rename = "do")]
    pub do_: Option<toml::Table>,
    /// A command: an array, `argv[0]` absolute (C1).
    #[serde(default)]
    pub argv: Option<Vec<String>>,
    /// Fires once, then is spent.
    #[serde(default)]
    pub once: bool,
    /// RFC 3339; required with `once`.
    #[serde(default)]
    pub expires: Option<String>,
    /// For an `on` rule: `<n>/<s|m|h|d>`.
    #[serde(default)]
    pub rate: Option<String>,
    /// For an `argv` rule.
    #[serde(default)]
    pub timeout_s: Option<u64>,
}

impl RuleCfg {
    /// The act kind of a `do` rule.
    pub fn do_kind(&self) -> Option<CommandKind> {
        self.do_
            .as_ref()
            .and_then(|t| t.get("kind"))
            .and_then(toml::Value::as_str)
            .and_then(|k| CommandKind::parse(k).ok())
    }
}

// --------------------------------------------------------------------------------- parsing

/// Parses and validates `profile.toml`.
pub fn parse_profile(text: &str) -> Result<ProfileToml, Vec<ProfileError>> {
    let p: ProfileToml = from_toml("profile.toml", text)?;
    let errors = validate_profile(&p);
    if errors.is_empty() {
        Ok(p)
    } else {
        Err(errors)
    }
}

/// Parses and validates `policy.toml`.
pub fn parse_policy(text: &str) -> Result<PolicyToml, Vec<ProfileError>> {
    let p: PolicyToml = from_toml("policy.toml", text)?;
    let errors = validate_policy(&p);
    if errors.is_empty() {
        Ok(p)
    } else {
        Err(errors)
    }
}

/// Parses and validates `rules.toml` (C1 to C6 as far as they need no I/O).
pub fn parse_rules(text: &str) -> Result<RulesToml, Vec<ProfileError>> {
    let r: RulesToml = from_toml("rules.toml", text)?;
    let errors = validate_rules(&r);
    if errors.is_empty() {
        Ok(r)
    } else {
        Err(errors)
    }
}

/// Deserializes one file, turning the parser's error into a [`ProfileError`] with the key
/// and a suggestion.
pub(crate) fn from_toml<T: serde::de::DeserializeOwned>(
    file: &str,
    text: &str,
) -> Result<T, Vec<ProfileError>> {
    toml::from_str::<T>(text).map_err(|e| vec![toml_error(file, text, &e)])
}

fn header_name(line: &str) -> Option<String> {
    let rest = line.trim().strip_prefix('[')?.trim_start_matches('[');
    let end = rest.find(']')?;
    let name: String = rest[..end].chars().filter(|c| *c != ' ').collect();
    Some(name.replace('"', ""))
}

/// The key part of a `key = value` line, quotes taken off; None for any other line.
fn line_key(line: &str) -> Option<String> {
    let t = line.trim_start();
    if t.starts_with('#') || t.starts_with('[') {
        return None;
    }
    let (k, _) = t.split_once('=')?;
    let k: String = k
        .trim()
        .chars()
        .filter(|c| *c != '"' && *c != '\'')
        .collect();
    (!k.is_empty()).then_some(k)
}

/// The 1-based line that sets the dotted `key` (as [`ProfileError::key`] names it) in a TOML
/// `text`, when it can be found: the table part is matched against the headers, the rest
/// against the keys of that table (a quoted key such as `"nudge.ci"` may hold dots, and an
/// inline table counts as its key's line). A best effort for showing where a problem is.
pub fn key_line(text: &str, key: &str) -> Option<u32> {
    // Split at the dots outside quotes; a quoted part keeps its dots, without the quotes.
    let mut parts: Vec<String> = vec![String::new()];
    let mut quoted = false;
    for c in key.chars() {
        match c {
            '"' => quoted = !quoted,
            '.' if !quoted => parts.push(String::new()),
            c => parts.last_mut().map(|p| p.push(c)).unwrap_or(()),
        }
    }
    let key = parts.join(".");
    let lines: Vec<&str> = text.lines().collect();
    for split in (0..parts.len()).rev() {
        let table = parts[..split].join(".");
        let leaf = parts[split..].join(".");
        let mut current = String::new();
        // The same table as an entry of an array of tables: `lane[1]` is the second
        // `[[lane]]` header.
        let mut indexed = String::new();
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        for (i, line) in lines.iter().enumerate() {
            if line.trim_start().starts_with('[') {
                if let Some(h) = header_name(line) {
                    let n = seen.entry(h.clone()).or_insert(0);
                    indexed = format!("{h}[{n}]");
                    *n += 1;
                    current = h;
                    if current == key || indexed == key {
                        return u32::try_from(i + 1).ok();
                    }
                }
                continue;
            }
            if current != table && indexed != table {
                continue;
            }
            if let Some(k) = line_key(line) {
                if k == leaf || leaf.starts_with(&format!("{k}.")) {
                    return u32::try_from(i + 1).ok();
                }
            }
        }
    }
    None
}

/// The dotted table in force at byte `at` of `text`: the header line `at` lies on (up to
/// `at`, or all of it when `at` is the header's start), else the last header before it plus
/// the key of an inline table `at` lies in.
fn table_at(text: &str, at: usize) -> Option<String> {
    let at = at.min(text.len());
    let head = text.get(..at)?;
    let ls = head.rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[ls..].find('\n').map_or(text.len(), |i| ls + i);
    let line = &text[ls..line_end];
    let before = &text[ls..at];
    if line.trim_start().starts_with('[') {
        let partial: String = before
            .chars()
            .filter(|c| !matches!(c, '[' | ' ' | '"'))
            .collect();
        let partial = partial.trim_end_matches('.');
        return if partial.is_empty() {
            header_name(line)
        } else {
            Some(partial.to_string())
        };
    }
    let base = text[..ls].lines().rev().find_map(header_name);
    let opens = before.matches('{').count();
    let closes = before.matches('}').count();
    let inline = if opens > closes {
        before.rfind('{').and_then(|i| {
            before[..i]
                .trim_end()
                .trim_end_matches('=')
                .trim_end()
                .rsplit([' ', ',', '{', '\t'])
                .next()
                .filter(|k| !k.is_empty())
                .map(|k| k.trim_matches('"').to_string())
        })
    } else {
        None
    };
    match (base, inline) {
        (Some(b), Some(i)) => Some(format!("{b}.{i}")),
        (b, i) => b.or(i),
    }
}

fn backticked(s: &str) -> Vec<&str> {
    s.split('`').skip(1).step_by(2).collect()
}

/// The 1-based line byte `at` of `text` lies on.
pub fn line_at(text: &str, at: usize) -> u32 {
    let at = at.min(text.len());
    let head = text.get(..at).unwrap_or(text);
    u32::try_from(head.matches('\n').count() + 1).unwrap_or(u32::MAX)
}

/// A [`ProfileError`] from the TOML parser's error, on the line the parser points at.
fn toml_error(file: &str, text: &str, e: &toml::de::Error) -> ProfileError {
    let mut err = toml_error_named(file, text, e);
    err.line = e.span().map(|s| line_at(text, s.start));
    err
}

/// A [`ProfileError`] from the TOML parser's error: names the key and suggests a close one.
fn toml_error_named(file: &str, text: &str, e: &toml::de::Error) -> ProfileError {
    let msg = e.message().trim().to_string();
    let table = e.span().and_then(|s| table_at(text, s.start));
    let join = |k: &str| match &table {
        Some(t) if !t.is_empty() => format!("{t}.{k}"),
        _ => k.to_string(),
    };
    if msg.starts_with("unknown field") || msg.starts_with("unknown variant") {
        let names = backticked(&msg);
        if let Some((given, expected)) = names.split_first() {
            let key = if msg.starts_with("unknown field") {
                join(given)
            } else {
                table.clone().unwrap_or_default()
            };
            let mut err = ProfileError::new(
                file,
                Some(key.as_str()).filter(|k| !k.is_empty()),
                msg.clone(),
            );
            if let Some(s) = closest(given, expected.iter().copied()) {
                err = err.suggest(s);
            }
            return err;
        }
    }
    if let Some(missing) = msg.strip_prefix("missing field ") {
        let k = missing.trim_matches('`');
        return ProfileError::new(
            file,
            Some(&join(k)),
            format!("required key `{k}` is missing"),
        );
    }
    // Values of the open sets: "invalid command kind: \"sesion.start\"".
    if let Some(rest) = msg.strip_prefix("invalid ") {
        if let Some((what, value)) = rest.split_once(": ") {
            let value = value.trim_matches('"');
            let set: Vec<&str> = match what {
                "command kind" => CommandKind::ALL.iter().map(|k| k.as_str()).collect(),
                "level" => Level::ALL.iter().map(|k| k.as_str()).collect(),
                "role" => Role::ALL.iter().map(|k| k.as_str()).collect(),
                "permission mode" => PermMode::ALL.iter().map(|k| k.as_str()).collect(),
                "blocked kind" => herd_protocol::BlockedKind::ALL
                    .iter()
                    .map(|k| k.as_str())
                    .collect(),
                _ => Vec::new(),
            };
            let mut err = ProfileError::new(file, table.as_deref(), msg.clone());
            if let Some(s) = closest(value, set.into_iter()) {
                err = err.suggest(s);
            }
            return err;
        }
    }
    ProfileError::new(file, table.as_deref().filter(|t| !t.is_empty()), msg)
}

/// Edit distance between two short strings.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != *cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// The candidate closest to `given`, when it is close enough to be a typo.
pub fn closest<'a>(given: &str, candidates: impl Iterator<Item = &'a str>) -> Option<String> {
    let limit = (given.chars().count() / 3).max(2);
    candidates
        .map(|c| (distance(given, c), c))
        .filter(|(d, _)| *d <= limit)
        .min_by_key(|(d, _)| *d)
        .map(|(_, c)| c.to_string())
}

// ------------------------------------------------------------------------------ validation

/// Why a path value is refused, if it is: `"`, `\`, a control character (harness.md
/// section 2), or not absolute when `absolute`.
pub fn path_problem(value: &str, absolute: bool) -> Option<String> {
    if let Some(c) = value
        .chars()
        .find(|c| *c == '"' || *c == '\\' || c.is_control())
    {
        return Some(format!(
            "the path holds {c:?}; paths may not hold '\"', '\\' or control characters"
        ));
    }
    if absolute && !value.starts_with('/') {
        return Some("the path must be absolute".into());
    }
    None
}

fn check_schema(file: &str, schema: u32, out: &mut Vec<ProfileError>) {
    if schema != SCHEMA {
        out.push(ProfileError::new(
            file,
            Some("schema"),
            format!("schema {schema} is not the schema this herd reads ({SCHEMA})"),
        ));
    }
}

fn check_path(file: &str, key: &str, v: &str, required: bool, out: &mut Vec<ProfileError>) {
    if v.is_empty() {
        if required {
            out.push(ProfileError::new(file, Some(key), "required path is empty"));
        }
        return;
    }
    if let Some(p) = path_problem(v, true) {
        out.push(ProfileError::new(file, Some(key), p));
    }
}

fn check_one_of(file: &str, key: &str, v: &str, set: &[&str], out: &mut Vec<ProfileError>) {
    if !set.contains(&v) {
        let mut e = ProfileError::new(
            file,
            Some(key),
            format!("{v:?} is not one of {}", set.join(", ")),
        );
        if let Some(s) = closest(v, set.iter().copied()) {
            e = e.suggest(s);
        }
        out.push(e);
    }
}

/// `HH:MM`, 00:00 to 23:59.
pub fn is_hhmm(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && b[..2].iter().chain(&b[3..]).all(u8::is_ascii_digit)
        && s[..2].parse::<u32>().is_ok_and(|h| h < 24)
        && s[3..].parse::<u32>().is_ok_and(|m| m < 60)
}

/// The checks of profile.md section 2 that the types do not make.
pub fn validate_profile(p: &ProfileToml) -> Vec<ProfileError> {
    const F: &str = "profile.toml";
    let mut out = Vec::new();
    check_schema(F, p.schema, &mut out);
    if p.name.is_empty() || p.name.len() > 64 || p.name.chars().any(|c| c.is_control()) {
        out.push(ProfileError::new(
            F,
            Some("name"),
            "required: 1 to 64 characters, no control characters",
        ));
    }
    check_path(F, "paths.repos_root", &p.paths.repos_root, true, &mut out);
    check_path(
        F,
        "paths.worktrees_root",
        &p.paths.worktrees_root,
        true,
        &mut out,
    );
    check_path(F, "paths.worker_cwd", &p.paths.worker_cwd, false, &mut out);
    for (i, w) in p.paths.write_roots.iter().enumerate() {
        check_path(F, &format!("paths.write_roots[{i}]"), w, true, &mut out);
    }
    check_path(
        F,
        "paths.artifacts_config",
        &p.paths.artifacts_config,
        false,
        &mut out,
    );
    for (i, pl) in p.plans.iter().enumerate() {
        check_one_of(
            F,
            &format!("plans[{i}].kind"),
            &pl.kind,
            &["markdown_dir"],
            &mut out,
        );
        check_path(F, &format!("plans[{i}].path"), &pl.path, true, &mut out);
        for (k, v) in [("hub", &pl.hub), ("status_file", &pl.status_file)] {
            if let Some(prob) = path_problem(v, false) {
                out.push(ProfileError::new(F, Some(&format!("plans[{i}].{k}")), prob));
            }
        }
    }
    check_one_of(
        F,
        "forge.kind",
        &p.forge.kind,
        &["github", "none"],
        &mut out,
    );
    if p.forge.kind == "github" && p.forge.host.is_empty() {
        out.push(ProfileError::new(
            F,
            Some("forge.host"),
            "required with kind = \"github\"",
        ));
    }
    for (k, v, lo, hi) in [
        ("forge.poll_active_s", p.forge.poll_active_s, 10, 3600),
        ("forge.poll_quiet_s", p.forge.poll_quiet_s, 10, 86_400),
    ] {
        if !(lo..=hi).contains(&v) {
            out.push(ProfileError::new(
                F,
                Some(k),
                format!("must lie in {lo} to {hi}"),
            ));
        }
    }
    for (i, o) in p.forge.owners.iter().enumerate() {
        if herd_protocol::ids::repo(&format!("{o}/x")).is_err() {
            out.push(ProfileError::new(
                F,
                Some(&format!("forge.owners[{i}]")),
                "not an owner name",
            ));
        }
    }
    check_one_of(
        F,
        "tickets.kind",
        &p.tickets.kind,
        &["pattern", "none"],
        &mut out,
    );
    if p.tickets.kind == "pattern" {
        if p.tickets.pattern.is_empty() {
            out.push(ProfileError::new(
                F,
                Some("tickets.pattern"),
                "required with kind = \"pattern\"",
            ));
        } else if let Err(e) = regex::Regex::new(&p.tickets.pattern) {
            out.push(ProfileError::new(
                F,
                Some("tickets.pattern"),
                format!("not a valid pattern: {e}"),
            ));
        }
    }
    check_one_of(
        F,
        "git.update",
        &p.git.update,
        &["rebase", "merge"],
        &mut out,
    );
    check_one_of(
        F,
        "git.create",
        &p.git.create,
        &["worker", "herd"],
        &mut out,
    );
    check_one_of(F, "git.land", &p.git.land, &["owner", "worker"], &mut out);
    check_one_of(
        F,
        "review.thread_authors",
        &p.review.thread_authors,
        &["collaborators", "anyone"],
        &mut out,
    );
    for role in Role::ALL {
        let r = p.roles.get(*role);
        let key = |k: &str| format!("roles.{role}.{k}");
        for h in r.allow.keys() {
            if herd_protocol::ids::harness_id(h).is_err() {
                out.push(ProfileError::new(
                    F,
                    Some(&key("allow")),
                    format!("{h:?} is not a harness id"),
                ));
            }
        }
        if !r.allow.contains_key(&r.default) {
            out.push(ProfileError::new(
                F,
                Some(&key("default")),
                format!("the default harness {:?} is not in allow", r.default),
            ));
        }
        if *role != Role::Reviewer && !r.by_worker.is_empty() {
            out.push(ProfileError::new(
                F,
                Some(&key("by_worker")),
                "only [roles.reviewer] takes by_worker",
            ));
        }
        for (w, h) in r.by_worker.iter() {
            if herd_protocol::ids::harness_id(w).is_err() {
                out.push(ProfileError::new(
                    F,
                    Some(&key("by_worker")),
                    format!("{w:?} is not a harness id"),
                ));
            }
            if !r.allow.contains_key(h) {
                out.push(ProfileError::new(
                    F,
                    Some(&key("by_worker")),
                    format!("the harness {h:?} for a worker on {w} is not in allow"),
                ));
            }
        }
        for (h, m) in r.models.iter() {
            if herd_protocol::ids::model(m).is_err() {
                out.push(ProfileError::new(
                    F,
                    Some(&key("models")),
                    format!(
                        "model {m:?} for {h} is not [A-Za-z0-9._:/-]{{1,64}} or starts with '-'"
                    ),
                ));
            }
        }
        if let Some(ws) = &r.workspace {
            if ws.is_empty() || ws.chars().any(char::is_control) {
                out.push(ProfileError::new(
                    F,
                    Some(&key("workspace")),
                    "an empty label or a control character",
                ));
            }
        }
    }
    if p.watch.herdr_session.is_empty() {
        out.push(ProfileError::new(
            F,
            Some("watch.herdr_session"),
            "required",
        ));
    }
    check_path(
        F,
        "watch.herdr_socket",
        &p.watch.herdr_socket,
        false,
        &mut out,
    );
    if !(HERDR_POLL_MS_FLOOR..=HERDR_POLL_MS_MAX).contains(&p.watch.herdr_poll_ms) {
        out.push(ProfileError::new(
            F,
            Some("watch.herdr_poll_ms"),
            format!("must lie in {HERDR_POLL_MS_FLOOR} to {HERDR_POLL_MS_MAX} (250 is the floor)"),
        ));
    }
    if p.web.session_days == 0 {
        out.push(ProfileError::new(
            F,
            Some("web.session_days"),
            "must be at least 1",
        ));
    }
    check_path(F, "digest.file", &p.digest.file, false, &mut out);
    if !p.digest.at.is_empty() && !is_hhmm(&p.digest.at) {
        out.push(ProfileError::new(
            F,
            Some("digest.at"),
            "must be HH:MM or \"\"",
        ));
    }
    if let Some(source) = &p.sandbox.gh_token {
        check_token_source(F, "sandbox.gh_token", source, &p.paths, &mut out);
    }
    check_notices(F, p, &mut out);
    for model in p.prices.keys() {
        if model.is_empty() || model.len() > 128 || model.chars().any(char::is_control) {
            out.push(ProfileError::new(
                F,
                Some("prices"),
                format!(
                    "{model:?} is not a model name: 1 to 128 characters, no control characters"
                ),
            ));
        }
    }
    for (k, v) in [
        ("transcripts.claude", &p.transcripts.claude),
        ("transcripts.codex", &p.transcripts.codex),
        ("transcripts.pi", &p.transcripts.pi),
    ] {
        check_path(F, k, v, false, &mut out);
    }
    check_linear(F, p, &mut out);
    check_intake(F, p, &mut out);
    out
}

/// A token's source: a variable name, or a program as C1 wants it (an absolute `argv[0]`
/// outside `repos_root` and `worktrees_root`; herdd checks the rest before each run).
fn check_token_source(
    file: &str,
    key: &str,
    source: &TokenSource,
    paths: &Paths,
    out: &mut Vec<ProfileError>,
) {
    match source {
        TokenSource::Env(name) => {
            let ok = name
                .bytes()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
                && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_');
            if !ok {
                out.push(ProfileError::new(
                    file,
                    Some(key),
                    "env must be a variable name: [A-Za-z_][A-Za-z0-9_]*",
                ));
            }
        }
        TokenSource::Argv(argv) => check_argv(file, key, argv, paths, out),
    }
}

/// A program of `profile.toml` as C1 wants it: an absolute `argv[0]` outside `repos_root` and
/// `worktrees_root`, and no control character in an argument. herdd checks the rest before
/// each run.
fn check_argv(file: &str, key: &str, argv: &[String], paths: &Paths, out: &mut Vec<ProfileError>) {
    let Some(a0) = argv.first() else {
        out.push(ProfileError::new(file, Some(key), "an empty argv"));
        return;
    };
    if let Some(p) = path_problem(a0, true) {
        out.push(ProfileError::new(file, Some(key), format!("argv[0]: {p}")));
    }
    let under = [&paths.repos_root, &paths.worktrees_root]
        .iter()
        .filter(|r| !r.is_empty())
        .any(|r| std::path::Path::new(a0).starts_with(r));
    if under {
        out.push(ProfileError::new(
            file,
            Some(key),
            "argv[0] lies under repos_root or worktrees_root (C1)",
        ));
    }
    if argv
        .iter()
        .any(|a| a.chars().any(|c| c.is_control() && c != '\t'))
    {
        out.push(ProfileError::new(
            file,
            Some(key),
            "an argument holds a control character",
        ));
    }
}

/// `[notices]`: no program, or one C1 takes, and a timeout in its bounds.
fn check_notices(f: &str, p: &ProfileToml, out: &mut Vec<ProfileError>) {
    let n = &p.notices;
    if !n.argv.is_empty() {
        check_argv(f, "notices.argv", &n.argv, &p.paths, out);
    }
    if !(1..=NOTICES_TIMEOUT_MAX_S).contains(&n.timeout_s) {
        out.push(ProfileError::new(
            f,
            Some("notices.timeout_s"),
            format!("must lie in 1 to {NOTICES_TIMEOUT_MAX_S}"),
        ));
    }
}

/// `[linear]`: with a team, a team key, the agent's name and a token source; a plan id, an
/// item kind, an `owner/name` repository or none, and a poll in its bounds.
fn check_linear(f: &str, p: &ProfileToml, out: &mut Vec<ProfileError>) {
    let l = &p.linear;
    if let Some(source) = &l.token {
        check_token_source(f, "linear.token", source, &p.paths, out);
    }
    if !l.team.is_empty()
        && (l.team.len() > 16 || !l.team.chars().all(|c| c.is_ascii_alphanumeric()))
    {
        out.push(ProfileError::new(
            f,
            Some("linear.team"),
            "must be a team key: 1 to 16 letters and digits, such as \"EX\", or \"\"",
        ));
    }
    if !l.team.is_empty() && l.token.is_none() {
        out.push(ProfileError::new(
            f,
            Some("linear.token"),
            "required with a team: { env = \"NAME\" } or { argv = [\"/path/to/program\", …] }",
        ));
    }
    for (k, v) in [("linear.agent", &l.agent), ("linear.owner", &l.owner)] {
        if v.len() > 200 || v.chars().any(char::is_control) {
            out.push(ProfileError::new(
                f,
                Some(k),
                "at most 200 characters, no control characters",
            ));
        }
    }
    if !l.team.is_empty() && l.agent.trim().is_empty() {
        out.push(ProfileError::new(
            f,
            Some("linear.agent"),
            "required with a team: the name of herd's agent user in Linear",
        ));
    }
    if herd_protocol::ids::plan_id(&l.plan).is_err() || l.plan == "adhoc" {
        out.push(ProfileError::new(
            f,
            Some("linear.plan"),
            "must be a plan id other than adhoc: [a-z0-9][a-z0-9-]{0,39}",
        ));
    }
    if DoneRule::from_input_kind(&l.kind).is_err() {
        out.push(ProfileError::new(
            f,
            Some("linear.kind"),
            "must be pr, direct, research or task",
        ));
    }
    if !l.repo.is_empty() && herd_protocol::ids::repo(&l.repo).is_err() {
        out.push(ProfileError::new(
            f,
            Some("linear.repo"),
            format!("{:?} is not owner/name", l.repo),
        ));
    }
    if !(10..=3600).contains(&l.poll_s) {
        out.push(ProfileError::new(
            f,
            Some("linear.poll_s"),
            "must lie in 10 to 3600",
        ));
    }
}

/// `[intake]`: with a label, a label GitHub takes, a forge herd reads issues from, and a plan
/// the Linear intake doesn't use; a plan id, an item kind and a poll in its bounds.
fn check_intake(f: &str, p: &ProfileToml, out: &mut Vec<ProfileError>) {
    let i = &p.intake;
    if i.label.chars().count() > 50
        || i.label.trim() != i.label
        || i.label.chars().any(|c| c.is_control() || c == '"')
    {
        out.push(ProfileError::new(
            f,
            Some("intake.label"),
            "at most 50 characters, no quote, no control characters and no space at either end",
        ));
    }
    if !i.label.is_empty() {
        let forge = &p.forge;
        if forge.kind != "github" || forge.account.is_empty() || forge.owners.is_empty() {
            out.push(ProfileError::new(
                f,
                Some("intake.label"),
                "herd reads issues through the forge: set [forge] kind = \"github\", account and owners",
            ));
        }
        if !p.linear.team.is_empty() && p.linear.plan == i.plan {
            out.push(ProfileError::new(
                f,
                Some("intake.plan"),
                "the Linear intake uses this plan: give the two another plan each",
            ));
        }
    }
    if herd_protocol::ids::plan_id(&i.plan).is_err() || i.plan == "adhoc" {
        out.push(ProfileError::new(
            f,
            Some("intake.plan"),
            "must be a plan id other than adhoc: [a-z0-9][a-z0-9-]{0,39}",
        ));
    }
    if DoneRule::from_input_kind(&i.kind).is_err() {
        out.push(ProfileError::new(
            f,
            Some("intake.kind"),
            "must be pr, direct, research or task",
        ));
    }
    if !(30..=3600).contains(&i.poll_s) {
        out.push(ProfileError::new(
            f,
            Some("intake.poll_s"),
            "must lie in 30 to 3600",
        ));
    }
    if i.labellers.len() > 50 || !i.labellers.iter().all(|l| is_login(l)) {
        out.push(ProfileError::new(
            f,
            Some("intake.labellers"),
            "at most 50 GitHub logins: letters, digits and single - between them, at most 39 characters each",
        ));
    }
}

/// The checks of profile.md section 3 that the types do not make.
pub fn validate_policy(p: &PolicyToml) -> Vec<ProfileError> {
    const F: &str = "policy.toml";
    let mut out = Vec::new();
    check_schema(F, p.schema, &mut out);
    for (kind, level) in &p.levels {
        let key = format!("levels.\"{kind}\"");
        if policy::compiled_default(*kind).is_none() {
            out.push(ProfileError::new(
                F,
                Some(&key),
                format!("{kind} has no level"),
            ));
        }
        if !policy::level_allowed(*level) {
            out.push(ProfileError::new(
                F,
                Some(&key),
                format!("level {level} is not in this build's level set"),
            ));
        }
    }
    for (name, list) in [
        ("away.kinds", &p.away.kinds),
        ("away.new_work", &p.away.new_work),
    ] {
        for k in list {
            if policy::compiled_default(*k).is_none() {
                out.push(ProfileError::new(
                    F,
                    Some(name),
                    format!("{k} has no level"),
                ));
            }
        }
    }
    for k in p.caps.keys() {
        if k.class() != CommandClass::Act {
            out.push(ProfileError::new(
                F,
                Some(&format!("caps.\"{k}\"")),
                format!("{k} is not an act kind"),
            ));
        }
    }
    for (i, r) in p.deny.repos.iter().enumerate() {
        if herd_protocol::ids::repo(r).is_err() {
            out.push(ProfileError::new(
                F,
                Some(&format!("deny.repos[{i}]")),
                format!("{r:?} is not owner/name"),
            ));
        }
    }
    if !matches!(p.local.start, Level::Click | Level::Auto) {
        out.push(ProfileError::new(
            F,
            Some("local.start"),
            format!("{} is not click or auto", p.local.start),
        ));
    }
    if p.backpressure.is_some_and(|b| b.waiting == 0) {
        out.push(ProfileError::new(
            F,
            Some("backpressure.waiting"),
            "must be at least 1; take the [backpressure] table out to have no backpressure",
        ));
    }
    if p.reviews.is_some_and(|r| r.rounds == 0) {
        out.push(ProfileError::new(
            F,
            Some("reviews.rounds"),
            "must be at least 1; take the [reviews] table out to have herd start no reviewer",
        ));
    }
    if let Some(c) = p.cleanup {
        if !(1..=3650).contains(&c.rescue_days) {
            out.push(ProfileError::new(
                F,
                Some("cleanup.rescue_days"),
                "must lie in 1 to 3650",
            ));
        }
        if c.rescue_max_mb > 4096 {
            out.push(ProfileError::new(
                F,
                Some("cleanup.rescue_max_mb"),
                "must lie in 0 to 4096",
            ));
        }
    }
    validate_lanes(p, &mut out);
    validate_hard_stops(p, &mut out);
    validate_band_labels(p, &mut out);
    validate_presets(p, &mut out);
    validate_merge(p, &mut out);
    validate_budget(p, &mut out);
    validate_grades(p, &mut out);
    out
}

/// `[grades]`: `runs` from 1 to the window, `pass` below 100 (more than 100% can't pass),
/// `false_positives` and `overrides` above 0 (fewer than 0% can't pass) and at most 100.
fn validate_grades(p: &PolicyToml, out: &mut Vec<ProfileError>) {
    const F: &str = "policy.toml";
    let Some(g) = &p.grades else { return };
    let window = GRADE_WINDOW as u32;
    for (key, ok, why) in [
        (
            "grades.runs",
            (1..=window).contains(&g.runs),
            format!("must be 1 to {window}: herd grades a lane over its last {window} runs"),
        ),
        (
            "grades.pass",
            g.pass <= 99,
            "must be 0 to 99: review must pass more than this share".to_string(),
        ),
        (
            "grades.false_positives",
            (1..=100).contains(&g.false_positives),
            "must be 1 to 100: fewer than this share may be false positives".to_string(),
        ),
        (
            "grades.overrides",
            (1..=100).contains(&g.overrides),
            "must be 1 to 100: you may override fewer than this share".to_string(),
        ),
    ] {
        if !ok {
            out.push(ProfileError::new(F, Some(key), why));
        }
    }
}

/// `[budget]`: a warning share of 1 to 100 percent, and a budget above nothing and at most
/// [`BUDGET_MAX_USD`] for each lane it names, a lane of this file, for the total and for an
/// item.
fn validate_budget(p: &PolicyToml, out: &mut Vec<ProfileError>) {
    const F: &str = "policy.toml";
    let Some(b) = &p.budget else { return };
    if !(1..=100).contains(&b.warn_percent) {
        out.push(ProfileError::new(
            F,
            Some("budget.warn_percent"),
            "must be 1 to 100",
        ));
    }
    for (key, usd) in [("budget.total", b.total), ("budget.item", b.item)] {
        if usd.is_some_and(|u| u.micros() == 0 || u.dollars() > BUDGET_MAX_USD) {
            out.push(ProfileError::new(
                F,
                Some(key),
                format!("must be more than 0 and at most {BUDGET_MAX_USD} US dollars"),
            ));
        }
    }
    for (name, usd) in &b.lanes {
        let key = format!("budget.lanes.{name}");
        if p.lane_named(name).is_none() {
            let mut e =
                ProfileError::new(F, Some(&key), format!("policy.toml has no lane {name:?}"));
            if let Some(s) = closest(name, p.lane.iter().map(|l| l.name.as_str())) {
                e = e.suggest(s);
            }
            out.push(e);
        }
        if usd.micros() == 0 || usd.dollars() > BUDGET_MAX_USD {
            out.push(ProfileError::new(
                F,
                Some(&key),
                format!("must be more than 0 and at most {BUDGET_MAX_USD} US dollars"),
            ));
        }
    }
}

/// `[merge]`: each entry is `owner/name`, and no repository is in both lists.
fn validate_merge(p: &PolicyToml, out: &mut Vec<ProfileError>) {
    for (name, list) in [
        ("merge.queue", &p.merge.queue),
        ("merge.direct", &p.merge.direct),
    ] {
        for (i, r) in list.iter().enumerate() {
            if herd_protocol::ids::repo(r).is_err() {
                out.push(ProfileError::new(
                    "policy.toml",
                    Some(&format!("{name}[{i}]")),
                    format!("{r:?} is not owner/name"),
                ));
            }
        }
    }
    for (i, r) in p.merge.direct.iter().enumerate() {
        if p.merge.queue.contains(r) {
            out.push(ProfileError::new(
                "policy.toml",
                Some(&format!("merge.direct[{i}]")),
                format!("{r} is in merge.queue too: name it in one list"),
            ));
        }
    }
}

/// `[presets]`: each has a name of its own, names lanes of this file, and a light a lane can
/// take: one whose table raises something, since a switch of an empty table is refused. A
/// length is a time or a duration, not both, and only for a preset that switches a lane.
fn validate_presets(p: &PolicyToml, out: &mut Vec<ProfileError>) {
    const F: &str = "policy.toml";
    for (preset, cfg) in &p.presets.0 {
        let key = |k: &str| format!("presets.{preset}{k}");
        if preset == herd_protocol::PRESET_TODAY {
            out.push(ProfileError::new(
                F,
                Some(&key("")),
                "today is herd's own preset: every lane Lit".to_string(),
            ));
        } else if herd_protocol::ids::lane_name(preset).is_err() {
            out.push(ProfileError::new(
                F,
                Some(&key("")),
                format!(
                    "{preset:?} is not a preset name: lowercase letters, digits and -, at most 32"
                ),
            ));
        }
        for (name, light) in &cfg.lights {
            let msg = match (p.lane_named(name), light.switched()) {
                (None, _) => format!("policy.toml has no lane {name:?}"),
                (Some(lane), Some(l)) if lane.table(l).is_empty() => {
                    format!("lane {name} raises nothing when {l}: give it a {l} table first")
                }
                _ => continue,
            };
            out.push(ProfileError::new(F, Some(&key(&format!(".{name}"))), msg));
        }
        let lit = cfg.lights.values().all(|l| *l == LaneLight::Lit);
        let msg = match (&cfg.until, &cfg.for_) {
            (None, None) => continue,
            (Some(_), Some(_)) => "give until or for, not both".to_string(),
            _ if lit => "a preset that only turns lanes Lit takes no until or for".to_string(),
            (Some(u), None) if !is_hhmm(u) => format!("{u:?} is not a time like 07:00"),
            (None, Some(f)) if crate::schedule::interval_ms(f).is_none() => {
                format!("{f:?} is not a duration like 90m, 8h or 1d")
            }
            _ => continue,
        };
        out.push(ProfileError::new(F, Some(&key("")), msg));
    }
}

/// A lane's `schedule`: days herd knows, two times, a light whose table raises something, an
/// opening no longer than the lane's `max_hours`, and a time zone name.
fn validate_schedule(lane: &LaneCfg, mut err: impl FnMut(&str, String)) {
    let Some(s) = &lane.schedule else {
        return;
    };
    if s.days.is_empty() {
        err("schedule.days", "name at least one day".into());
    }
    for d in &s.days {
        if !crate::schedule::DAYS.contains(&d.as_str()) {
            err(
                "schedule.days",
                format!("{d:?} is not a day: mon, tue, wed, thu, fri, sat or sun"),
            );
        }
    }
    for (k, t) in [("schedule.from", &s.from), ("schedule.until", &s.until)] {
        if !is_hhmm(t) {
            err(k, format!("{t:?} is not a time like 22:00"));
        }
    }
    if s.from == s.until && is_hhmm(&s.from) {
        err(
            "schedule.until",
            "an opening ends at another time than it starts".into(),
        );
    }
    if lane.table(s.light).is_empty() {
        err(
            "schedule.light",
            format!(
                "lane {} raises nothing when {}: give it a {} table first",
                lane.name, s.light, s.light
            ),
        );
    }
    if let Some(m) = s.minutes() {
        if m > lane.max_hours * 60 {
            err(
                "schedule.until",
                format!(
                    "{} to {} is longer than the lane's max_hours ({})",
                    s.from, s.until, lane.max_hours
                ),
            );
        }
    }
    if let Some(z) = &s.timezone {
        if !crate::zone::valid_name(z) {
            err(
                "schedule.timezone",
                format!("{z:?} is not a time zone name like Europe/Paris"),
            );
        }
    }
}

/// `[[lane]]`: a unique name, a match herd can read, tables that only raise (a leveled kind
/// to `click` or `auto`, never past the kind's built-in maximum) and at least one hour.
fn validate_lanes(p: &PolicyToml, out: &mut Vec<ProfileError>) {
    const F: &str = "policy.toml";
    let mut seen = BTreeSet::new();
    for (i, lane) in p.lane.iter().enumerate() {
        let key = |k: &str| format!("lane[{i}].{k}");
        let mut err = |k: &str, m: String| out.push(ProfileError::new(F, Some(&key(k)), m));
        if herd_protocol::ids::lane_name(&lane.name).is_err() {
            err(
                "name",
                format!(
                    "{:?} is not a lane name: lowercase letters, digits and -, at most 32",
                    lane.name
                ),
            );
        }
        if !seen.insert(lane.name.as_str()) {
            err("name", format!("the name {:?} is used twice", lane.name));
        }
        if let Some(r) = &lane.match_.repo {
            if herd_protocol::ids::repo(r).is_err() {
                err("match.repo", format!("{r:?} is not owner/name"));
            }
        }
        if let Some(plan) = &lane.match_.plan {
            if herd_protocol::ids::plan_id(plan).is_err() {
                err("match.plan", format!("{plan:?} is not a plan id"));
            }
        }
        if let Some(k) = &lane.match_.kind {
            if DoneRule::from_input_kind(k).is_err() {
                err(
                    "match.kind",
                    format!("{k:?} is not pr, direct, research or task"),
                );
            }
        }
        for light in Light::ALL {
            for (kind, level) in lane.table(*light) {
                let k = format!("{light}.\"{kind}\"");
                match policy::compiled_max(*kind) {
                    None => err(&k, format!("{kind} has no level")),
                    Some(_) if !matches!(level, Level::Click | Level::Auto) => err(
                        &k,
                        format!("{level} is not click or auto: a light only raises"),
                    ),
                    Some(max) if *level > max => err(&k, format!("{kind} never goes above {max}")),
                    Some(_) => {}
                }
            }
        }
        if let Some(globs) = &lane.match_.paths {
            if globs.is_empty() {
                err(
                    "match.paths",
                    "name at least one glob, or leave paths out".into(),
                );
            }
            for (j, g) in globs.iter().enumerate() {
                if let Some(m) = crate::paths::glob_problem(g) {
                    err(&format!("match.paths[{j}]"), m);
                }
            }
        }
        if lane.max_hours == 0 {
            err("max_hours", "a switch lasts at least 1 hour".into());
        }
        if lane.shadow && lane.dark.is_empty() {
            err(
                "shadow",
                "shadow records what the dark light would do: give the lane a dark table".into(),
            );
        }
        validate_schedule(lane, &mut err);
    }
}

/// `[hard_stops]`: globs herd can read.
fn validate_hard_stops(p: &PolicyToml, out: &mut Vec<ProfileError>) {
    for (i, g) in p.hard_stops.paths.iter().enumerate() {
        if let Some(m) = crate::paths::glob_problem(g) {
            out.push(ProfileError::new(
                "policy.toml",
                Some(&format!("hard_stops.paths[{i}]")),
                m,
            ));
        }
    }
}

/// `[band_labels]`: a prefix a label can start with: not blank, one line, at most 50
/// characters (GitHub's longest label).
fn validate_band_labels(p: &PolicyToml, out: &mut Vec<ProfileError>) {
    for (key, prefix) in [
        ("band_labels.risk", &p.band_labels.risk),
        ("band_labels.complexity", &p.band_labels.complexity),
    ] {
        let why = if prefix.trim().is_empty() {
            Some("name the label prefix, such as \"risk:\"")
        } else if prefix.chars().count() > 50 || prefix.chars().any(char::is_control) {
            Some("a label prefix is one line of at most 50 characters")
        } else {
            None
        };
        if let Some(why) = why {
            out.push(ProfileError::new("policy.toml", Some(key), why.to_string()));
        }
    }
}

fn is_interval(s: &str) -> bool {
    let (n, unit) = s.split_at(s.len().saturating_sub(1));
    matches!(unit, "s" | "m" | "h" | "d") && n.parse::<u64>().is_ok_and(|n| n > 0)
}

fn is_rate(s: &str) -> bool {
    s.split_once('/').is_some_and(|(n, u)| {
        n.parse::<u32>().is_ok_and(|n| n > 0) && matches!(u, "s" | "m" | "h" | "d")
    })
}

fn is_event_pattern(s: &str) -> bool {
    match s.strip_suffix(".*") {
        Some(prefix) => {
            !prefix.is_empty()
                && herd_protocol::EventKind::all()
                    .iter()
                    .any(|k| k.as_str().starts_with(&format!("{prefix}.")))
        }
        None => herd_protocol::EventKind::parse(s).is_ok(),
    }
}

/// The checks of profile.md section 6 that need no I/O.
pub fn validate_rules(r: &RulesToml) -> Vec<ProfileError> {
    const F: &str = "rules.toml";
    let mut out = Vec::new();
    check_schema(F, r.schema, &mut out);
    let mut seen = BTreeSet::new();
    for (i, rule) in r.rule.iter().enumerate() {
        let key = |k: &str| format!("rule[{i}].{k}");
        let err = |k: &str, m: String| ProfileError::new(F, Some(&key(k)), m);
        let id_ok = !rule.id.is_empty()
            && rule.id.len() <= 64
            && rule
                .id
                .bytes()
                .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-'));
        if !id_ok {
            out.push(err("id", format!("{:?} is not [a-z0-9-]{{1,64}}", rule.id)));
        }
        if !seen.insert(rule.id.clone()) {
            out.push(err("id", format!("the id {:?} is used twice", rule.id)));
        }
        let triggers = [rule.on.is_some(), rule.every.is_some(), rule.at.is_some()];
        if triggers.iter().filter(|t| **t).count() != 1 {
            out.push(err("on", "exactly one of on, every, at is required".into()));
        }
        if let Some(on) = &rule.on {
            if !is_event_pattern(on) {
                let mut e = err(
                    "on",
                    format!("{on:?} is not an event kind or a kind prefix with .*"),
                );
                let kinds: Vec<&str> = herd_protocol::EventKind::all()
                    .iter()
                    .map(|k| k.as_str())
                    .collect();
                if let Some(s) = closest(on, kinds.into_iter()) {
                    e = e.suggest(s);
                }
                out.push(e);
            }
        }
        if let Some(every) = &rule.every {
            if !is_interval(every) {
                out.push(err(
                    "every",
                    format!("{every:?} is not an interval like 30m, 8h or 7d"),
                ));
            }
        }
        match &rule.at {
            Some(at) => {
                if !is_hhmm(at) {
                    out.push(err("at", format!("{at:?} is not HH:MM")));
                }
                if rule.days.is_empty() {
                    out.push(err("days", "required with at".into()));
                }
            }
            None if !rule.days.is_empty() => out.push(err("days", "only with at".into())),
            None => {}
        }
        for d in &rule.days {
            check_one_of(
                F,
                &key("days"),
                d,
                &["mon", "tue", "wed", "thu", "fri", "sat", "sun"],
                &mut out,
            );
        }
        if let Some(w) = &rule.where_ {
            if rule.on.is_none() {
                out.push(err("where", "only with on".into()));
            }
            for k in w.keys() {
                check_one_of(
                    F,
                    &key("where"),
                    k,
                    &["plan", "item", "session", "repo"],
                    &mut out,
                );
            }
        }
        match (&rule.do_, &rule.argv) {
            (Some(_), Some(_)) | (None, None) => {
                out.push(err("do", "exactly one of do, argv is required".into()))
            }
            (Some(d), None) => match d.get("kind").and_then(toml::Value::as_str) {
                None => out.push(err("do", "needs a kind".into())),
                Some(k) => match CommandKind::parse(k) {
                    Ok(kind) if policy::compiled_default(kind).is_some() => {
                        if kind == CommandKind::SessionStart {
                            check_routine_do(F, &key("do"), d, &mut out);
                        }
                    }
                    Ok(kind) => {
                        out.push(err("do", format!("{kind} is not an act kind with a level")))
                    }
                    Err(_) => {
                        let mut e = err("do", format!("{k:?} is not a command kind"));
                        if let Some(s) = closest(k, CommandKind::ALL.iter().map(|k| k.as_str())) {
                            e = e.suggest(s);
                        }
                        out.push(e);
                    }
                },
            },
            (None, Some(argv)) => match argv.first() {
                None => out.push(err("argv", "an empty argv".into())),
                Some(a0) => {
                    if let Some(p) = path_problem(a0, true) {
                        out.push(err("argv", format!("argv[0]: {p}")));
                    }
                    if argv
                        .iter()
                        .any(|a| a.chars().any(|c| c.is_control() && c != '\t'))
                    {
                        out.push(err("argv", "an argument holds a control character".into()));
                    }
                }
            },
        }
        if rule.once && rule.expires.is_none() {
            out.push(err("expires", "required with once".into()));
        }
        if let Some(x) = &rule.expires {
            if herd_protocol::parse_ms(x).is_err() {
                out.push(err("expires", format!("{x:?} is not an RFC 3339 time")));
            }
        }
        if let Some(rate) = &rule.rate {
            if rule.on.is_none() {
                out.push(err("rate", "only for an on rule".into()));
            }
            if !is_rate(rate) {
                out.push(err("rate", format!("{rate:?} is not like 6/h")));
            }
        }
        if rule.timeout_s.is_some() && rule.argv.is_none() {
            out.push(err("timeout_s", "only for an argv rule".into()));
        }
        if rule.timeout_s == Some(0) {
            out.push(err("timeout_s", "must be at least 1".into()));
        }
    }
    if let Some(j) = &r.judge {
        let err = |k: &str, m: String| ProfileError::new(F, Some(&format!("judge.{k}")), m);
        match j.argv.first() {
            None => out.push(err("argv", "an empty argv".into())),
            Some(a0) => {
                if let Some(p) = path_problem(a0, true) {
                    out.push(err("argv", format!("argv[0]: {p}")));
                }
            }
        }
        if j.argv
            .iter()
            .any(|a| a.chars().any(|c| c.is_control() && c != '\t'))
        {
            out.push(err("argv", "an argument holds a control character".into()));
        }
        if j.timeout_s
            .is_some_and(|t| !(1..=JUDGE_TIMEOUT_MAX_S).contains(&t))
        {
            out.push(err(
                "timeout_s",
                format!("must be 1 to {JUDGE_TIMEOUT_MAX_S}"),
            ));
        }
    }
    if let Some(sv) = &r.supervisor {
        let err = |k: &str, m: String| ProfileError::new(F, Some(&format!("supervisor.{k}")), m);
        match sv.argv.first() {
            None => out.push(err("argv", "an empty argv".into())),
            Some(a0) => {
                if let Some(p) = path_problem(a0, true) {
                    out.push(err("argv", format!("argv[0]: {p}")));
                }
            }
        }
        if sv
            .argv
            .iter()
            .any(|a| a.chars().any(|c| c.is_control() && c != '\t'))
        {
            out.push(err("argv", "an argument holds a control character".into()));
        }
        if sv
            .timeout_s
            .is_some_and(|t| !(1..=JUDGE_TIMEOUT_MAX_S).contains(&t))
        {
            out.push(err(
                "timeout_s",
                format!("must be 1 to {JUDGE_TIMEOUT_MAX_S}"),
            ));
        }
        if sv
            .budget_usd
            .is_some_and(|b| !(b.is_finite() && b > 0.0 && b <= SUPERVISOR_BUDGET_MAX_USD))
        {
            out.push(err(
                "budget_usd",
                format!("must be more than 0 and at most {SUPERVISOR_BUDGET_MAX_USD}"),
            ));
        }
        if sv
            .max_wakes
            .is_some_and(|w| !(1..=SUPERVISOR_WAKES_MAX).contains(&w))
        {
            out.push(err(
                "max_wakes",
                format!("must be 1 to {SUPERVISOR_WAKES_MAX}"),
            ));
        }
        if sv
            .max_tells_per_hour
            .is_some_and(|t| !(1..=SUPERVISOR_TELLS_MAX).contains(&t))
        {
            out.push(err(
                "max_tells_per_hour",
                format!("must be 1 to {SUPERVISOR_TELLS_MAX}"),
            ));
        }
        for (i, s) in sv.wake_on.iter().enumerate() {
            if !SUPERVISOR_WAKE_ON.contains(&s.as_str()) {
                out.push(err(
                    "wake_on",
                    format!(
                        "{s:?} is not a signal herd knows: use {}",
                        SUPERVISOR_WAKE_ON.join(" or ")
                    ),
                ));
            } else if sv.wake_on[..i].contains(s) {
                out.push(err("wake_on", format!("{s:?} is named twice")));
            }
        }
    }
    out
}

/// `do = { kind = "session.start", … }` from a rule: only role `routine` (wire.md section 8,
/// "a rule, for role routine"), a prompt under `prompts/`, an absolute `cwd`.
fn check_routine_do(file: &str, key: &str, d: &toml::Table, out: &mut Vec<ProfileError>) {
    if d.get("role").and_then(toml::Value::as_str) != Some(Role::Routine.as_str()) {
        out.push(ProfileError::new(
            file,
            Some(key),
            "a rule may start only role routine",
        ));
    }
    if let Some(p) = d.get("prompt").and_then(toml::Value::as_str) {
        if !p.starts_with("prompts/") || p.contains("..") || path_problem(p, false).is_some() {
            out.push(ProfileError::new(
                file,
                Some(key),
                "prompt must name a file under prompts/",
            ));
        }
    }
    if let Some(c) = d.get("cwd").and_then(toml::Value::as_str) {
        if let Some(p) = path_problem(c, true) {
            out.push(ProfileError::new(file, Some(key), format!("cwd: {p}")));
        }
    }
}

/// Checks across files that need no I/O: C1's "argv[0] does not lie under `repos_root`,
/// `worktrees_root` or `HERD_HOME`" (lexically; herdd checks ownership at every run).
pub fn validate_rules_with_profile(
    r: &RulesToml,
    p: &ProfileToml,
    herd_home: &std::path::Path,
) -> Vec<ProfileError> {
    let mut out = Vec::new();
    let roots = [
        std::path::PathBuf::from(&p.paths.repos_root),
        std::path::PathBuf::from(&p.paths.worktrees_root),
        herd_home.to_path_buf(),
    ];
    for (i, rule) in r.rule.iter().enumerate() {
        if let Some(a0) = rule.argv.as_ref().and_then(|a| a.first()) {
            let a0 = std::path::Path::new(a0);
            if roots.iter().any(|root| a0.starts_with(root)) {
                out.push(ProfileError::new(
                    "rules.toml",
                    Some(&format!("rule[{i}].argv")),
                    "argv[0] lies under repos_root, worktrees_root or HERD_HOME (C1)",
                ));
            }
        }
    }
    let programs = [
        ("judge.argv", r.judge.as_ref().and_then(|j| j.argv.first())),
        (
            "supervisor.argv",
            r.supervisor.as_ref().and_then(|s| s.argv.first()),
        ),
    ];
    for (key, a0) in programs {
        let Some(a0) = a0 else { continue };
        let a0 = std::path::Path::new(a0);
        if roots.iter().any(|root| a0.starts_with(root)) {
            out.push(ProfileError::new(
                "rules.toml",
                Some(key),
                "argv[0] lies under repos_root, worktrees_root or HERD_HOME (C1)",
            ));
        }
    }
    out
}
