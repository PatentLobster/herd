//! The intake's Linear adapter (profile.md section 2, `[linear]`; data.md section 10b): herdd
//! polls Linear's GraphQL API for the issues delegated or assigned to herd's agent user in one
//! team. Through the port ([`super::Tracker`]) each issue becomes one item of `[linear] plan`,
//! with the issue's description in the item's note and the thin-issue rule, as any tracker's.
//!
//! Linear also has agent sessions, which GitHub issues don't, and they stay with this adapter,
//! outside the port: herd shows its view of each item on the issue's agent session (its plan,
//! the questions its worker asks with `herd ask`, and the end), and a stop the owner presses
//! there is the owner's `session.close` of the item's worker, through every check a click on
//! the board passes; a stop from anyone else is refused. Nothing listens for Linear: herd asks.
//!
//! Rules, each with a test (`intake::linear::tests`, `crates/herd/tests/a34_linear_intake.rs`,
//! `a51_linear_issue_text.rs`):
//!
//! - **The token.** Read from the source `[linear] token` names at each poll, through the
//!   executor (herd-exec's `ExecHandle::read_token`, as `[sandbox] gh_token` is), and handed
//!   only to curl's standard input ([`api`]). A source that fails reads nothing from Linear and
//!   raises one notice saying why. A token that belongs to another user than `[linear] agent`
//!   names does the same.
//! - **Items**, through the port: name `linear`, so the plan's source kind, the events'
//!   `source` and the notices' kind are `linear`, and the marks are `linear_url`,
//!   `linear_lost` and `linear_closed`. The key and ticket are the issue's identifier
//!   (`EX-123`), which is also its reference; every item is of `[linear] kind` and
//!   `[linear] repo`. Linear takes no status lines from the port: its agent session shows
//!   herd's progress instead.
//! - **An issue that leaves.** Completed, canceled, taken back from the agent, or gone: the
//!   port marks the item with the reason and closes it if it is still `todo`.
//! - **What Linear shows.** On the newest agent session of herd's app on the issue, once each:
//!   a `thought` when herd took the issue, an `elicitation` for each `herd ask` of the item's
//!   worker, and a `response` when the item is done or closed. herd's plan for the item
//!   (start, first version, ready gate, finish) is the session's plan, replaced when it
//!   changes. Each post appends `linear.posted`; one that fails is tried at the next poll.
//! - **Stops.** A prompt with the `stop` signal from the account `[linear] owner` names is
//!   the owner's own act on the web: herd files `session.close` of each live worker of the item
//!   as the owner, and that command goes through every check (pause, a take over, `off`). From
//!   anyone else herd refuses it and raises a notice. Either way herd answers once, with a
//!   `response`, appends `linear.stop_asked`, and puts nothing more on that session. A stop
//!   older than the item is never acted on.

mod api;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use herd_profile::files::TokenSource;
use herd_protocol::types::CmdSubmitParams;
use herd_protocol::{
    CommandKind, DoneRule, EventKind, ItemState, Ms, Role, SessionState, SourceKind,
};
use herd_store::model::{
    EventDraft, IncidentSource, Item, ItemFilter, Origin, SessionFilter, Subject,
};
use serde_json::{json, Map, Value};

use super::{Intake, Left, Ticket, Tracker};
use crate::state::{lock, Shared};
use crate::wire::Caller;

pub(crate) use api::{Activity, Issue, Looked, Prompt, Session as AgentSession, Viewer};

/// The notice kind of everything this adapter raises itself.
const NOTICE: &str = "linear";

/// The most issue numbers herd looks up in one call: Linear's page.
const LOOKUP_MAX: usize = 100;

/// Where herdd finds Linear (a field of [`crate::DaemonConfig`]).
#[derive(Clone, Debug)]
pub struct LinearSetup {
    /// Linear's GraphQL endpoint: Linear's own unless a test points it at a fake.
    pub endpoint: String,
    /// Overrides `[linear] poll_s` (tests).
    pub poll_override: Option<Duration>,
}

impl Default for LinearSetup {
    fn default() -> Self {
        LinearSetup {
            endpoint: api::ENDPOINT.to_string(),
            poll_override: None,
        }
    }
}

/// What herdd keeps for the Linear adapter between polls.
pub(crate) struct LinearState {
    setup: LinearSetup,
    /// The plan herd last put on each agent session. A herdd restart puts each once again.
    plans: Mutex<HashMap<String, Value>>,
}

impl LinearState {
    pub(crate) fn new(setup: LinearSetup) -> LinearState {
        LinearState {
            setup,
            plans: Mutex::new(HashMap::new()),
        }
    }
}

/// `[linear]` of the acknowledged profile, read for one poll.
#[derive(Clone, Debug)]
pub(crate) struct Cfg {
    pub(crate) team: String,
    pub(crate) agent: String,
    pub(crate) owner: String,
    pub(crate) repo: Option<String>,
    pub(crate) intake: Intake,
    token: Option<TokenSource>,
    poll: Duration,
}

/// The adapter's settings; None while it is off (no acknowledged profile, no team).
fn config(shared: &Shared) -> Option<Cfg> {
    let profile = shared.profile();
    if !profile.acked {
        return None;
    }
    let p = profile.profile.as_ref()?;
    let l = &p.linear;
    if l.team.is_empty() {
        return None;
    }
    Some(Cfg {
        team: l.team.clone(),
        agent: l.agent.clone(),
        owner: l.owner.clone(),
        repo: Some(l.repo.clone()).filter(|r| !r.is_empty()),
        intake: intake(&l.team, &l.plan, &l.kind, &p.forge.host),
        token: l.token.clone(),
        poll: Duration::from_secs(u64::from(l.poll_s.max(10))),
    })
}

/// The core's view of this tracker: name `linear`, the plan `[linear] plan`, read from the
/// team, keyed by the issues' identifiers.
pub(crate) fn intake(team: &str, plan: &str, kind: &str, host: &str) -> Intake {
    Intake {
        source: SourceKind::Linear,
        keyed_by_ref: true,
        plan: plan.to_string(),
        title: format!("Linear {team}"),
        source_ref: team.to_string(),
        done_rule: DoneRule::from_input_kind(kind).unwrap_or(DoneRule::PrMerged),
        host: host.to_string(),
        retake: "take the issue off herd's agent until herd closes its item, then hand it to \
                 the agent again"
            .into(),
    }
}

/// Polls Linear while herdd runs: at once when an acknowledged profile turns `[linear]` on or
/// changes it, then every `[linear] poll_s`.
pub(crate) async fn run(shared: Arc<Shared>) {
    super::keep(shared, NOTICE, |shared| async move {
        let Some(cfg) = config(&shared) else {
            return (Err(None), Duration::from_secs(60));
        };
        let outcome = poll(&shared, &cfg).await.map_err(Some);
        let wait = shared.intake.linear.setup.poll_override.unwrap_or(cfg.poll);
        (outcome, wait)
    })
    .await;
}

/// Runs one blocking call of the client on a thread of its own.
async fn blocking<T, F>(client: &Arc<api::Client>, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&api::Client) -> Result<T, String> + Send + 'static,
{
    let c = client.clone();
    tokio::task::spawn_blocking(move || f(&c))
        .await
        .map_err(|e| format!("a call to Linear was lost: {e}"))?
}

/// One poll: the token, then the issues through the port, then the agent sessions: the stops
/// first, then what Linear shows.
async fn poll(shared: &Arc<Shared>, cfg: &Cfg) -> Result<(), String> {
    let source = cfg.token.clone().ok_or_else(|| {
        "herd reads nothing from Linear: profile.toml names no [linear] token".to_string()
    })?;
    let exec = shared
        .executor()
        .cloned()
        .ok_or_else(|| "herd reads nothing from Linear: no executor runs".to_string())?;
    let token = exec
        .token(source, "[linear] token".into())
        .await
        .map_err(|why| format!("herd reads nothing from Linear: {why}"))?;
    let client = Arc::new(api::Client::new(
        shared.intake.linear.setup.endpoint.clone(),
        token,
    ));
    let tracker = Arc::new(LinearIssues::new(client.clone(), cfg));
    super::poll(shared, &cfg.intake, tracker.clone()).await?;
    // The port read the issues as the agent user; its sessions are the ones herd shows on.
    let Some(viewer) = lock(&tracker.viewer).clone() else {
        return Ok(());
    };
    let sessions: Vec<AgentSession> = blocking(&client, |c| c.sessions())
        .await
        .map_err(|e| format!("herd could not read Linear's agent sessions: {e}"))?
        .into_iter()
        .filter(|s| s.app_user == viewer.id && !s.dismissed && s.issue.is_some())
        .collect();
    // Stops first, so nothing more goes to a stopped session; then what Linear shows.
    stops(shared, cfg, &client, &sessions).await?;
    show(shared, cfg, &client, &sessions).await
}

/// The token's user is the agent user the profile names (its name or display name).
pub(crate) fn is_agent(v: &Viewer, agent: &str) -> bool {
    let a = agent.trim();
    !a.is_empty() && (v.name.eq_ignore_ascii_case(a) || v.display_name.eq_ignore_ascii_case(a))
}

/// A stop from the owner's account: `[linear] owner` is its user id or display name.
pub(crate) fn is_owner(owner: &str, p: &Prompt) -> bool {
    let o = owner.trim();
    !o.is_empty() && (p.author_id == o || p.author_name == o)
}

// ------------------------------------------------------------------ the tracker

/// Linear's issues as the intake's tracker, as the token's user, in one team.
pub(crate) struct LinearIssues {
    client: Arc<api::Client>,
    team: String,
    agent: String,
    repo: Option<String>,
    /// The token's user, once a list has read it.
    viewer: Mutex<Option<Viewer>>,
}

impl LinearIssues {
    pub(crate) fn new(client: Arc<api::Client>, cfg: &Cfg) -> LinearIssues {
        LinearIssues {
            client,
            team: cfg.team.clone(),
            agent: cfg.agent.clone(),
            repo: cfg.repo.clone(),
            viewer: Mutex::new(None),
        }
    }
}

/// The ticket of one issue: its identifier is its reference and its key; its description is
/// its body. It carries no id, so the port posts no status line on it.
pub(crate) fn ticket(i: Issue, repo: Option<String>) -> Ticket {
    Ticket {
        reference: i.identifier.clone(),
        id: None,
        key: i.identifier,
        title: i.title,
        body: i.description,
        url: i.url,
        repo,
        taken_at: None,
        edited_at: None,
        refused: None,
    }
}

/// The number of `EX-123` in team `EX`.
pub(crate) fn number_of(identifier: &str, team: &str) -> Option<i64> {
    identifier
        .strip_prefix(team)?
        .strip_prefix('-')?
        .parse()
        .ok()
}

/// Why an issue left herd's list, from what Linear says of it now; None: it is still herd's.
pub(crate) fn why_lost(looked: Option<&Looked>) -> Option<&'static str> {
    match looked {
        None => Some("gone"),
        Some(l) if l.state_type == "completed" => Some("completed"),
        Some(l) if l.state_type == "canceled" => Some("canceled"),
        Some(l) if !l.mine => Some("undelegated"),
        Some(_) => None,
    }
}

/// What the core keeps of a reason: the word, and the words of a notice.
pub(crate) fn left(reason: &'static str) -> Left {
    let words = match reason {
        "completed" => "was completed",
        "canceled" => "was canceled",
        "undelegated" => "is no longer delegated or assigned to herd's agent",
        _ => "is gone: deleted, moved to another team, or out of the token's reach",
    };
    Left {
        reason,
        words: format!("{words} in Linear"),
        by_pr: false,
    }
}

impl Tracker for LinearIssues {
    fn list(&self) -> Result<Vec<Ticket>, String> {
        let (viewer, issues) = self
            .client
            .issues(&self.team)
            .map_err(|e| format!("herd could not read Linear: {e}"))?;
        if !is_agent(&viewer, &self.agent) {
            return Err(format!(
                "herd reads nothing from Linear: the token is {:?}'s, not the agent user [linear] agent names ({:?})",
                if viewer.display_name.is_empty() { &viewer.name } else { &viewer.display_name },
                self.agent
            ));
        }
        *lock(&self.viewer) = Some(viewer);
        Ok(issues
            .into_iter()
            .map(|i| ticket(i, self.repo.clone()))
            .collect())
    }

    /// One lookup of every issue whose identifier is of this team; an item of another team
    /// (the profile's team changed) is not read.
    fn read(&self, references: &[String]) -> Result<Vec<(String, Left)>, String> {
        let asked: Vec<(&String, i64)> = references
            .iter()
            .filter_map(|r| Some((r, number_of(r, &self.team)?)))
            .take(LOOKUP_MAX)
            .collect();
        if asked.is_empty() {
            return Ok(Vec::new());
        }
        let numbers: Vec<i64> = asked.iter().map(|(_, n)| *n).collect();
        let looked = self
            .client
            .lookup(&self.team, &numbers)
            .map_err(|e| format!("herd could not read Linear: {e}"))?;
        Ok(asked
            .into_iter()
            .filter_map(|(r, _)| {
                let reason = why_lost(looked.iter().find(|l| l.identifier == *r))?;
                Some((r.clone(), left(reason)))
            })
            .collect())
    }

    /// Never called: a Linear ticket carries no id. What herd does shows on the issue's
    /// agent session instead.
    fn post(&self, _id: &str, _text: &str) -> Result<(), String> {
        Err("herd posts no status line on a Linear issue".into())
    }
}

// ------------------------------------------------------------------ what Linear shows

/// herd's plan for an item, as an agent session's plan: four steps, each `pending`,
/// `inProgress`, `completed` or `canceled` (Linear's
/// [agent plans](https://linear.app/developers/agent-interaction)).
pub(crate) fn plan_of(item: &Item) -> Value {
    let pr = match (&item.repo, item.pr_number) {
        (Some(r), Some(n)) => Some(format!("{r}#{n}")),
        _ => None,
    };
    let second = match (item.done_rule, pr) {
        (DoneRule::PrMerged, Some(p)) => format!("Open a pull request ({p})"),
        (DoneRule::PrMerged, None) => "Open a pull request".to_string(),
        (DoneRule::ReportAccepted, _) => "File a report".to_string(),
        _ => "Put up a first version".to_string(),
    };
    let last = match item.done_rule {
        DoneRule::PrMerged => "Merge the pull request",
        DoneRule::CommitOnDefault => "Land the change",
        _ => "Finish",
    };
    let steps = [
        "Start a worker".to_string(),
        second,
        "Pass the ready gate".into(),
        last.into(),
    ];
    // How many steps are behind the item.
    let reached = match item.state {
        ItemState::Todo => 0,
        ItemState::Running => 1,
        ItemState::Blocked => match item.blocked_from {
            Some(ItemState::Draft) => 2,
            _ => 1,
        },
        ItemState::Draft => 2,
        ItemState::Ready => 3,
        ItemState::Done => 4,
        ItemState::Closed => {
            usize::from(item.started_at.is_some()) + usize::from(item.pr_number.is_some())
        }
    };
    let status = |i: usize| match item.state {
        _ if i < reached => "completed",
        ItemState::Closed => "canceled",
        ItemState::Todo => "pending",
        _ if i == reached => "inProgress",
        _ => "pending",
    };
    Value::Array(
        steps
            .iter()
            .enumerate()
            .map(|(i, s)| json!({"content": s, "status": status(i)}))
            .collect(),
    )
}

/// One thing to put on an agent session, and the counter that says herd put it.
#[derive(Clone, Debug)]
enum Post {
    Activity {
        what: &'static str,
        activity: Activity,
        counter: String,
    },
    Plan(Value),
}

/// What herd puts on one agent session now.
#[derive(Clone, Debug)]
struct Show {
    session: String,
    item: Item,
    posts: Vec<Post>,
}

/// The newest agent session of herd's app on each issue.
fn newest(sessions: &[AgentSession]) -> BTreeMap<String, &AgentSession> {
    let mut out: BTreeMap<String, &AgentSession> = BTreeMap::new();
    for s in sessions {
        let Some(issue) = &s.issue else { continue };
        match out.get(issue) {
            Some(o) if o.created_at >= s.created_at => {}
            _ => {
                out.insert(issue.clone(), s);
            }
        }
    }
    out
}

/// A session as a person reads it: its name, else its id.
fn name_of(s: &herd_store::model::Session) -> String {
    s.name.clone().unwrap_or_else(|| s.id.clone())
}

async fn show(
    shared: &Arc<Shared>,
    cfg: &Cfg,
    client: &Arc<api::Client>,
    sessions: &[AgentSession],
) -> Result<(), String> {
    let on: BTreeMap<String, String> = newest(sessions)
        .into_iter()
        .map(|(issue, s)| (issue, s.id.clone()))
        .collect();
    if on.is_empty() {
        return Ok(());
    }
    let plan = cfg.intake.plan.clone();
    let shows = shared
        .store
        .read(move |v| {
            let mut out = Vec::new();
            let asks: Vec<_> = v
                .open_incidents()?
                .into_iter()
                .filter(|i| i.kind == "session.blocked" && i.source_is(IncidentSource::Ask))
                .collect();
            for item in v.items(&ItemFilter {
                plan: Some(plan.clone()),
                states: Vec::new(),
            })? {
                let Some(sid) = on.get(&item.key) else { continue };
                let seen = |what: &str| -> herd_store::Result<bool> {
                    Ok(v.counter_latest(&format!("linear-{what}:{sid}"))?.is_some())
                };
                if seen("stopped")? {
                    continue;
                }
                let mut posts = Vec::new();
                if !seen("took")? {
                    posts.push(Post::Activity {
                        what: "thought",
                        activity: Activity {
                            kind: "thought",
                            body: format!(
                                "herd took this issue as item `{}`. Its plan shows here, and so does any question its worker asks.",
                                item.id
                            ),
                        },
                        counter: format!("linear-took:{sid}"),
                    });
                }
                let ended = seen("end")?;
                if !ended {
                    posts.push(Post::Plan(plan_of(&item)));
                }
                for i in &asks {
                    let Some(s) = i.session_id.as_deref().map(|id| v.session(id)).transpose()?.flatten() else {
                        continue;
                    };
                    if s.item_id.as_deref() != Some(item.id.as_str())
                        || s.role.as_deref() != Some(Role::Worker.as_str())
                        || s.state != SessionState::Live
                    {
                        continue;
                    }
                    let counter = format!("linear-ask:{sid}:{}", i.id);
                    if v.counter_latest(&counter)?.is_some() {
                        continue;
                    }
                    let q = s.blocked_text.clone().unwrap_or_else(|| "a question".into());
                    posts.push(Post::Activity {
                        what: "elicitation",
                        activity: Activity {
                            kind: "elicitation",
                            body: format!(
                                "{} asks: {q}\n\nAnswer it on herd's board. herd does not pass replies from Linear to its agents.",
                                name_of(&s)
                            ),
                        },
                        counter,
                    });
                }
                if !ended && matches!(item.state, ItemState::Done | ItemState::Closed) {
                    let body = if item.state == ItemState::Done {
                        format!("Done: item `{}` is done.", item.id)
                    } else {
                        format!("Closed: herd closed item `{}`.", item.id)
                    };
                    posts.push(Post::Activity {
                        what: "response",
                        activity: Activity {
                            kind: "response",
                            body,
                        },
                        counter: format!("linear-end:{sid}"),
                    });
                }
                out.push(Show {
                    session: sid.clone(),
                    item,
                    posts,
                });
            }
            Ok::<_, herd_store::Error>(out)
        })
        .await
        .map_err(|e| format!("herd could not read its items: {e}"))?;
    for s in shows {
        for p in s.posts {
            post(shared, client, &s.session, &s.item, p).await?;
        }
    }
    Ok(())
}

/// Puts one thing on an agent session, then records it. A plan goes only when it differs
/// from the last one herd put there.
async fn post(
    shared: &Arc<Shared>,
    client: &Arc<api::Client>,
    session: &str,
    item: &Item,
    p: Post,
) -> Result<(), String> {
    let sid = session.to_string();
    let (what, counter) = match p {
        Post::Plan(plan) => {
            if lock(&shared.intake.linear.plans).get(session) == Some(&plan) {
                return Ok(());
            }
            let (s2, p2) = (sid.clone(), plan.clone());
            blocking(client, move |c| c.plan(&s2, &p2))
                .await
                .map_err(|e| {
                    format!(
                        "herd could not show its plan for {} in Linear: {e}",
                        item.id
                    )
                })?;
            lock(&shared.intake.linear.plans).insert(sid.clone(), plan);
            ("plan", None)
        }
        Post::Activity {
            what,
            activity,
            counter,
        } => {
            let s2 = sid.clone();
            blocking(client, move |c| c.activity(&s2, &activity))
                .await
                .map_err(|e| {
                    format!(
                        "herd could not post to {}'s agent session in Linear: {e}",
                        item.id
                    )
                })?;
            (what, Some(counter))
        }
    };
    let subject = Subject {
        plan: Some(item.plan_id.clone()),
        item: Some(item.id.clone()),
        session: None,
    };
    let issue = item.key.clone();
    shared
        .store
        .write(Origin::herdd(), move |tx| {
            tx.annotate("source", "linear");
            if let Some(c) = &counter {
                let now = tx.now();
                tx.count(c, now)?;
            }
            tx.append_event(
                EventDraft::new(EventKind::LinearPosted)
                    .subject(subject)
                    .field("issue", issue)
                    .field("session", sid)
                    .field("activity", what),
            )?;
            Ok::<(), herd_store::Error>(())
        })
        .await
        .map_err(|e| format!("herd could not record a post to Linear: {e}"))
}

// ------------------------------------------------------------------ stops

/// A stop not answered yet, with what herd needs to answer it.
struct Stop {
    item: Item,
    session: String,
    prompt: Prompt,
    /// The item's live workers.
    workers: Vec<herd_store::model::Session>,
}

/// A Linear time in ms; None when herd can't read it.
fn ms_of(t: &str) -> Option<Ms> {
    herd_protocol::parse_ms(t).ok()
}

async fn stops(
    shared: &Arc<Shared>,
    cfg: &Cfg,
    client: &Arc<api::Client>,
    sessions: &[AgentSession],
) -> Result<(), String> {
    let asked: Vec<(String, String, Prompt)> = sessions
        .iter()
        .flat_map(|s| {
            s.prompts
                .iter()
                .filter(|p| p.signal.as_deref() == Some("stop"))
                .map(|p| (s.issue.clone().unwrap_or_default(), s.id.clone(), p.clone()))
        })
        .collect();
    if asked.is_empty() {
        return Ok(());
    }
    let plan = cfg.intake.plan.clone();
    let found = shared
        .store
        .read(move |v| {
            let mut out = Vec::new();
            for (issue, session, prompt) in asked {
                if v.counter_latest(&format!("linear-stop:{}", prompt.id))?
                    .is_some()
                {
                    continue;
                }
                let Some(item) = v.item(&format!("{plan}/{issue}"))? else {
                    continue;
                };
                // A stop from before herd took the issue is not about anything herd does.
                if ms_of(&prompt.created_at).is_some_and(|at| at < item.created_at) {
                    continue;
                }
                let workers = v
                    .sessions(&SessionFilter {
                        item: Some(item.id.clone()),
                        states: vec![SessionState::Live, SessionState::Starting],
                        ..SessionFilter::default()
                    })?
                    .into_iter()
                    .filter(|s| s.role.as_deref() == Some(Role::Worker.as_str()))
                    .collect();
                out.push(Stop {
                    item,
                    session,
                    prompt,
                    workers,
                });
            }
            Ok::<_, herd_store::Error>(out)
        })
        .await
        .map_err(|e| format!("herd could not read its items: {e}"))?;
    for s in found {
        stop(shared, cfg, client, s).await?;
    }
    Ok(())
}

/// Answers one stop: the owner's closes the item's workers through `cmd.submit` as the owner
/// on the web, anyone else's is refused. Then the record, then the answer in Linear.
async fn stop(
    shared: &Arc<Shared>,
    cfg: &Cfg,
    client: &Arc<api::Client>,
    s: Stop,
) -> Result<(), String> {
    let owner = is_owner(&cfg.owner, &s.prompt);
    let who = if s.prompt.author_name.is_empty() {
        "someone".to_string()
    } else {
        s.prompt.author_name.clone()
    };
    let mut closes: Vec<Value> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut notice = None;
    if !owner {
        lines.push(format!(
            "herd did not stop: a stop counts only from the owner's Linear account. The owner sees this request on herd's board, and {} goes on.",
            s.item.id
        ));
        notice = Some(format!(
            "{who} asked herd to stop {} from Linear. herd refused: a stop counts only from your Linear account ([linear] owner)",
            s.item.id
        ));
    } else if s.workers.is_empty() {
        lines.push(format!(
            "Nothing to stop: no worker of herd's runs for {}.",
            s.item.id
        ));
    } else {
        for w in &s.workers {
            let name = name_of(w);
            let mut params = Map::new();
            params.insert("session".into(), json!(w.id));
            let p = CmdSubmitParams {
                id: shared.new_command_id(),
                kind: CommandKind::SessionClose.as_str().to_string(),
                params,
                expires_at: None,
                wait_ms: None,
                dry_run: false,
            };
            match crate::submit::submit(shared, &Caller::owner(), p, None).await {
                Ok(v) => {
                    let c = v.get("command").cloned().unwrap_or(Value::Null);
                    let field =
                        |k: &str| c.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                    let (id, status, reason) = (field("id"), field("status"), field("reason"));
                    lines.push(match status.as_str() {
                        "approved" | "running" | "done" => {
                            format!("Stopping: herd closes {name} once its turn ends.")
                        }
                        "suggested" => format!(
                            "herd did not close {name} yet: the close waits for the owner on herd's board ({reason})."
                        ),
                        _ => format!("herd did not close {name}: {status} ({reason})."),
                    });
                    closes.push(
                        json!({"session": w.id, "command": id, "status": status, "reason": reason}),
                    );
                }
                Err(e) => {
                    lines.push(format!("herd did not close {name}: {}.", e.message));
                    closes.push(json!({"session": w.id, "error": e.code.as_str()}));
                }
            }
        }
    }
    let subject = Subject {
        plan: Some(s.item.plan_id.clone()),
        item: Some(s.item.id.clone()),
        session: None,
    };
    let (issue, session, activity, by) = (
        s.item.key.clone(),
        s.session.clone(),
        s.prompt.id.clone(),
        s.prompt.author_id.clone(),
    );
    let n = notice.clone();
    shared
        .store
        .write(Origin::herdd(), move |tx| {
            tx.annotate("source", "linear");
            let now = tx.now();
            tx.count(&format!("linear-stop:{activity}"), now)?;
            tx.count(&format!("linear-stopped:{session}"), now)?;
            tx.append_event(
                EventDraft::new(EventKind::LinearStopAsked)
                    .subject(subject.clone())
                    .field("issue", issue)
                    .field("session", session)
                    .field("activity", activity)
                    .field("by", by)
                    .field("owner", owner)
                    .field("closes", Value::Array(closes)),
            )?;
            if let Some(text) = n {
                tx.append_event(
                    EventDraft::new(EventKind::NoticeRaised)
                        .subject(subject)
                        .field("kind", NOTICE)
                        .field("text", text),
                )?;
            }
            Ok::<(), herd_store::Error>(())
        })
        .await
        .map_err(|e| format!("herd could not record a stop from Linear: {e}"))?;
    post(
        shared,
        client,
        &s.session,
        &s.item,
        Post::Activity {
            what: "response",
            activity: Activity {
                kind: "response",
                body: lines.join("\n\n"),
            },
            counter: format!("linear-end:{}", s.session),
        },
    )
    .await
}
