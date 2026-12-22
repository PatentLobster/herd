//! Templates (profile.md section 5): strict rendering, the role contract with its header
//! line and fragments, and the first prompt.
//!
//! Only `{` + `[a-z_]+` + `}` is a variable; every other brace is literal. In a role
//! contract, `{fragment:<name>}` includes a fragment when its built-in condition holds.
//! herdd renders the acknowledged copy of a template, never the live file: the caller passes
//! the [`Templates`] it loaded from `state/acked/templates/`.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::Path;

use herd_protocol::{DoneRule, Role};

use crate::files::{closest, path_problem, ProfileError, ProfileToml};
use crate::harness::{tokens, Manifest, Manifests, SandboxKind, Token};

/// Variables of `contracts/<role>.md` and `contracts/fragments/<name>.md`.
pub const CONTRACT_VARS: &[&str] = &[
    "name",
    "role",
    "plan",
    "plan_title",
    "item",
    "item_key",
    "item_title",
    "done_rule",
    "repo",
    "note_path",
    "planner_name",
    "ticket_pattern",
    "branch_template",
    "update",
    "never_mention",
    "peer_tool",
];
/// Variables of `nudges/<name>.txt` (herd's own identifiers only).
pub const NUDGE_VARS: &[&str] = &["item", "pr"];
/// Variables of `prompts/worker.md`, `planner.md`, `desk.md`.
pub const PROMPT_VARS: &[&str] = &["item", "plan", "note_path", "contract_file"];
/// Variables of `prompts/reviewer.md`.
pub const REVIEWER_PROMPT_VARS: &[&str] = &[
    "item",
    "plan",
    "note_path",
    "contract_file",
    "pr",
    "head_sha",
    "worktree",
];
/// Variables of `prompts/pr-<task>.md` and routine prompts.
pub const PR_PROMPT_VARS: &[&str] = &["repo", "pr", "branch", "worktree", "item"];
/// Variables of `sandbox/<harness>.json`: the paths of harness.md section 2 that sandbox
/// rules need.
pub const SANDBOX_VARS: &[&str] = &["cwd", "herd_home", "socket", "spool_dir", "git_common_dir"];
/// The desk brief's template (profile.md section 5, "The desk brief"): herd writes it beside
/// the digest each day when the profile has one.
pub const BRIEF: &str = "brief.md";
/// Variables of `brief.md`: the digest's day, its text and its path.
pub const BRIEF_VARS: &[&str] = &["day", "digest", "digest_file"];
/// The fragments a contract may include.
pub const FRAGMENTS: &[&str] = &[
    "pr_flow",
    "direct_flow",
    "research_flow",
    "peer_shortcut",
    "wait",
];
/// What an optional contract value that is not known renders as.
pub const NONE_TEXT: &str = "(none)";
/// The longest pointer line (profile.md section 5).
pub const POINTER_MAX: usize = 120;

/// Templates by path relative to `templates/` (`contracts/worker.md`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Templates {
    by_rel: BTreeMap<String, String>,
}

impl Templates {
    /// Every file under `dir`, recursively; names starting with `.` are skipped. A missing
    /// directory gives no templates (rendering then fails with a missing file). Reads only
    /// under `dir`.
    pub fn load(dir: &Path) -> io::Result<Self> {
        let mut by_rel = BTreeMap::new();
        match walk(dir, "", &mut by_rel) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && !dir.exists() => {}
            other => other?,
        }
        Ok(Templates { by_rel })
    }

    /// Templates from a map (tests, tools).
    pub fn from_map(by_rel: BTreeMap<String, String>) -> Self {
        Templates { by_rel }
    }

    /// One template.
    pub fn get(&self, rel: &str) -> Option<&str> {
        self.by_rel.get(rel).map(String::as_str)
    }

    /// Every template, by relative path.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.by_rel.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

fn walk(dir: &Path, prefix: &str, out: &mut BTreeMap<String, String>) -> io::Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let Some(name) = e.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let meta = std::fs::metadata(e.path())?;
        if meta.is_dir() {
            walk(&e.path(), &rel, out)?;
        } else if meta.is_file() {
            let bytes = std::fs::read(e.path())?;
            let text = String::from_utf8(bytes).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, format!("{rel} is not UTF-8"))
            })?;
            out.insert(rel, text);
        }
    }
    Ok(())
}

/// Why a template cannot be rendered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateError {
    /// A variable the file may not use.
    UnknownVariable {
        /// The template, relative to `templates/` (empty from [`render`]).
        file: String,
        /// The variable.
        var: String,
    },
    /// A variable the file may use has no value or an empty one.
    EmptyValue {
        /// The template.
        file: String,
        /// The variable.
        var: String,
    },
    /// The template file does not exist.
    MissingFile(String),
    /// `{fragment:<name>}` with a name that is not a built-in fragment, or in a file where
    /// fragments are not allowed.
    UnknownFragment {
        /// The template.
        file: String,
        /// The fragment name.
        name: String,
    },
    /// Anything else (a typed line ending in a `$word` token, a bad value).
    Invalid {
        /// The template.
        file: String,
        /// Why.
        why: String,
    },
}

impl TemplateError {
    fn in_file(self, rel: &str) -> TemplateError {
        let f = rel.to_string();
        match self {
            TemplateError::UnknownVariable { file, var } if file.is_empty() => {
                TemplateError::UnknownVariable { file: f, var }
            }
            TemplateError::EmptyValue { file, var } if file.is_empty() => {
                TemplateError::EmptyValue { file: f, var }
            }
            TemplateError::UnknownFragment { file, name } if file.is_empty() => {
                TemplateError::UnknownFragment { file: f, name }
            }
            TemplateError::Invalid { file, why } if file.is_empty() => {
                TemplateError::Invalid { file: f, why }
            }
            other => other,
        }
    }

    /// The same problem as a [`ProfileError`] of `templates/<file>`.
    pub fn to_profile_error(&self) -> ProfileError {
        let file = |f: &str| format!("templates/{f}");
        match self {
            TemplateError::UnknownVariable { file: f, var } => {
                let mut e =
                    ProfileError::new(&file(f), None, format!("unknown variable {{{var}}}"));
                let all = CONTRACT_VARS
                    .iter()
                    .chain(REVIEWER_PROMPT_VARS)
                    .chain(PR_PROMPT_VARS)
                    .chain(SANDBOX_VARS)
                    .chain(BRIEF_VARS)
                    .copied();
                if let Some(s) = closest(var, all) {
                    e = e.suggest(s);
                }
                e
            }
            TemplateError::EmptyValue { file: f, var } => {
                ProfileError::new(&file(f), None, format!("{{{var}}} has no value"))
            }
            TemplateError::MissingFile(f) => ProfileError::new(&file(f), None, "missing file"),
            TemplateError::UnknownFragment { file: f, name } => {
                let mut e = ProfileError::new(
                    &file(f),
                    None,
                    format!("unknown fragment {{fragment:{name}}}"),
                );
                if let Some(s) = closest(name, FRAGMENTS.iter().copied()) {
                    e = e.suggest(format!("fragment:{s}"));
                }
                e
            }
            TemplateError::Invalid { file: f, why } => {
                ProfileError::new(&file(f), None, why.clone())
            }
        }
    }
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_profile_error())
    }
}

impl std::error::Error for TemplateError {}

/// Strict rendering: every `{[a-z_]+}` must be in `allowed` and have a non-empty value in
/// `vars`. Other braces are literal. Values are inserted as they are, never rendered again.
pub fn render(
    text: &str,
    allowed: &[&str],
    vars: &BTreeMap<&str, String>,
) -> Result<String, TemplateError> {
    let mut out = String::with_capacity(text.len());
    for t in tokens(text) {
        match t {
            Token::Lit(l) => out.push_str(l),
            Token::Var(v) => {
                if !allowed.contains(&v) {
                    return Err(TemplateError::UnknownVariable {
                        file: String::new(),
                        var: v.to_string(),
                    });
                }
                match vars.get(v) {
                    Some(value) if !value.is_empty() => out.push_str(value),
                    _ => {
                        return Err(TemplateError::EmptyValue {
                            file: String::new(),
                            var: v.to_string(),
                        })
                    }
                }
            }
        }
    }
    Ok(out)
}

/// What a contract and a first prompt are rendered for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractCtx {
    /// herd's session id (fixed at submit).
    pub session: String,
    /// The manifest id.
    pub harness: String,
    /// The harness session id when known (pre-assigned).
    pub harness_session: Option<String>,
    /// The role.
    pub role: Role,
    /// The herdr agent name.
    pub name: String,
    /// Plan id.
    pub plan: Option<String>,
    /// Plan title.
    pub plan_title: Option<String>,
    /// Item id `plan/key`.
    pub item: Option<String>,
    /// Item key.
    pub item_key: Option<String>,
    /// Item title.
    pub item_title: Option<String>,
    /// The item's done rule (`pr_merged`, …): chooses the flow fragment.
    pub done_rule: Option<String>,
    /// `owner/name`.
    pub repo: Option<String>,
    /// The item's note.
    pub note_path: Option<String>,
    /// The planner's agent name.
    pub planner_name: Option<String>,
    /// The planner's harness: with the same harness and a `peer_tool`, `peer_shortcut` is
    /// included.
    pub planner_harness: Option<String>,
    /// The PR reference (reviewer, PR sessions).
    pub pr: Option<String>,
    /// The head commit (reviewer).
    pub head_sha: Option<String>,
    /// The worktree path, from `wt` (reviewer, PR sessions).
    pub worktree: Option<String>,
    /// The branch (PR sessions).
    pub branch: Option<String>,
}

impl ContractCtx {
    /// A context with only the four values every session has.
    pub fn new(session: &str, harness: &str, role: Role, name: &str) -> ContractCtx {
        ContractCtx {
            session: session.to_string(),
            harness: harness.to_string(),
            harness_session: None,
            role,
            name: name.to_string(),
            plan: None,
            plan_title: None,
            item: None,
            item_key: None,
            item_title: None,
            done_rule: None,
            repo: None,
            note_path: None,
            planner_name: None,
            planner_harness: None,
            pr: None,
            head_sha: None,
            worktree: None,
            branch: None,
        }
    }
}

/// What `{slug}` in a branch name is made from: the item's title, or for an item a tracker
/// made (`extra.intake_url`, `extra.linear_url`) its key, since that title was written by
/// whoever can write on the issue and the branch name reaches the pull request prompts.
pub fn branch_title<'a>(title: &'a str, key: &'a str, extra: &serde_json::Value) -> &'a str {
    if ["intake", "linear"]
        .iter()
        .any(|t| extra.get(format!("{t}_url")).is_some())
    {
        key
    } else {
        title
    }
}

/// The item's title as an agent may read it (`{item_title}`, the judge's input, the
/// supervisor's input): `title`, unless someone outside herd wrote it. An item a tracker made
/// (`extra.intake_url`, `extra.linear_url`) has the issue's title, written by whoever can write
/// on the issue: herd's own words name the issue, and the agent reads the title in the item's
/// note, quoted. An item a pull request session made (`extra.pr_ref`) has the title of the PR,
/// written by whoever opened it: herd's own words name the PR. None: no title.
pub fn title_for_agents(title: &str, key: &str, extra: &serde_json::Value) -> Option<String> {
    let text = |k: &str| extra.get(k).and_then(serde_json::Value::as_str);
    let tracker = ["intake", "linear"]
        .iter()
        .find(|t| extra.get(format!("{t}_url")).is_some());
    let (named, unnamed, reference, rest) = match (text("pr_ref"), tracker) {
        (Some(pr), _) => (
            "the pull request",
            "a pull request",
            pr,
            "is on the pull request",
        ),
        (None, Some(t)) => (
            "the issue",
            "an issue",
            text(&format!("{t}_ref")).unwrap_or(key),
            "is quoted in the item's note",
        ),
        (None, None) => return Some(title.to_string()).filter(|t| !t.is_empty()),
    };
    let plain = !reference.is_empty()
        && reference.len() <= 140
        && reference
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | '#'));
    let what = if plain {
        format!("{named} {reference}")
    } else {
        unnamed.to_string()
    };
    Some(format!(
        "{what}; its title was written outside herd and {rest}"
    ))
}

/// The contract's first line.
pub fn contract_header(session: &str, harness: &str, harness_session: Option<&str>) -> String {
    format!(
        "<!-- herd: session={session} harness={harness} harness_session={} -->",
        harness_session.unwrap_or("-")
    )
}

/// Reads the contract's first line back: `(session, harness, harness_session)`.
pub fn parse_contract_header(first_line: &str) -> Option<(String, String, Option<String>)> {
    let line = first_line.trim_end_matches(['\r', '\n']);
    let inner = line.strip_prefix("<!-- herd: ")?.strip_suffix(" -->")?;
    let mut parts = inner.split(' ');
    let session = parts.next()?.strip_prefix("session=")?;
    let harness = parts.next()?.strip_prefix("harness=")?;
    let hs = parts.next()?.strip_prefix("harness_session=")?;
    if parts.next().is_some() || session.is_empty() || harness.is_empty() || hs.is_empty() {
        return None;
    }
    let hs = (hs != "-").then(|| hs.to_string());
    Some((session.to_string(), harness.to_string(), hs))
}

fn contract_vars(
    m: &Manifest,
    p: &ProfileToml,
    ctx: &ContractCtx,
) -> BTreeMap<&'static str, String> {
    let opt = |v: &Option<String>| {
        v.clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| NONE_TEXT.to_string())
    };
    let or_none = |s: &str| {
        if s.is_empty() {
            NONE_TEXT.to_string()
        } else {
            s.to_string()
        }
    };
    BTreeMap::from([
        ("name", ctx.name.clone()),
        ("role", ctx.role.as_str().to_string()),
        ("plan", opt(&ctx.plan)),
        ("plan_title", opt(&ctx.plan_title)),
        ("item", opt(&ctx.item)),
        ("item_key", opt(&ctx.item_key)),
        ("item_title", opt(&ctx.item_title)),
        ("done_rule", opt(&ctx.done_rule)),
        ("repo", opt(&ctx.repo)),
        ("note_path", opt(&ctx.note_path)),
        ("planner_name", opt(&ctx.planner_name)),
        (
            "ticket_pattern",
            if p.tickets.kind == "pattern" {
                or_none(&p.tickets.pattern)
            } else {
                NONE_TEXT.to_string()
            },
        ),
        ("branch_template", or_none(&p.git.branch_template)),
        ("update", or_none(&p.git.update)),
        ("never_mention", or_none(&p.review.never_mention.join(", "))),
        ("peer_tool", or_none(&m.wake.peer_tool)),
    ])
}

/// A piece of a contract text: literal template text or a fragment token.
enum Piece<'a> {
    Text(&'a str),
    Fragment(&'a str),
}

fn pieces(text: &str) -> Vec<Piece<'_>> {
    const OPEN: &str = "{fragment:";
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find(OPEN) {
        let after = &rest[i + OPEN.len()..];
        let len = after
            .bytes()
            .take_while(|b| {
                b.is_ascii_lowercase()
                    || *b == b'_'
                    || b.is_ascii_digit()
                    || *b == b'/'
                    || *b == b'-'
            })
            .count();
        if after.as_bytes().get(len) == Some(&b'}') && len > 0 {
            if i > 0 {
                out.push(Piece::Text(&rest[..i]));
            }
            out.push(Piece::Fragment(&after[..len]));
            rest = &after[len + 1..];
        } else {
            out.push(Piece::Text(&rest[..i + OPEN.len()]));
            rest = after;
        }
    }
    if !rest.is_empty() {
        out.push(Piece::Text(rest));
    }
    out
}

/// The file a fragment comes from when its built-in condition holds; `None` when it is
/// left out (profile.md section 5's table).
fn fragment_file(
    name: &str,
    m: &Manifest,
    ctx: &ContractCtx,
    done: Option<DoneRule>,
) -> Result<Option<String>, TemplateError> {
    let inc = match name {
        "pr_flow" => done == Some(DoneRule::PrMerged),
        "direct_flow" => done == Some(DoneRule::CommitOnDefault),
        "research_flow" => done == Some(DoneRule::ReportAccepted),
        "peer_shortcut" => {
            !m.wake.peer_tool.is_empty() && ctx.planner_harness.as_deref() == Some(m.id.as_str())
        }
        "wait" => {
            return Ok((!m.wake.wait_loop.is_empty())
                .then(|| format!("contracts/fragments/wait/{}.md", m.wake.wait_loop)))
        }
        other => {
            return Err(TemplateError::UnknownFragment {
                file: String::new(),
                name: other.to_string(),
            })
        }
    };
    Ok(inc.then(|| format!("contracts/fragments/{name}.md")))
}

/// Collapses runs of blank lines left by fragments that were left out, and ends the text
/// with exactly one newline.
fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut newlines = 0;
    for c in text.trim_end().chars() {
        if c == '\n' {
            newlines += 1;
            if newlines > 2 {
                continue;
            }
        } else {
            newlines = 0;
        }
        out.push(c);
    }
    out.push('\n');
    out
}

/// The role contract: the header line, then `contracts/<role>.md` with its fragments
/// (profile.md section 5). The primer is not part of it (the hook prints it before).
/// Optional values that are not known render as [`NONE_TEXT`].
pub fn render_contract(
    t: &Templates,
    m: &Manifest,
    p: &ProfileToml,
    ctx: &ContractCtx,
) -> Result<String, TemplateError> {
    let rel = format!("contracts/{}.md", ctx.role);
    let text = t
        .get(&rel)
        .ok_or_else(|| TemplateError::MissingFile(rel.clone()))?;
    let vars = contract_vars(m, p, ctx);
    let done = match ctx.done_rule.as_deref() {
        None | Some("") => None,
        Some(d) => Some(DoneRule::parse(d).map_err(|_| TemplateError::Invalid {
            file: rel.clone(),
            why: format!("{d:?} is not a done rule"),
        })?),
    };
    let mut body = String::new();
    for piece in pieces(text) {
        match piece {
            Piece::Text(s) => {
                body.push_str(&render(s, CONTRACT_VARS, &vars).map_err(|e| e.in_file(&rel))?)
            }
            Piece::Fragment(name) => {
                let Some(frel) = fragment_file(name, m, ctx, done).map_err(|e| e.in_file(&rel))?
                else {
                    continue;
                };
                let ftext = t
                    .get(&frel)
                    .ok_or_else(|| TemplateError::MissingFile(frel.clone()))?;
                if ftext.contains("{fragment:") {
                    return Err(TemplateError::Invalid {
                        file: frel,
                        why: "a fragment may not include another fragment".into(),
                    });
                }
                let rendered = render(ftext, CONTRACT_VARS, &vars).map_err(|e| e.in_file(&frel))?;
                body.push_str(rendered.trim_end_matches('\n'));
            }
        }
    }
    let header = contract_header(&ctx.session, &ctx.harness, ctx.harness_session.as_deref());
    Ok(format!("{header}\n{}", tidy(&body)))
}

/// The last whitespace-separated token is a `$word` or `@word` (Codex does not submit
/// such a line, harness.md T5).
pub fn ends_in_sigil_token(text: &str) -> bool {
    text.split_whitespace().next_back().is_some_and(|w| {
        let mut c = w.chars();
        matches!(c.next(), Some('$' | '@'))
            && c.next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '{')
    })
}

fn opt_var(vars: &mut BTreeMap<&'static str, String>, k: &'static str, v: &Option<String>) {
    if let Some(v) = v.as_ref().filter(|v| !v.is_empty()) {
        vars.insert(k, v.clone());
    }
}

/// The first prompt of a session: `prompts/<role>.md` for worker, planner, reviewer and
/// desk, with `{contract_file}` = `contract_file` (the caller passes
/// `Home::contract_file(session)`). A routine's prompt comes from its rule.
pub fn render_first_prompt(
    t: &Templates,
    role: Role,
    ctx: &ContractCtx,
    contract_file: &Path,
) -> Result<String, TemplateError> {
    let (rel, allowed) = match role {
        Role::Worker | Role::Planner | Role::Desk => (format!("prompts/{role}.md"), PROMPT_VARS),
        Role::Reviewer => ("prompts/reviewer.md".to_string(), REVIEWER_PROMPT_VARS),
        Role::Routine => {
            return Err(TemplateError::Invalid {
                file: "prompts/".into(),
                why: "a routine's first prompt is the prompt file its rule names".into(),
            })
        }
    };
    let text = t
        .get(&rel)
        .ok_or_else(|| TemplateError::MissingFile(rel.clone()))?;
    let cf = contract_file.to_str().unwrap_or_default();
    if let Some(why) = path_problem(cf, true) {
        return Err(TemplateError::Invalid {
            file: rel,
            why: format!("contract_file: {why}"),
        });
    }
    let mut vars = BTreeMap::from([("contract_file", cf.to_string())]);
    opt_var(&mut vars, "item", &ctx.item);
    opt_var(&mut vars, "plan", &ctx.plan);
    opt_var(&mut vars, "note_path", &ctx.note_path);
    opt_var(&mut vars, "pr", &ctx.pr);
    opt_var(&mut vars, "head_sha", &ctx.head_sha);
    opt_var(&mut vars, "worktree", &ctx.worktree);
    let out = render(text, allowed, &vars).map_err(|e| e.in_file(&rel))?;
    if ends_in_sigil_token(&out) {
        return Err(TemplateError::Invalid {
            file: rel,
            why: "a typed text may not end in a $word or @word token".into(),
        });
    }
    Ok(out)
}

/// The first prompt of a routine: the prompt file its rule names (`prompts/<name>.md`,
/// profile.md section 6, C3), rendered strictly with the variables of PR and routine prompts
/// that have a value (a routine has none of its own: no repository, PR, branch or item, so a
/// prompt that names one fails). No typed text ends in a `$word` or `@word` token.
pub fn render_routine_prompt(
    t: &Templates,
    rel: &str,
    ctx: &ContractCtx,
) -> Result<String, TemplateError> {
    if !rel.starts_with("prompts/") || rel.contains("..") || !rel.ends_with(".md") {
        return Err(TemplateError::Invalid {
            file: rel.to_string(),
            why: "a routine prompt is a .md file under prompts/".into(),
        });
    }
    let text = t
        .get(rel)
        .ok_or_else(|| TemplateError::MissingFile(rel.to_string()))?;
    let mut vars = BTreeMap::new();
    opt_var(&mut vars, "repo", &ctx.repo);
    opt_var(&mut vars, "item", &ctx.item);
    let out = render(text, PR_PROMPT_VARS, &vars).map_err(|e| e.in_file(rel))?;
    if ends_in_sigil_token(&out) {
        return Err(TemplateError::Invalid {
            file: rel.to_string(),
            why: "a typed text may not end in a $word or @word token".into(),
        });
    }
    Ok(out)
}

/// The worktree in a PR session's first prompt before it exists: the prompt is rendered when
/// the command is made (what the owner approves is what is typed) and `wt` names the path
/// only when it makes the worktree, so the executor puts `wt`'s path where this stands.
pub const WORKTREE_MARK: &str = "{worktree}";

/// The first prompt of a PR session (`pr_session.start`): `prompts/pr-<task>.md` with
/// `{repo}`, `{pr}`, `{branch}`, `{worktree}` and `{item}`; task `review` starts a reviewer
/// with `prompts/reviewer.md` (`{contract_file}`, `{item}`, `{pr}`, `{head_sha}`,
/// `{worktree}`). Strict as every first prompt; no typed text ends in a `$word` or `@word`.
pub fn render_pr_prompt(
    t: &Templates,
    task: &str,
    ctx: &ContractCtx,
    contract_file: &Path,
) -> Result<String, TemplateError> {
    if task == "review" {
        return render_first_prompt(t, Role::Reviewer, ctx, contract_file);
    }
    let rel = format!("prompts/pr-{task}.md");
    let text = t
        .get(&rel)
        .ok_or_else(|| TemplateError::MissingFile(rel.clone()))?;
    let mut vars = BTreeMap::new();
    opt_var(&mut vars, "repo", &ctx.repo);
    opt_var(&mut vars, "pr", &ctx.pr);
    opt_var(&mut vars, "branch", &ctx.branch);
    opt_var(&mut vars, "worktree", &ctx.worktree);
    opt_var(&mut vars, "item", &ctx.item);
    let out = render(text, PR_PROMPT_VARS, &vars).map_err(|e| e.in_file(&rel))?;
    if ends_in_sigil_token(&out) {
        return Err(TemplateError::Invalid {
            file: rel,
            why: "a typed text may not end in a $word or @word token".into(),
        });
    }
    Ok(out)
}

/// `{slug}` of a branch: the text in lower case, every run of other characters one `-`, at
/// most 40 characters, no `-` at either end.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let mut out: String = out.chars().take(40).collect();
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// The branch of a worktree herd makes for an item (`git.create = "herd"`, or a manifest that
/// starts in the worktree): `[git].branch_template` with `{user}`, `{ticket}`,
/// `{ticket_lower}`, `{slug}` (of the item's title, else its key), `{key}` and `{plan}`. A
/// variable without a value (no ticket) or a result that is no valid branch is an error.
pub fn render_branch(
    template: &str,
    user: &str,
    ticket: Option<&str>,
    key: &str,
    title: &str,
    plan: &str,
) -> Result<String, String> {
    let mut vars: BTreeMap<&str, String> = BTreeMap::new();
    vars.insert("user", user.to_string());
    if let Some(t) = ticket.filter(|t| !t.is_empty()) {
        vars.insert("ticket", t.to_string());
        vars.insert("ticket_lower", t.to_lowercase());
    }
    vars.insert(
        "slug",
        if slug(title).is_empty() {
            slug(key)
        } else {
            slug(title)
        },
    );
    vars.insert("key", key.to_string());
    vars.insert("plan", plan.to_string());
    let allowed = ["user", "ticket", "ticket_lower", "slug", "key", "plan"];
    let b = render(template, &allowed, &vars).map_err(|e| match e {
        TemplateError::EmptyValue { var, .. } => {
            format!("git.branch_template needs {{{var}}}, which the item has no value for")
        }
        other => format!("git.branch_template: {other}"),
    })?;
    herd_protocol::ids::branch(&b).map_err(|e| format!("branch {b:?}: {e}"))?;
    Ok(b)
}

/// The variables a template file may use, by its path under `templates/`; `None` for a
/// path that is no template herd knows.
pub fn allowed_vars(rel: &str) -> Option<&'static [&'static str]> {
    Some(match rel {
        "primer.md" | "nudges/pointer.txt" | "nudges/adopted.txt" => &[],
        r if r.starts_with("contracts/") && r.ends_with(".md") => CONTRACT_VARS,
        r if r.starts_with("nudges/") && r.ends_with(".txt") => NUDGE_VARS,
        "prompts/reviewer.md" => REVIEWER_PROMPT_VARS,
        "prompts/worker.md" | "prompts/planner.md" | "prompts/desk.md" => PROMPT_VARS,
        r if r.starts_with("prompts/") && r.ends_with(".md") => PR_PROMPT_VARS,
        r if sandbox_harness(r).is_some() => SANDBOX_VARS,
        BRIEF => BRIEF_VARS,
        _ => return None,
    })
}

/// The desk brief (profile.md section 5, "The desk brief"): `brief.md` rendered with `vars`
/// ([`BRIEF_VARS`]); `Ok(None)` when the profile has no `brief.md`. Values are inserted as they
/// are: the brief is a file for the owner and the owner's assistant, never typed into a pane.
pub fn render_brief(
    t: &Templates,
    vars: &BTreeMap<&str, String>,
) -> Result<Option<String>, TemplateError> {
    let Some(text) = t.get(BRIEF) else {
        return Ok(None);
    };
    render(text, BRIEF_VARS, vars)
        .map(Some)
        .map_err(|e| e.in_file(BRIEF))
}

/// The template of a harness's sandbox settings.
pub fn sandbox_rel(harness: &str) -> String {
    format!("sandbox/{harness}.json")
}

/// The harness a `sandbox/<harness>.json` path is for.
fn sandbox_harness(rel: &str) -> Option<&str> {
    let h = rel.strip_prefix("sandbox/")?.strip_suffix(".json")?;
    herd_protocol::ids::harness_id(h).is_ok().then_some(h)
}

/// The sandbox settings of a start in a dim or dark lane (profile.md section 5, "Sandbox"):
/// `sandbox/<harness>.json` rendered with `vars`, each value escaped for a JSON string. The
/// result must confine the harness, so a template can't make a dim lane mean nothing: for
/// its own sandbox ([`SandboxKind::Own`]) a JSON object that switches it on (`"sandbox":
/// {"enabled": true}`), for `srt` settings with the lists `srt` requires and no key that
/// turns its rules off.
pub fn render_sandbox(
    t: &Templates,
    harness: &str,
    kind: SandboxKind,
    vars: &BTreeMap<&str, String>,
) -> Result<String, TemplateError> {
    let rel = sandbox_rel(harness);
    let text = t
        .get(&rel)
        .ok_or_else(|| TemplateError::MissingFile(rel.clone()))?;
    let escaped: BTreeMap<&str, String> = vars
        .iter()
        .map(|(k, v)| {
            let quoted = serde_json::to_string(v).unwrap_or_default();
            let inner = quoted
                .strip_prefix('"')
                .and_then(|q| q.strip_suffix('"'))
                .unwrap_or_default();
            (*k, inner.to_string())
        })
        .collect();
    let out = render(text, SANDBOX_VARS, &escaped).map_err(|e| e.in_file(&rel))?;
    match sandbox_problem(&out, kind) {
        Some(why) => Err(TemplateError::Invalid { file: rel, why }),
        None => Ok(out),
    }
}

/// Why rendered sandbox settings can't be passed: not JSON, or settings that don't confine.
fn sandbox_problem(rendered: &str, kind: SandboxKind) -> Option<String> {
    use serde_json::Value;
    let v: Value = match serde_json::from_str(rendered) {
        Ok(v) => v,
        Err(e) => return Some(format!("not JSON: {e}")),
    };
    match kind {
        SandboxKind::Own => {
            (v.pointer("/sandbox/enabled") != Some(&Value::Bool(true))).then(|| {
                "the settings must switch the sandbox on: \"sandbox\": {\"enabled\": true}".into()
            })
        }
        SandboxKind::Srt => {
            for list in [
                "network.allowedDomains",
                "network.deniedDomains",
                "filesystem.denyRead",
                "filesystem.allowWrite",
                "filesystem.denyWrite",
            ] {
                let at = format!("/{}", list.replace('.', "/"));
                if !v.pointer(&at).is_some_and(Value::is_array) {
                    return Some(format!("srt's settings need {list} as a list"));
                }
            }
            let allow = Value::String("allow".into());
            if v.get("default") == Some(&allow) || v.pointer("/filesystem/default") == Some(&allow)
            {
                return Some("\"default\": \"allow\" would lift srt's rules".into());
            }
            if v.pointer("/filesystem/disabled") == Some(&Value::Bool(true)) {
                return Some("\"disabled\": true would turn srt's file rules off".into());
            }
            None
        }
    }
}

/// Which settings a sandbox template holds, read from the text alone: Claude Code's keep
/// theirs under `"sandbox"`, `srt`'s have no such key.
fn sandbox_kind_of(text: &str) -> SandboxKind {
    let own = serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .is_some_and(|v| v.get("sandbox").is_some());
    if own {
        SandboxKind::Own
    } else {
        SandboxKind::Srt
    }
}

/// Example values of [`SANDBOX_VARS`], for checking a template before any start.
fn sandbox_sample() -> BTreeMap<&'static str, String> {
    SANDBOX_VARS
        .iter()
        .map(|v| (*v, format!("/home/user/{v}")))
        .collect()
}

/// A typed template: nudges, the pointer line, first prompts.
fn is_typed(rel: &str) -> bool {
    rel.starts_with("nudges/") || rel.starts_with("prompts/")
}

/// Checks of one template that need no other file: known path, known variables, fragments
/// only in role contracts and only built-in ones, no typed text ending in a `$word` or
/// `@word` token, the pointer line rules.
pub fn check_file(rel: &str, text: &str) -> Vec<ProfileError> {
    let mut out = Vec::new();
    let file = format!("templates/{rel}");
    let Some(allowed) = allowed_vars(rel) else {
        out.push(ProfileError::new(
            &file,
            None,
            "not a template herd knows (profile.md section 5)",
        ));
        return out;
    };
    let is_role_contract =
        rel.starts_with("contracts/") && !rel.starts_with("contracts/fragments/");
    for piece in pieces(text) {
        match piece {
            Piece::Fragment(name) => {
                if !is_role_contract || !FRAGMENTS.contains(&name) {
                    out.push(
                        TemplateError::UnknownFragment {
                            file: rel.to_string(),
                            name: name.to_string(),
                        }
                        .to_profile_error(),
                    );
                }
            }
            Piece::Text(s) => {
                for t in tokens(s) {
                    if let Token::Var(v) = t {
                        if !allowed.contains(&v) {
                            out.push(
                                TemplateError::UnknownVariable {
                                    file: rel.to_string(),
                                    var: v.to_string(),
                                }
                                .to_profile_error(),
                            );
                        }
                    }
                }
            }
        }
    }
    if is_typed(rel) && ends_in_sigil_token(text) {
        out.push(ProfileError::new(
            &file,
            None,
            "a typed text may not end in a $word or @word token",
        ));
    }
    if let Some(harness) = sandbox_harness(rel) {
        let one = Templates::from_map([(rel.to_string(), text.to_string())].into());
        match render_sandbox(&one, harness, sandbox_kind_of(text), &sandbox_sample()) {
            Ok(_) | Err(TemplateError::UnknownVariable { .. }) => {}
            Err(e) => out.push(e.to_profile_error()),
        }
    }
    if rel == "nudges/pointer.txt" {
        let line = text.strip_suffix('\n').unwrap_or(text);
        if line.is_empty() || line.contains('\n') || line.chars().count() > POINTER_MAX {
            out.push(ProfileError::new(
                &file,
                None,
                format!("the pointer is exactly one line of at most {POINTER_MAX} characters"),
            ));
        }
    }
    out
}

/// Files every profile must have (profile.md sections 5 and 8). The wait and peer fragments
/// are required by [`check`] when a manifest the profile allows names them.
pub const REQUIRED: &[&str] = &[
    "primer.md",
    "contracts/planner.md",
    "contracts/worker.md",
    "contracts/reviewer.md",
    "contracts/desk.md",
    "contracts/routine.md",
    "contracts/fragments/pr_flow.md",
    "contracts/fragments/direct_flow.md",
    "contracts/fragments/research_flow.md",
    "nudges/pointer.txt",
    "nudges/ci.txt",
    "nudges/conflict.txt",
    "nudges/comments.txt",
    "nudges/continue.txt",
    "nudges/report.txt",
    "nudges/adopted.txt",
    "prompts/worker.md",
    "prompts/planner.md",
    "prompts/reviewer.md",
    "prompts/desk.md",
];

/// A context with the longest value every id may have, for `config check`.
pub fn longest_ctx(role: Role, harness: &str, p: &ProfileToml) -> ContractCtx {
    let plan = format!("p{}", "x".repeat(39));
    let key = format!("K{}", "9".repeat(31));
    let owner = p
        .forge
        .owners
        .first()
        .cloned()
        .unwrap_or_else(|| "o".repeat(100));
    let repo = format!("{owner}/{}", "r".repeat(100));
    let branch = format!("b{}", "x".repeat(99));
    let mut c = ContractCtx::new(
        &format!("s_{}", "Z".repeat(26)),
        harness,
        role,
        &format!("h{}", "x".repeat(31)),
    );
    c.harness_session = Some("ffffffff-ffff-ffff-ffff-ffffffffffff".into());
    c.plan_title = Some("T".repeat(200));
    c.item = Some(format!("{plan}/{key}"));
    c.plan = Some(plan);
    c.item_key = Some(key);
    c.item_title = Some("T".repeat(200));
    c.repo = Some(repo.clone());
    c.note_path = Some(format!("{}/{}.md", p.paths.repos_root, "n".repeat(200)));
    c.planner_name = Some(format!("h{}", "x".repeat(31)));
    c.planner_harness = Some(harness.to_string());
    c.pr = Some(format!("{repo}#4294967295"));
    c.head_sha = Some("f".repeat(40));
    c.worktree = Some(format!(
        "{}/{}/{branch}",
        p.paths.worktrees_root,
        "r".repeat(100)
    ));
    c.branch = Some(branch);
    c
}

/// `config check` for templates: every required file exists, every file passes
/// [`check_file`], and every contract, first prompt and nudge renders against the longest
/// allowed ids, for every role, every harness the profile allows for it and every done rule.
pub fn check(t: &Templates, manifests: &Manifests, p: &ProfileToml) -> Vec<ProfileError> {
    let mut out = Vec::new();
    let push = |e: TemplateError, out: &mut Vec<ProfileError>| {
        let pe = e.to_profile_error();
        if !out.contains(&pe) {
            out.push(pe);
        }
    };
    for rel in REQUIRED {
        if t.get(rel).is_none() {
            push(TemplateError::MissingFile(rel.to_string()), &mut out);
        }
    }
    for (rel, text) in t.iter() {
        for e in check_file(rel, text) {
            if !out.contains(&e) {
                out.push(e);
            }
        }
    }
    // A wait fragment a manifest names is required whether or not a role contract uses it
    // (profile.md section 5: "a named file that is missing fails config check").
    for m in manifests.iter() {
        let allowed = Role::ALL
            .iter()
            .any(|r| p.roles.get(*r).allow.contains_key(&m.id));
        let rel = format!("contracts/fragments/wait/{}.md", m.wake.wait_loop);
        if allowed && !m.wake.wait_loop.is_empty() && t.get(&rel).is_none() {
            push(TemplateError::MissingFile(rel), &mut out);
        }
        // A sandbox template holds the settings of what confines its harness: Claude Code's
        // own, or srt's for a harness without `sandbox_args`.
        if t.get(&sandbox_rel(&m.id)).is_some() {
            if let Err(e) = render_sandbox(t, &m.id, m.sandbox_kind(), &sandbox_sample()) {
                if !matches!(e, TemplateError::UnknownVariable { .. }) {
                    push(e, &mut out);
                }
            }
        }
    }
    let contract_file =
        Path::new("/home/user/.herd/state/contracts/s_ZZZZZZZZZZZZZZZZZZZZZZZZZZ.md");
    for role in Role::ALL {
        let cfg = p.roles.get(*role);
        for harness in cfg.allow.keys() {
            let Some(m) = manifests.get(harness) else {
                out.push(ProfileError::new(
                    "profile.toml",
                    Some(&format!("roles.{role}.allow")),
                    format!("no manifest has the id {harness:?}"),
                ));
                continue;
            };
            let mut ctx = longest_ctx(*role, harness, p);
            for done in DoneRule::ALL {
                ctx.done_rule = Some(done.as_str().to_string());
                if t.get(&format!("contracts/{role}.md")).is_some() {
                    if let Err(e) = render_contract(t, m, p, &ctx) {
                        push(e, &mut out);
                    }
                }
            }
            if *role != Role::Routine && t.get(&format!("prompts/{role}.md")).is_some() {
                if let Err(e) = render_first_prompt(t, *role, &ctx, contract_file) {
                    push(e, &mut out);
                }
            }
        }
    }
    let ctx = longest_ctx(Role::Worker, "claude", p);
    let vars: BTreeMap<&str, String> = [
        ("item", ctx.item.clone()),
        ("pr", ctx.pr.clone()),
        ("repo", ctx.repo.clone()),
        ("branch", ctx.branch.clone()),
        ("worktree", ctx.worktree.clone()),
    ]
    .into_iter()
    .filter_map(|(k, v)| v.map(|v| (k, v)))
    .collect();
    for (rel, text) in t.iter() {
        let allowed = match allowed_vars(rel) {
            Some(a) if rel.starts_with("nudges/") => a,
            Some(a) if rel.starts_with("prompts/") && a == PR_PROMPT_VARS => a,
            _ => continue,
        };
        if let Err(e) = render(text, allowed, &vars) {
            push(e.in_file(rel), &mut out);
        }
    }
    out
}
