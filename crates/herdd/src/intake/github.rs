//! The intake's first adapter: GitHub issues, through the forge herd already has (`gh`, as
//! `[forge] account`, for `[forge] owners` only). An issue is handed to herd when it is open,
//! carries `[intake] label`, lives in a repository under `[forge] owners`, and the newest time
//! the label was put on it was by an account the owner trusts: `[forge] account`, or a login in
//! `[intake] labellers`. Anyone with triage rights can label an issue; only those hand herd
//! work. The status line is a comment by that account.

use std::sync::Arc;
use std::time::Duration;

use herd_forge::issues::{self, Issue};
use herd_forge::GitHub;
use herd_protocol::{DoneRule, SourceKind};

use super::{Intake, Left, Round, Ticket, Tracker};
use crate::state::Shared;

/// Pages of the search read per poll, 50 issues a page.
const MAX_PAGES: usize = 4;

/// The most issues that left the list herd reads again in one poll; the rest wait.
const MAX_READS: usize = 20;

/// `[intake]` and `[forge]` of the acknowledged profile, read for one poll.
#[derive(Clone, Debug)]
pub(crate) struct Cfg {
    pub(crate) label: String,
    pub(crate) host: String,
    pub(crate) account: String,
    pub(crate) owners: Vec<String>,
    pub(crate) labellers: Vec<String>,
    pub(crate) intake: Intake,
    poll: Duration,
}

/// The adapter's settings. Err(None): it is off. Err(Some(why)): it is on and can't run.
fn config(shared: &Shared) -> Result<Cfg, Option<String>> {
    let profile = shared.profile();
    if !profile.acked {
        return Err(None);
    }
    let Some(p) = profile.profile.as_ref() else {
        return Err(None);
    };
    let i = &p.intake;
    if i.label.is_empty() {
        return Err(None);
    }
    let f = &p.forge;
    if f.kind != "github" || f.account.is_empty() || f.owners.is_empty() {
        return Err(Some(
            "herd reads no issues: [intake] needs [forge] kind = \"github\" with an account and owners"
                .into(),
        ));
    }
    if shared.forge.setup.client.is_none() {
        return Err(Some(
            "herd reads no issues: there is no gh program on herdd's PATH".into(),
        ));
    }
    Ok(Cfg {
        label: i.label.clone(),
        host: f.host.clone(),
        account: f.account.clone(),
        owners: f.owners.clone(),
        labellers: i.labellers.clone(),
        intake: intake(&i.label, &i.plan, &i.kind, &f.host),
        poll: Duration::from_secs(u64::from(i.poll_s.max(30))),
    })
}

/// The core's view of this tracker: name `intake`, the plan `[intake] plan`, read from the
/// label.
pub(crate) fn intake(label: &str, plan: &str, kind: &str, host: &str) -> Intake {
    Intake {
        source: SourceKind::Intake,
        keyed_by_ref: false,
        plan: plan.to_string(),
        title: format!("Issues labelled {label}"),
        source_ref: format!("label:{label}"),
        done_rule: DoneRule::from_input_kind(kind).unwrap_or(DoneRule::PrMerged),
        host: host.to_string(),
        retake: format!("take the label \"{label}\" off the issue and put it back yourself"),
    }
}

/// Polls GitHub while herdd runs: at once when an acknowledged profile turns `[intake]` on or
/// changes it, then every `[intake] poll_s`.
pub(crate) async fn run(shared: Arc<Shared>) {
    super::keep(shared, SourceKind::Intake.as_str(), |shared| async move {
        round(&shared).await
    })
    .await;
}

async fn round(shared: &Arc<Shared>) -> Round {
    let idle = Duration::from_secs(60);
    let cfg = match config(shared) {
        Ok(c) => c,
        Err(why) => return (Err(why), idle),
    };
    let Some(client) = shared.forge.setup.client.clone() else {
        return (Err(None), idle);
    };
    let tracker = Arc::new(GitHubIssues::new(client, &cfg));
    let outcome = super::poll(shared, &cfg.intake, tracker)
        .await
        .map_err(Some);
    (
        outcome,
        shared.forge.setup.poll_override.unwrap_or(cfg.poll),
    )
}

/// GitHub issues as the intake's tracker.
pub(crate) struct GitHubIssues {
    client: Arc<dyn GitHub>,
    host: String,
    account: String,
    owners: Vec<String>,
    label: String,
    /// `[intake]` as the profile has it: who may hand herd an issue.
    who: herd_profile::files::IntakeCfg,
}

impl GitHubIssues {
    pub(crate) fn new(client: Arc<dyn GitHub>, cfg: &Cfg) -> GitHubIssues {
        GitHubIssues {
            client,
            host: cfg.host.clone(),
            account: cfg.account.clone(),
            owners: cfg.owners.clone(),
            label: cfg.label.clone(),
            who: herd_profile::files::IntakeCfg {
                labellers: cfg.labellers.clone(),
                ..Default::default()
            },
        }
    }

    /// The ticket of an issue the search found: refused unless the newest time the label was
    /// put on it was by an account the owner trusts.
    fn ticket(&self, i: Issue) -> Ticket {
        let event = i.labelled(&self.label).cloned();
        let reference = i.reference();
        let mut t = ticket(i);
        let who = event
            .as_ref()
            .and_then(|e| e.actor.as_deref())
            .filter(|l| herd_profile::files::is_login(l));
        match (event.as_ref(), who) {
            (Some(e), Some(w)) if self.who.trusts(&self.account, w) => {
                t.taken_at = Some(e.at.clone()).filter(|a| !a.is_empty());
            }
            _ => t.refused = Some(refused_text(&reference, &self.label, &self.account, who)),
        }
        t
    }

    fn call(&self, body: &serde_json::Value) -> Result<serde_json::Value, String> {
        self.client
            .graphql(&self.host, &self.account, body)
            .map_err(|e| e.message)
    }

    /// The repository is one of the owners the profile reads (GitHub ignores the case of an
    /// owner's name).
    fn known(&self, repo: &str) -> bool {
        herd_protocol::ids::repo(repo).is_ok()
            && repo
                .split_once('/')
                .is_some_and(|(o, _)| self.owners.iter().any(|x| x.eq_ignore_ascii_case(o)))
    }

    /// One issue herd had, by its reference: None when it is gone.
    fn read_one(&self, reference: &str) -> Result<Option<Found>, String> {
        let Some((repo, n)) = reference
            .rsplit_once('#')
            .and_then(|(r, n)| Some((r, n.parse::<i64>().ok()?)))
        else {
            return Ok(None);
        };
        let Some((owner, name)) = repo.split_once('/').filter(|_| self.known(repo)) else {
            return Ok(None);
        };
        let answer = self.call(&issues::read_request(owner, name, n))?;
        Ok(issues::read_issue(&answer)?
            .filter(|i| i.repo.eq_ignore_ascii_case(repo) && i.number == n)
            .map(|i| Found {
                open: i.open,
                handed: i.has_label(&self.label),
            }))
    }
}

/// The item key of `owner/name#number`: `name-number`, other characters made `-`, the name cut
/// so the key has at most 32 characters.
pub(crate) fn key_of(repo: &str, number: i64) -> String {
    let name = repo.rsplit('/').next().unwrap_or(repo);
    let tail = format!("-{number}");
    let room = 32usize.saturating_sub(tail.len());
    let mut n: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .skip_while(|c| !c.is_ascii_alphanumeric())
        .take(room)
        .collect();
    while n.ends_with(['-', '.', '_']) {
        n.pop();
    }
    if n.is_empty() {
        n.push_str("issue");
    }
    format!("{n}{tail}")
}

/// What herd tells the owner of an issue it didn't take because of who labelled it.
pub(crate) fn refused_text(
    reference: &str,
    label: &str,
    account: &str,
    who: Option<&str>,
) -> String {
    match who {
        Some(w) => format!(
            "herd did not take {reference}: the label \"{label}\" on it was put on by {w}, not \
             by an account you trust. To hand it to herd, take the label off and put it back \
             yourself as {account}, or add {w} to [intake] labellers in profile.toml"
        ),
        None => format!(
            "herd did not take {reference}: it could not tell who put the label \"{label}\" on \
             it. To hand it to herd, take the label off and put it back yourself as {account}"
        ),
    }
}

fn ticket(i: Issue) -> Ticket {
    Ticket {
        reference: i.reference(),
        key: key_of(&i.repo, i.number),
        id: Some(i.id.clone()),
        edited_at: edited_at(&i),
        title: i.title,
        body: i.body,
        url: i.url,
        repo: Some(i.repo),
        taken_at: None,
        refused: None,
    }
}

/// When the issue's text last changed: the later of its body's last edit and its title's
/// last rename. A time herd can't read wins, so the core counts it as late.
pub(crate) fn edited_at(i: &Issue) -> Option<String> {
    [&i.body_edited_at, &i.renamed_at]
        .into_iter()
        .flatten()
        .max_by_key(|t| herd_protocol::parse_ms(t).unwrap_or(herd_protocol::Ms::MAX))
        .cloned()
}

/// An issue herd had, as GitHub has it now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Found {
    /// Open (else closed).
    pub(crate) open: bool,
    /// Still handed to herd (it carries the label).
    pub(crate) handed: bool,
}

/// Why an issue left herd's list, from what GitHub says of it now; None: it is still handed
/// to herd.
pub(crate) fn why_lost(found: Option<&Found>) -> Option<&'static str> {
    match found {
        None => Some("gone"),
        Some(f) if !f.open => Some("closed"),
        Some(f) if !f.handed => Some("taken_back"),
        Some(_) => None,
    }
}

/// What the core keeps of a reason: the word, the words of a notice, and whether a pull
/// request likely did it (it closes the issue it fixes).
pub(crate) fn left(reason: &'static str) -> Left {
    let words = match reason {
        "closed" => "was closed",
        "taken_back" => "is no longer handed to herd",
        _ => "is gone: deleted, moved, or out of the forge account's reach",
    };
    Left {
        reason,
        words: words.into(),
        by_pr: reason == "closed",
    }
}

impl Tracker for GitHubIssues {
    fn list(&self) -> Result<Vec<Ticket>, String> {
        let why = |e: String| format!("herd could not read the issues handed to it: {e}");
        let mut after: Option<String> = None;
        let mut out = Vec::new();
        for _ in 0..MAX_PAGES {
            let answer = self
                .call(&issues::search_request(
                    &self.label,
                    &self.owners,
                    after.as_deref(),
                ))
                .map_err(why)?;
            let (page, next) = issues::read_search(&answer).map_err(why)?;
            out.extend(
                page.into_iter()
                    .filter(|i| i.open && i.has_label(&self.label) && self.known(&i.repo))
                    .map(|i| self.ticket(i)),
            );
            match next {
                Some(c) => after = Some(c),
                None => return Ok(out),
            }
        }
        Err(why(format!(
            "more than {} open issues carry the label {:?}",
            MAX_PAGES * issues::PAGE as usize,
            self.label
        )))
    }

    fn read(&self, references: &[String]) -> Result<Vec<(String, Left)>, String> {
        let mut out = Vec::new();
        for r in references.iter().take(MAX_READS) {
            let found = self
                .read_one(r)
                .map_err(|e| format!("herd could not read {r}: {e}"))?;
            if let Some(reason) = why_lost(found.as_ref()) {
                out.push((r.clone(), left(reason)));
            }
        }
        Ok(out)
    }

    fn post(&self, id: &str, text: &str) -> Result<(), String> {
        issues::read_comment(&self.call(&issues::comment_request(id, text))?)
    }
}
