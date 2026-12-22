//! A twin of GitHub's GraphQL API as herd reaches it: through `gh`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};

use super::http::{now_ms, Handler, Reply, Request, Server};

/// One check run on a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckRun {
    /// Its name.
    pub name: String,
    /// `QUEUED`, `IN_PROGRESS` or `COMPLETED`.
    pub status: String,
    /// Once completed: `SUCCESS`, `FAILURE`, `TIMED_OUT`, `CANCELLED`, …
    pub conclusion: Option<String>,
    /// The run's own one-line result.
    pub title: Option<String>,
}

impl CheckRun {
    fn new(name: &str, status: &str, conclusion: Option<&str>) -> CheckRun {
        CheckRun {
            name: name.into(),
            status: status.into(),
            conclusion: conclusion.map(str::to_string),
            title: None,
        }
    }

    /// A run that passed.
    pub fn passed(name: &str) -> CheckRun {
        CheckRun::new(name, "COMPLETED", Some("SUCCESS"))
    }

    /// A run that failed.
    pub fn failed(name: &str) -> CheckRun {
        CheckRun::new(name, "COMPLETED", Some("FAILURE"))
    }

    /// A run still going.
    pub fn running(name: &str) -> CheckRun {
        CheckRun::new(name, "IN_PROGRESS", None)
    }

    /// The same run with its own one-line result.
    pub fn titled(mut self, title: &str) -> CheckRun {
        self.title = Some(title.into());
        self
    }
}

/// The checks GitHub reports for a pull request, and the commit they ran on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checks {
    /// The commit the runs ran on (not always the head: see [`GitHubTwin::push`]).
    pub on: String,
    /// The runs.
    pub runs: Vec<CheckRun>,
}

impl Checks {
    /// The rollup as GitHub computes it: `FAILURE` when a run failed, else `PENDING` while
    /// one runs, else `SUCCESS`.
    pub fn state(&self) -> &'static str {
        let failed = self.runs.iter().any(|r| {
            matches!(
                r.conclusion.as_deref(),
                Some("FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE")
            )
        });
        if failed {
            "FAILURE"
        } else if self.runs.iter().any(|r| r.status != "COMPLETED") {
            "PENDING"
        } else {
            "SUCCESS"
        }
    }
}

/// One commit on a pull request's branch, and who made it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    /// Its id.
    pub sha: String,
    /// The login of the account that made it, or a bot's `name[bot]`, which GitHub ties to
    /// no account; `None`: an address GitHub knows no account for.
    pub by: Option<String>,
}

/// One comment of a review thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    /// Its node id.
    pub id: String,
    /// Its URL.
    pub url: String,
    /// Its author's login.
    pub author: String,
    /// The author is a bot.
    pub bot: bool,
    /// `OWNER`, `MEMBER`, `COLLABORATOR`, `CONTRIBUTOR`, `NONE`, …
    pub association: String,
    /// When it was written (RFC 3339).
    pub created_at: String,
}

/// One review thread on a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thread {
    /// Its node id.
    pub id: String,
    /// Resolved.
    pub resolved: bool,
    /// The file it is on.
    pub path: String,
    /// The line it is on.
    pub line: i64,
    /// Its comments, oldest first.
    pub comments: Vec<Comment>,
}

/// A repository's settings that herd reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repo {
    /// Public (else private).
    pub public: bool,
    /// The merge methods it allows.
    pub merge_commit: bool,
    /// See `merge_commit`.
    pub squash: bool,
    /// See `merge_commit`.
    pub rebase: bool,
    /// GitHub's default method for the account (`MERGE`, `SQUASH` or `REBASE`).
    pub default_method: String,
    /// Its base branch has a merge queue.
    pub merge_queue: bool,
    /// The commits of each branch, newest first: the branch's name, then each commit's sha
    /// and message. A merge adds its merge commit to the PR's base.
    pub history: Vec<(String, Vec<(String, String)>)>,
}

impl Repo {
    /// A commit on `branch`, the newest.
    pub fn commit(&mut self, branch: &str, sha: &str, message: &str) {
        if !self.history.iter().any(|(b, _)| b == branch) {
            self.history.push((branch.to_string(), Vec::new()));
        }
        let commits = &mut self
            .history
            .iter_mut()
            .find(|(b, _)| b == branch)
            .unwrap()
            .1;
        commits.insert(0, (sha.to_string(), message.to_string()));
    }
}

impl Default for Repo {
    fn default() -> Repo {
        Repo {
            public: false,
            merge_commit: false,
            squash: true,
            rebase: true,
            default_method: "SQUASH".into(),
            merge_queue: false,
            history: Vec::new(),
        }
    }
}

/// A pull request as the twin holds it. Every field is the test's to set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pr {
    /// `owner/name`.
    pub repo: String,
    /// Its number.
    pub number: i64,
    /// Its title.
    pub title: String,
    /// Its author's login.
    pub author: String,
    /// The head branch.
    pub branch: String,
    /// The base branch.
    pub base: String,
    /// The head commit.
    pub head: String,
    /// The head commit's tree (two heads with one tree hold the same files).
    pub tree: String,
    /// A draft.
    pub draft: bool,
    /// `OPEN`, `CLOSED` or `MERGED`.
    pub state: String,
    /// `MERGEABLE`, `CONFLICTING` or `UNKNOWN`.
    pub mergeable: String,
    /// `CLEAN`, `BEHIND`, `BLOCKED`, `DIRTY`, …
    pub merge_state: String,
    /// `APPROVED`, `CHANGES_REQUESTED`, `REVIEW_REQUIRED`, or none.
    pub review: Option<String>,
    /// The checks GitHub reports, or none.
    pub checks: Option<Checks>,
    /// The checks of the base branch's head (`on` is that head), or none.
    pub base_checks: Option<Checks>,
    /// Its commits, oldest first; the last is the head.
    pub commits: Vec<Commit>,
    /// Its review threads.
    pub threads: Vec<Thread>,
    /// Its labels.
    pub labels: Vec<String>,
    /// The paths it changes.
    pub files: Vec<String>,
    /// Lines added.
    pub additions: i64,
    /// Lines deleted.
    pub deletions: i64,
    /// The merge commit, once merged.
    pub merge_commit: Option<String>,
    /// In its base's merge queue.
    pub queued: bool,
    /// When it was opened (RFC 3339).
    pub created_at: String,
    /// When it last changed (RFC 3339).
    pub updated_at: String,
}

impl Pr {
    /// A push of a commit its author made: the head moves to `sha` (a new tree). The checks
    /// stay on the commit they ran on, as GitHub's answer does until it reports checks on the
    /// new head.
    pub fn push(&mut self, sha: &str) {
        let by = Some(self.author.clone());
        self.push_by(sha, by.as_deref());
    }

    /// A push of a commit `by` made (see [`Commit::by`]), as [`Pr::push`].
    pub fn push_by(&mut self, sha: &str, by: Option<&str>) {
        self.head = sha.into();
        self.tree = tree_of(sha);
        self.commits.push(Commit {
            sha: sha.into(),
            by: by.map(str::to_string),
        });
    }

    /// GitHub reports these runs on the head of the base branch, `sha`.
    pub fn report_base(&mut self, sha: &str, runs: Vec<CheckRun>) {
        self.base_checks = Some(Checks {
            on: sha.into(),
            runs,
        });
    }

    /// GitHub reports these runs on the head.
    pub fn report(&mut self, runs: Vec<CheckRun>) {
        self.checks = Some(Checks {
            on: self.head.clone(),
            runs,
        });
    }
}

/// An issue as the twin holds it. Every field is the test's to set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    /// `owner/name`.
    pub repo: String,
    /// Its number.
    pub number: i64,
    /// Its title.
    pub title: String,
    /// Its body.
    pub body: String,
    /// Its labels.
    pub labels: Vec<String>,
    /// `OPEN` or `CLOSED`.
    pub state: String,
    /// The comments on it, oldest first: who wrote each, and its body.
    pub comments: Vec<(String, String)>,
    /// The times a label was put on it, oldest first: the label, who put it on (None: an
    /// account GitHub no longer has), and when. A label of [`Issue::labels`] with no event
    /// here reads as put on by the twin's own account at `2026-01-01T00:00:00Z`.
    pub label_events: Vec<(String, Option<String>, String)>,
    /// When its body was last edited (`lastEditedAt`), if ever. [`GitHubTwin::edit_issue`]
    /// sets it to a time later than every label event when it changes the body.
    pub edited_at: Option<String>,
    /// When its title was last changed (its newest `RenamedTitleEvent`), if ever.
    /// [`GitHubTwin::edit_issue`] sets it as `edited_at`, when it changes the title.
    pub renamed_at: Option<String>,
}

/// One GraphQL request that reached the twin.
#[derive(Clone, Debug)]
pub struct GitHubCall {
    /// The account whose token it carried; `None` for a request without a token the twin
    /// gave out (answered `401`).
    pub account: Option<String>,
    /// The host `gh` was asked for (`--hostname`).
    pub host: String,
    /// The body: `{"query", "variables"}`.
    pub body: Value,
}

#[derive(Default)]
struct Hub {
    repos: Vec<(String, Repo)>,
    prs: Vec<Pr>,
    issues: Vec<Issue>,
    calls: Vec<GitHubCall>,
    merges: u64,
    /// The seconds of the next label event's or edit's time.
    label_clock: u64,
}

impl Hub {
    /// The next label event's or edit's time, later than every one before.
    fn tick(&mut self) -> String {
        self.label_clock += 1;
        format!(
            "2026-02-{:02}T{:02}:{:02}:{:02}Z",
            1 + self.label_clock / 86_400 % 28,
            self.label_clock / 3600 % 24,
            self.label_clock / 60 % 60,
            self.label_clock % 60
        )
    }

    fn repo(&self, name: &str) -> Repo {
        self.repos
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, r)| r.clone())
            .unwrap_or_default()
    }

    fn repo_mut(&mut self, name: &str) -> &mut Repo {
        if !self.repos.iter().any(|(n, _)| n == name) {
            self.repos.push((name.to_string(), Repo::default()));
        }
        &mut self.repos.iter_mut().find(|(n, _)| n == name).unwrap().1
    }

    /// Opens `repo#n` at `head` as `account`, in place of one of that number.
    fn open(&mut self, repo: &str, n: i64, head: &str, account: &str) {
        let at = herd_protocol::format_ms(now_ms());
        self.prs.retain(|p| !(p.repo == repo && p.number == n));
        self.repo_mut(repo);
        self.prs.push(Pr {
            repo: repo.into(),
            number: n,
            title: format!("Change {n}"),
            author: account.into(),
            branch: format!("{account}/change-{n}"),
            base: "main".into(),
            head: head.into(),
            tree: tree_of(head),
            draft: false,
            state: "OPEN".into(),
            mergeable: "MERGEABLE".into(),
            merge_state: "CLEAN".into(),
            review: None,
            checks: None,
            base_checks: None,
            commits: vec![Commit {
                sha: head.into(),
                by: Some(account.into()),
            }],
            threads: Vec::new(),
            labels: Vec::new(),
            files: Vec::new(),
            additions: 10,
            deletions: 2,
            merge_commit: None,
            queued: false,
            created_at: at.clone(),
            updated_at: at,
        });
    }

    fn pr(&self, repo: &str, n: i64) -> Option<&Pr> {
        self.prs.iter().find(|p| p.repo == repo && p.number == n)
    }

    fn issue(&self, repo: &str, n: i64) -> Option<&Issue> {
        self.issues.iter().find(|i| i.repo == repo && i.number == n)
    }

    fn pr_mut(&mut self, repo: &str, n: i64) -> &mut Pr {
        self.prs
            .iter_mut()
            .find(|p| p.repo == repo && p.number == n)
            .unwrap_or_else(|| panic!("the GitHub twin has no {repo}#{n}"))
    }
}

/// A twin of GitHub's GraphQL API on a free local port, and a `gh` that talks to it.
///
/// herd reaches GitHub only through `gh`: `gh auth token --hostname H --user ACCOUNT`, then
/// `gh api graphql --hostname H --input -`. [`GitHubTwin::gh`] is a `gh` that does both
/// against the twin (by curl), so herd's own client, `herd_forge::GhCli`, runs unchanged. It
/// has a token for the one account the twin is started with, and none for any other.
///
/// The twin answers the GraphQL herd sends:
///
/// - the poll: `search` (the account's open PRs in the `user:` owners the search string
///   names, read briefly) and `p<i>: repository(…) { pullRequest(…) }` for each PR herd
///   reads in full (`null`, with GitHub's error, for one it doesn't have), with who made its
///   last 20 commits and the checks of its base branch's head; `h<i>: repository(…) {
///   ref(…) }`, a branch's newest 100 commits ([`Repo::history`]; `ref: null` for a branch it
///   doesn't have); `rateLimit`;
/// - the read right before the merge act (the repository's merge methods and the PR);
/// - the intake's reads: `search` for open issues (`is:issue`) with a `label:"…"` in the
///   `user:` owners, 50 a page, and `repository(…) { issue(number: …) }` (`null`, with
///   GitHub's error, for an issue or repository it doesn't have), each issue with its newest
///   100 label events (`timelineItems`: who put a label on, and when), its body's last edit
///   (`lastEditedAt`) and its title's last rename (`renamed: timelineItems`);
/// - the intake's write, `addComment` on an issue's node id: the comment is the twin's
///   account's. One with an empty body, or on a node the twin doesn't have, is refused;
/// - the merge act's two writes, `mergePullRequest` and `enqueuePullRequest`. Each write is
///   recorded ([`GitHubTwin::writes`]). One that names another head than the PR's is refused
///   with GitHub's "Head branch was modified" and changes nothing; so is a merge with a
///   method the repository doesn't allow, of a PR that is not open or has a conflict, and an
///   add to a queue the repository doesn't have. A merge makes the PR `MERGED` and adds its
///   merge commit to the base branch's history; an add sets `queued`.
///
/// For callers outside Rust, `POST /_twin/pr` opens or changes a PR from a JSON object
/// (`repo`, `number`, and any of `head`, `title`, `branch`, `author`, `review`, `mergeable`,
/// `checks`: a list of `{"name", "conclusion"}` or `{"name", "status"}` on the head).
pub struct GitHubTwin {
    server: Server,
    hub: Arc<Mutex<Hub>>,
    account: String,
    gh: PathBuf,
    _dir: tempfile::TempDir,
}

impl GitHubTwin {
    /// Starts the twin on `127.0.0.1` and a free port, with a token for `account` (the
    /// profile's `[forge] account`), and writes its `gh`.
    pub fn start(account: &str) -> GitHubTwin {
        let hub: Arc<Mutex<Hub>> = Arc::default();
        let h = hub.clone();
        let acct = account.to_string();
        let handler: Handler = Arc::new(move |req| answer(req, &h, &acct));
        let server = Server::start(handler);
        let dir = crate::home::test_dir();
        let gh = dir.path().join("gh");
        std::fs::write(&gh, gh_script(server.addr, account)).expect("write the twin's gh");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755))
            .expect("make the twin's gh executable");
        GitHubTwin {
            server,
            hub,
            account: account.to_string(),
            gh,
            _dir: dir,
        }
    }

    /// The `gh` that talks to this twin: give it to `herd_forge::GhCli::new`, or put its
    /// folder first on herdd's `PATH`.
    pub fn gh(&self) -> PathBuf {
        self.gh.clone()
    }

    /// The GraphQL endpoint: `http://127.0.0.1:<port>/graphql`.
    pub fn url(&self) -> String {
        format!("http://{}/graphql", self.server.addr)
    }

    /// The account the twin's `gh` has a token for.
    pub fn account(&self) -> &str {
        &self.account
    }

    fn with<R>(&self, f: impl FnOnce(&mut Hub) -> R) -> R {
        f(&mut self.hub.lock().unwrap())
    }

    /// Opens `repo#number` at `head`: by the twin's account, from branch
    /// `<account>/change-<number>` to `main`, mergeable, with no checks reported yet, no
    /// review, threads, labels or files. Change any of it with [`GitHubTwin::edit`].
    pub fn open_pr(&self, repo: &str, number: i64, head: &str) {
        let account = self.account.clone();
        self.with(|h| h.open(repo, number, head, &account));
    }

    /// Changes anything of a PR at once (a poll never sees half of it); its `updated_at`
    /// becomes now. Panics for a PR the twin doesn't have.
    pub fn edit(&self, repo: &str, number: i64, f: impl FnOnce(&mut Pr)) {
        let at = herd_protocol::format_ms(now_ms());
        self.with(|h| {
            let p = h.pr_mut(repo, number);
            f(p);
            p.updated_at = at;
        });
    }

    /// Changes a repository's settings (a repository the twin has not seen starts private,
    /// allowing squash and rebase, squash the default, with no merge queue).
    pub fn repo(&self, repo: &str, f: impl FnOnce(&mut Repo)) {
        self.with(|h| f(h.repo_mut(repo)));
    }

    /// A commit on `branch` of `repo`, the newest ([`Repo::commit`]).
    pub fn commit(&self, repo: &str, branch: &str, sha: &str, message: &str) {
        self.with(|h| h.repo_mut(repo).commit(branch, sha, message));
    }

    /// A push ([`Pr::push`]): the head moves, the checks stay on the commit they ran on.
    pub fn push(&self, repo: &str, number: i64, sha: &str) {
        self.edit(repo, number, |p| p.push(sha));
    }

    /// GitHub reports these runs on the PR's head now ([`Pr::report`]).
    pub fn report(&self, repo: &str, number: i64, runs: Vec<CheckRun>) {
        self.edit(repo, number, |p| p.report(runs));
    }

    /// The reviews approve the PR.
    pub fn approve(&self, repo: &str, number: i64) {
        self.edit(repo, number, |p| p.review = Some("APPROVED".into()));
    }

    /// The PR as the twin holds it now, if it has it.
    pub fn pr(&self, repo: &str, number: i64) -> Option<Pr> {
        self.with(|h| h.pr(repo, number).cloned())
    }

    /// Opens issue `repo#number` with this title, body and labels, in place of one of that
    /// number, with no comments.
    pub fn open_issue(&self, repo: &str, number: i64, title: &str, body: &str, labels: &[&str]) {
        self.with(|h| {
            h.issues.retain(|i| !(i.repo == repo && i.number == number));
            h.repo_mut(repo);
            h.issues.push(Issue {
                repo: repo.into(),
                number,
                title: title.into(),
                body: body.into(),
                labels: labels.iter().map(|l| l.to_string()).collect(),
                state: "OPEN".into(),
                comments: Vec::new(),
                label_events: Vec::new(),
                edited_at: None,
                renamed_at: None,
            });
        });
    }

    /// `by` puts `label` on issue `repo#number` (again, if it has it): the label is on, and a
    /// new label event, later than every other, says who did it. Panics for an issue the twin
    /// doesn't have.
    pub fn label_issue(&self, repo: &str, number: i64, label: &str, by: &str) {
        self.with(|h| {
            let at = h.tick();
            let i = h
                .issues
                .iter_mut()
                .find(|i| i.repo == repo && i.number == number)
                .unwrap_or_else(|| panic!("the GitHub twin has no issue {repo}#{number}"));
            if !i.labels.iter().any(|l| l.eq_ignore_ascii_case(label)) {
                i.labels.push(label.to_string());
            }
            i.label_events
                .push((label.to_string(), Some(by.to_string()), at));
        });
    }

    /// Changes anything of an issue at once. A change of the body or the title is an edit
    /// GitHub records: the issue's `edited_at` or `renamed_at` becomes a time later than every
    /// label event, unless `f` set that field itself. Panics for an issue the twin doesn't
    /// have.
    pub fn edit_issue(&self, repo: &str, number: i64, f: impl FnOnce(&mut Issue)) {
        self.with(|h| {
            let at = h.tick();
            let i = h
                .issues
                .iter_mut()
                .find(|i| i.repo == repo && i.number == number)
                .unwrap_or_else(|| panic!("the GitHub twin has no issue {repo}#{number}"));
            let before = i.clone();
            f(i);
            if i.body != before.body && i.edited_at == before.edited_at {
                i.edited_at = Some(at.clone());
            }
            if i.title != before.title && i.renamed_at == before.renamed_at {
                i.renamed_at = Some(at);
            }
        });
    }

    /// The issue as the twin holds it now, if it has it.
    pub fn issue(&self, repo: &str, number: i64) -> Option<Issue> {
        self.with(|h| h.issue(repo, number).cloned())
    }

    /// The bodies of the comments on an issue, oldest first.
    pub fn comments(&self, repo: &str, number: i64) -> Vec<String> {
        self.issue(repo, number)
            .map(|i| i.comments.into_iter().map(|(_, b)| b).collect())
            .unwrap_or_default()
    }

    /// The PR's node id, which the merge act's writes name.
    pub fn node_id(&self, repo: &str, number: i64) -> String {
        node_id(repo, number)
    }

    /// Every GraphQL request, oldest first.
    pub fn calls(&self) -> Vec<GitHubCall> {
        self.with(|h| h.calls.clone())
    }

    /// The body of every write (a mutation), oldest first, refused or not.
    pub fn writes(&self) -> Vec<Value> {
        self.with(|h| {
            h.calls
                .iter()
                .filter(|c| {
                    c.body["query"]
                        .as_str()
                        .is_some_and(|q| q.trim_start().starts_with("mutation"))
                })
                .map(|c| c.body.clone())
                .collect()
        })
    }
}

/// A head's tree: a new one per commit unless a test sets it.
fn tree_of(sha: &str) -> String {
    format!("tree-{sha}")
}

/// A PR's node id: `PR_` and a name for `repo#number` with no other character than GitHub's.
fn node_id(repo: &str, number: i64) -> String {
    let name: String = repo
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("PR_kw{name}_{number}")
}

/// An issue's node id: `I_` and a name for `repo#number`.
fn issue_node_id(repo: &str, number: i64) -> String {
    let name: String = repo
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("I_kw{name}_{number}")
}

/// The twin's `gh`: `auth token` for the one account, `api graphql` by curl to the twin.
/// Nothing in it reads a config file or a proxy, and it never reaches the network.
fn gh_script(addr: std::net::SocketAddr, account: &str) -> String {
    format!(
        r#"#!/bin/sh
# gh for herd's GitHub twin at {addr}: `gh auth token` and `gh api graphql` only.
cmd="$1 $2"
shift 2
host=github.com user=
while [ $# -gt 0 ]; do
  case "$1" in
    --hostname) host=$2; shift 2 ;;
    --user) user=$2; shift 2 ;;
    *) shift ;;
  esac
done
case "$cmd" in
  "auth token")
    if [ "$user" = '{account}' ]; then echo 'gho_twin_{account}'; exit 0; fi
    echo "no oauth token found for $host account $user" >&2
    exit 1 ;;
  "api graphql")
    exec /usr/bin/curl -q -sS --noproxy '*' --max-time 20 \
      -H "Authorization: bearer ${{GH_TOKEN:-$GH_ENTERPRISE_TOKEN}}" \
      -H "X-Twin-Host: $host" -H 'Content-Type: application/json' \
      --data-binary @- 'http://{addr}/graphql' ;;
esac
echo "gh twin: not a command herd runs: $cmd" >&2
exit 1
"#
    )
}

/// One of GitHub's GraphQL errors, at the field `path` names when there is one.
fn error_at(path: Option<&str>, message: String) -> Value {
    match path {
        Some(p) => json!({"type": "NOT_FOUND", "path": [p], "message": message}),
        None => json!({ "message": message }),
    }
}

fn answer(req: Request, hub: &Mutex<Hub>, account: &str) -> Reply {
    let mut h = hub.lock().unwrap();
    match (req.method.as_str(), req.path()) {
        ("POST", "/graphql") => {}
        ("POST", "/_twin/pr") => {
            return match req.json().map(|spec| seed(&mut h, &spec, account)) {
                Some(Ok(())) => Reply::json(200, &json!({})),
                Some(Err(e)) => Reply::json(400, &json!({"message": e})),
                None => Reply::json(400, &json!({"message": "not JSON"})),
            };
        }
        _ => return Reply::json(404, &json!({"message": "Not Found"})),
    }
    let body = req.json().unwrap_or(Value::Null);
    let token = format!("bearer gho_twin_{account}");
    let who = req
        .header("authorization")
        .filter(|a| a.eq_ignore_ascii_case(&token))
        .map(|_| account.to_string());
    h.calls.push(GitHubCall {
        account: who.clone(),
        host: req.header("x-twin-host").unwrap_or("").to_string(),
        body: body.clone(),
    });
    if who.is_none() {
        return Reply::json(
            401,
            &json!({"message": "Bad credentials", "documentation_url": "https://docs.github.com/graphql"}),
        );
    }
    let query = body["query"].as_str().unwrap_or("");
    let vars = &body["variables"];
    let v = if query.trim_start().starts_with("mutation") && query.contains("addComment") {
        comment_on(&mut h, vars, account)
    } else if query.trim_start().starts_with("mutation") {
        write(&mut h, query, vars)
    } else if query.contains("issue(number:") {
        read_issue(&h, vars, account)
    } else if query.contains("search(")
        && vars["q"].as_str().is_some_and(|q| q.contains("is:issue"))
    {
        search_issues(&h, vars, account)
    } else if query.contains("viewerDefaultMergeMethod") {
        before_merge(&h, vars)
    } else {
        poll(&h, query, vars)
    };
    Reply::json(200, &v)
}

/// The poll: the search, the aliased PRs, the rate limit.
fn poll(h: &Hub, query: &str, vars: &Value) -> Value {
    let mut data = Map::new();
    let mut errs = Vec::new();
    if query.contains("search(") {
        let q = vars["q"].as_str().unwrap_or("");
        let mut author = None;
        let mut owners = Vec::new();
        let mut open_only = false;
        for t in q.split_whitespace() {
            if let Some(a) = t.strip_prefix("author:") {
                author = Some(a);
            } else if let Some(o) = t.strip_prefix("user:") {
                owners.push(o);
            } else if t == "is:open" {
                open_only = true;
            }
        }
        let nodes: Vec<Value> = h
            .prs
            .iter()
            .filter(|p| author.is_none_or(|a| p.author == a))
            .filter(|p| owners.is_empty() || owners.contains(&owner_of(&p.repo)))
            .filter(|p| !open_only || p.state == "OPEN")
            .take(50)
            .map(|p| pr_node(p, &h.repo(&p.repo), false))
            .collect();
        data.insert("search".into(), json!({ "nodes": nodes }));
    }
    let full = query.contains("...full");
    let mut i = 0;
    while let (Some(o), Some(r), Some(n)) = (
        vars[format!("o{i}")].as_str(),
        vars[format!("r{i}")].as_str(),
        vars[format!("n{i}")].as_i64(),
    ) {
        let repo = format!("{o}/{r}");
        let alias = format!("p{i}");
        let known = h.repos.iter().any(|(name, _)| *name == repo);
        let v = match h.pr(&repo, n) {
            Some(p) => json!({"pullRequest": pr_node(p, &h.repo(&repo), full)}),
            None if known => {
                errs.push(error_at(
                    Some(&alias),
                    format!("Could not resolve to a PullRequest with the number of {n}."),
                ));
                json!({"pullRequest": null})
            }
            None => {
                errs.push(error_at(
                    Some(&alias),
                    format!("Could not resolve to a Repository with the name '{repo}'."),
                ));
                Value::Null
            }
        };
        data.insert(alias, v);
        i += 1;
    }
    let mut i = 0;
    while let (Some(o), Some(r), Some(b)) = (
        vars[format!("ho{i}")].as_str(),
        vars[format!("hr{i}")].as_str(),
        vars[format!("hb{i}")].as_str(),
    ) {
        let branch = b.strip_prefix("refs/heads/").unwrap_or(b);
        let repo = h.repo(&format!("{o}/{r}"));
        let found = repo.history.iter().find(|(name, _)| name == branch);
        let v = match found {
            Some((_, commits)) => {
                let nodes: Vec<Value> = commits
                    .iter()
                    .take(100)
                    .map(|(sha, message)| json!({"oid": sha, "message": message}))
                    .collect();
                json!({"ref": {"target": {"history": {"nodes": nodes}}}})
            }
            None => json!({ "ref": null }),
        };
        data.insert(format!("h{i}"), v);
        i += 1;
    }
    if query.contains("rateLimit") {
        data.insert("rateLimit".into(), json!({"cost": 1, "remaining": 4999}));
    }
    let mut out = json!({ "data": Value::Object(data) });
    if !errs.is_empty() {
        out["errors"] = Value::Array(errs);
    }
    out
}

fn owner_of(repo: &str) -> &str {
    repo.split('/').next().unwrap_or("")
}

fn rollup(p: &Pr, contexts: bool) -> Value {
    let Some(c) = &p.checks else {
        return Value::Null;
    };
    let mut v = json!({"commit": {"oid": c.on}, "state": c.state()});
    if contexts {
        let nodes: Vec<Value> = c
            .runs
            .iter()
            .map(|r| {
                json!({"__typename": "CheckRun", "name": r.name, "status": r.status,
                       "conclusion": r.conclusion, "title": r.title})
            })
            .collect();
        v["contexts"] = json!({ "nodes": nodes });
    }
    v
}

fn comment(c: &Comment, with_url: bool) -> Value {
    let mut v = json!({
        "id": c.id,
        "author": {"login": c.author, "__typename": if c.bot { "Bot" } else { "User" }},
        "authorAssociation": c.association, "createdAt": c.created_at,
    });
    if with_url {
        v["url"] = json!(c.url);
    }
    v
}

/// A PR node: the `base` fragment, and either `brief` (a search) or `full` (an item PR).
fn pr_node(p: &Pr, repo: &Repo, full: bool) -> Value {
    let mut v = json!({
        "number": p.number, "title": p.title, "state": p.state, "isDraft": p.draft,
        "createdAt": p.created_at, "updatedAt": p.updated_at,
        "mergedAt": if p.state == "MERGED" { json!(p.updated_at) } else { Value::Null },
        "headRefName": p.branch, "headRefOid": p.head, "baseRefName": p.base,
        "additions": p.additions, "deletions": p.deletions, "author": {"login": p.author},
        "repository": {"nameWithOwner": p.repo,
                       "visibility": if repo.public { "PUBLIC" } else { "PRIVATE" }},
        "mergeable": p.mergeable, "mergeStateStatus": p.merge_state, "reviewDecision": p.review,
        "mergeCommit": p.merge_commit.as_ref().map(|m| json!({"oid": m})),
        "commits": {"nodes": [{"commit": {"oid": p.head, "tree": {"oid": p.tree}}}]},
        "statusCheckRollup": rollup(p, true),
    });
    if !full {
        let threads: Vec<Value> = p
            .threads
            .iter()
            .take(100)
            .map(|t| json!({"isResolved": t.resolved}))
            .collect();
        v["reviewThreads"] = json!({ "nodes": threads });
        return v;
    }
    let threads: Vec<Value> = p
        .threads
        .iter()
        .take(60)
        .map(|t| {
            let first: Vec<Value> = t
                .comments
                .iter()
                .take(1)
                .map(|c| comment(c, true))
                .collect();
            let recent: Vec<Value> = t
                .comments
                .iter()
                .skip(t.comments.len().saturating_sub(8))
                .map(|c| comment(c, false))
                .collect();
            json!({"id": t.id, "isResolved": t.resolved, "path": t.path, "line": t.line,
                   "first": {"nodes": first}, "recent": {"nodes": recent}})
        })
        .collect();
    v["reviewThreads"] = json!({ "nodes": threads });
    v["labels"] =
        json!({"nodes": p.labels.iter().take(20).map(|l| json!({"name": l})).collect::<Vec<_>>()});
    v["files"] = json!({"totalCount": p.files.len(),
        "nodes": p.files.iter().take(100).map(|f| json!({"path": f})).collect::<Vec<_>>()});
    let made: Vec<Value> = p
        .commits
        .iter()
        .skip(p.commits.len().saturating_sub(20))
        .map(|c| {
            // A bot signs with its name and GitHub ties it to no account.
            let who = match c.by.as_deref() {
                Some(b) if b.ends_with("[bot]") => json!({"name": b, "user": null}),
                Some(l) => json!({"name": l, "user": {"login": l}}),
                None => json!({"name": "Someone", "user": null}),
            };
            json!({"commit": {"oid": c.sha, "author": who, "committer": who}})
        })
        .collect();
    v["made"] = json!({ "nodes": made });
    v["baseRef"] = match &p.base_checks {
        Some(c) => json!({"target": {"oid": c.on, "statusCheckRollup": {
            "state": c.state(),
            "contexts": {"nodes": c.runs.iter().map(|r| json!({"__typename": "CheckRun",
                "name": r.name, "status": r.status, "conclusion": r.conclusion,
                "title": r.title})).collect::<Vec<_>>()}}}}),
        None => json!({"target": {"oid": format!("{}-head", p.base), "statusCheckRollup": null}}),
    };
    v
}

/// An issue node, as the intake reads it.
fn issue_node(i: &Issue, account: &str) -> Value {
    let mut events: Vec<Value> = i
        .labels
        .iter()
        .filter(|l| {
            !i.label_events
                .iter()
                .any(|(e, _, _)| e.eq_ignore_ascii_case(l))
        })
        .map(|l| {
            json!({"createdAt": "2026-01-01T00:00:00Z", "actor": {"login": account},
                   "label": {"name": l}})
        })
        .collect();
    events.extend(i.label_events.iter().map(|(l, by, at)| {
        json!({"createdAt": at, "actor": by.as_ref().map(|b| json!({"login": b})),
               "label": {"name": l}})
    }));
    let skip = events.len().saturating_sub(100);
    json!({
        "timelineItems": {"nodes": events.into_iter().skip(skip).collect::<Vec<_>>()},
        "renamed": {"nodes": i.renamed_at.iter().map(|at| json!({"createdAt": at})).collect::<Vec<_>>()},
        "__typename": "Issue", "id": issue_node_id(&i.repo, i.number), "number": i.number,
        "title": i.title, "body": i.body, "state": i.state, "lastEditedAt": i.edited_at,
        "url": format!("https://github.com/{}/issues/{}", i.repo, i.number),
        "repository": {"nameWithOwner": i.repo},
        "labels": {"nodes": i.labels.iter().take(50).map(|l| json!({"name": l})).collect::<Vec<_>>()},
    })
}

/// The intake's search: open issues with the label in the owners, 50 a page.
fn search_issues(h: &Hub, vars: &Value, account: &str) -> Value {
    let q = vars["q"].as_str().unwrap_or("");
    let label = q
        .split_once("label:\"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(l, _)| l.to_string());
    let owners: Vec<&str> = q
        .split_whitespace()
        .filter_map(|t| t.strip_prefix("user:"))
        .collect();
    let open_only = q.split_whitespace().any(|t| t == "is:open");
    let all: Vec<&Issue> = h
        .issues
        .iter()
        .filter(|i| {
            label
                .as_deref()
                .is_none_or(|l| i.labels.iter().any(|x| x.eq_ignore_ascii_case(l)))
        })
        .filter(|i| {
            owners.is_empty()
                || owners
                    .iter()
                    .any(|o| o.eq_ignore_ascii_case(owner_of(&i.repo)))
        })
        .filter(|i| !open_only || i.state == "OPEN")
        .collect();
    let from = vars["after"]
        .as_str()
        .and_then(|c| c.strip_prefix("cursor-"))
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(0);
    let nodes: Vec<Value> = all
        .iter()
        .skip(from)
        .take(50)
        .map(|i| issue_node(i, account))
        .collect();
    let end = from + nodes.len();
    json!({"data": {"search": {
        "pageInfo": {"hasNextPage": end < all.len(), "endCursor": format!("cursor-{end}")},
        "nodes": nodes,
    }}})
}

/// The intake's read of one issue.
fn read_issue(h: &Hub, vars: &Value, account: &str) -> Value {
    let repo = format!(
        "{}/{}",
        vars["o"].as_str().unwrap_or(""),
        vars["r"].as_str().unwrap_or("")
    );
    let n = vars["n"].as_i64().unwrap_or(0);
    if !h.repos.iter().any(|(name, _)| *name == repo) {
        return json!({"data": {"repository": null}, "errors": [error_at(Some("repository"),
            format!("Could not resolve to a Repository with the name '{repo}'."))]});
    }
    match h.issue(&repo, n) {
        Some(i) => json!({"data": {"repository": {"issue": issue_node(i, account)}}}),
        None => json!({"data": {"repository": {"issue": null}}, "errors": [error_at(
            Some("repository"), format!("Could not resolve to an Issue with the number of {n}."))]}),
    }
}

/// `addComment` on an issue: the twin's account writes it.
fn comment_on(h: &mut Hub, vars: &Value, account: &str) -> Value {
    let refuse = |m: String| json!({"data": {"addComment": null}, "errors": [error_at(None, m)]});
    let id = vars["id"].as_str().unwrap_or("");
    let body = vars["body"].as_str().unwrap_or("");
    if body.trim().is_empty() {
        return refuse("Body cannot be blank".into());
    }
    let Some(i) = h
        .issues
        .iter_mut()
        .find(|i| issue_node_id(&i.repo, i.number) == id)
    else {
        return refuse(format!(
            "Could not resolve to a node with the global id of '{id}'"
        ));
    };
    i.comments.push((account.to_string(), body.to_string()));
    let n = i.comments.len();
    json!({"data": {"addComment": {"commentEdge": {"node": {"id": format!("IC_{id}_{n}")}}}}})
}

/// The read right before the merge act.
fn before_merge(h: &Hub, vars: &Value) -> Value {
    let repo = format!(
        "{}/{}",
        vars["o"].as_str().unwrap_or(""),
        vars["r"].as_str().unwrap_or("")
    );
    let n = vars["n"].as_i64().unwrap_or(0);
    if !h.repos.iter().any(|(name, _)| *name == repo) {
        return json!({"data": {"repository": null}, "errors": [error_at(Some("repository"),
            format!("Could not resolve to a Repository with the name '{repo}'."))]});
    }
    let r = h.repo(&repo);
    let pr = h.pr(&repo, n).map(|p| {
        json!({"id": node_id(&p.repo, p.number), "state": p.state, "isDraft": p.draft,
               "headRefOid": p.head, "reviewDecision": p.review, "isInMergeQueue": p.queued,
               "isMergeQueueEnabled": r.merge_queue, "statusCheckRollup": rollup(p, false)})
    });
    let mut out = json!({"data": {"repository": {
        "mergeCommitAllowed": r.merge_commit, "squashMergeAllowed": r.squash,
        "rebaseMergeAllowed": r.rebase, "viewerDefaultMergeMethod": r.default_method,
        "pullRequest": pr,
    }}});
    if pr.is_none() {
        out["errors"] = json!([error_at(
            Some("repository"),
            format!("Could not resolve to a PullRequest with the number of {n}."),
        )]);
    }
    out
}

/// `mergePullRequest` and `enqueuePullRequest`.
fn write(h: &mut Hub, query: &str, vars: &Value) -> Value {
    let field = if query.contains("enqueuePullRequest") {
        "enqueuePullRequest"
    } else if query.contains("mergePullRequest") {
        "mergePullRequest"
    } else {
        return json!({"data": null, "errors": [error_at(None, "herd's twin takes no such mutation".into())]});
    };
    let refuse = |m: String| json!({"data": {field: null}, "errors": [error_at(None, m)]});
    let id = vars["id"].as_str().unwrap_or("");
    let sha = vars["sha"].as_str().unwrap_or("");
    let Some(i) = h.prs.iter().position(|p| node_id(&p.repo, p.number) == id) else {
        return refuse(format!(
            "Could not resolve to a node with the global id of '{id}'"
        ));
    };
    let repo = h.repo(&h.prs[i].repo);
    let p = &mut h.prs[i];
    if p.state != "OPEN" {
        return refuse("Pull request is not open".into());
    }
    if p.head != sha {
        return refuse("Head branch was modified. Review and try the merge again.".into());
    }
    if field == "enqueuePullRequest" {
        if !repo.merge_queue {
            return refuse("Merge queue is not enabled for this pull request's base".into());
        }
        p.queued = true;
        p.updated_at = herd_protocol::format_ms(now_ms());
        return json!({"data": {field: {"mergeQueueEntry": {"id": format!("MQE_{id}"), "position": 1}}}});
    }
    let method = vars["method"].as_str().unwrap_or("");
    let allowed = match method {
        "MERGE" => repo.merge_commit,
        "SQUASH" => repo.squash,
        "REBASE" => repo.rebase,
        _ => false,
    };
    if !allowed {
        return refuse(format!(
            "Merge method {} merging is not allowed on this repository",
            method.to_ascii_lowercase()
        ));
    }
    if p.mergeable == "CONFLICTING" {
        return refuse("Pull Request is not mergeable".into());
    }
    h.merges += 1;
    let merge = format!("f{:039x}", h.merges);
    let p = &mut h.prs[i];
    p.state = "MERGED".into();
    p.merge_commit = Some(merge.clone());
    p.updated_at = herd_protocol::format_ms(now_ms());
    let (repo, base, message) = (
        p.repo.clone(),
        p.base.clone(),
        format!("{} (#{})", p.title, p.number),
    );
    h.repo_mut(&repo).commit(&base, &merge, &message);
    json!({"data": {field: {"pullRequest": {"state": "MERGED", "mergeCommit": {"oid": merge}}}}})
}

/// `POST /_twin/pr`: opens a PR, or changes one, from a JSON object.
fn seed(h: &mut Hub, spec: &Value, account: &str) -> Result<(), String> {
    let repo = spec["repo"].as_str().ok_or("no repo")?.to_string();
    let n = spec["number"].as_i64().ok_or("no number")?;
    if h.pr(&repo, n).is_none() {
        let head = spec["head"].as_str().ok_or("a new PR needs its head")?;
        h.open(&repo, n, head, account);
    }
    let p = h.pr_mut(&repo, n);
    let text = |k: &str| spec[k].as_str().map(str::to_string);
    if let Some(head) = text("head").filter(|h| *h != p.head) {
        p.push(&head);
    }
    for (k, f) in [
        ("title", &mut p.title),
        ("branch", &mut p.branch),
        ("author", &mut p.author),
        ("mergeable", &mut p.mergeable),
    ] {
        if let Some(v) = text(k) {
            *f = v;
        }
    }
    if spec.get("review").is_some() {
        p.review = text("review");
    }
    if let Some(runs) = spec["checks"].as_array() {
        let runs = runs
            .iter()
            .map(|r| {
                let name = r["name"].as_str().unwrap_or("check");
                match (r["conclusion"].as_str(), r["status"].as_str()) {
                    (Some(c), _) => CheckRun::new(name, "COMPLETED", Some(c)),
                    (None, Some(s)) => CheckRun::new(name, s, None),
                    (None, None) => CheckRun::passed(name),
                }
            })
            .collect();
        p.checks = Some(Checks {
            on: p.head.clone(),
            runs,
        });
    }
    p.updated_at = herd_protocol::format_ms(now_ms());
    Ok(())
}
