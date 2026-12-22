//! Linear's GraphQL API as herd uses it: one client that posts a query through curl, the
//! queries and mutations, and what herd reads from their answers.
//!
//! The token goes into curl's standard input, in a config that also holds the body, so it is
//! never in an argument, the environment of a process, a file or a log. curl reads no config
//! file of its own (`-q`) and no environment (no proxy), follows no redirect and gives up after
//! 20 seconds. An error text never holds the token: herd takes it out of whatever Linear or
//! curl says before the text goes anywhere.

use herd_profile::files::Secret;
use serde_json::{json, Value};

/// Linear's GraphQL endpoint ([GraphQL API](https://linear.app/developers/graphql)).
pub(crate) const ENDPOINT: &str = "https://api.linear.app/graphql";

/// Where curl is: the client runs it by this path, with an empty environment.
const CURL: &str = "/usr/bin/curl";

/// The most of an answer herd reads.
const MAX_ANSWER: usize = 8 << 20;

/// Pages of delegated issues read per poll, 50 a page.
const MAX_PAGES: usize = 10;

/// The issues delegated or assigned to the token's user, open, in the team.
const ISSUES: &str = "query HerdIssues($team: String!, $after: String) {
  viewer { id name displayName }
  issues(first: 50, after: $after, filter: {
    team: { key: { eq: $team } },
    state: { type: { nin: [\"completed\", \"canceled\"] } },
    or: [{ delegate: { isMe: { eq: true } } }, { assignee: { isMe: { eq: true } } }]
  }) {
    nodes { id identifier number title description url }
    pageInfo { hasNextPage endCursor }
  }
}";

/// The newest agent sessions the token can see, with the prompts people sent in them.
const SESSIONS: &str = "query HerdSessions {
  agentSessions(first: 50, orderBy: updatedAt) {
    nodes {
      id createdAt dismissedAt
      appUser { id }
      issue { identifier }
      activities(last: 20, filter: { type: { eq: \"prompt\" } }) {
        nodes { id signal createdAt promptAuthor { id displayName } }
      }
    }
  }
}";

/// Issues of the team by number, whatever their state and whoever has them.
const LOOKUP: &str = "query HerdLookup($team: String!, $numbers: [Float!]) {
  issues(first: 100, filter: { team: { key: { eq: $team } }, number: { in: $numbers } }) {
    nodes { identifier state { type } delegate { isMe } assignee { isMe } }
  }
}";

/// One activity on an agent session.
const ACTIVITY: &str = "mutation HerdActivity($input: AgentActivityCreateInput!) {
  agentActivityCreate(input: $input) { success }
}";

/// The plan of an agent session, replaced whole.
const PLAN: &str = "mutation HerdPlan($id: String!, $input: AgentSessionUpdateInput!) {
  agentSessionUpdate(id: $id, input: $input) { success }
}";

/// The token's user.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Viewer {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) display_name: String,
}

/// An issue delegated or assigned to the token's user. The title and description are
/// untrusted: anyone who can write on the issue wrote them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Issue {
    pub(crate) identifier: String,
    pub(crate) number: i64,
    pub(crate) title: String,
    /// The description, in Markdown; `""` when it has none.
    pub(crate) description: String,
    pub(crate) url: String,
}

/// A person's prompt in an agent session; `signal` is `stop` for a stop request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Prompt {
    pub(crate) id: String,
    pub(crate) signal: Option<String>,
    pub(crate) created_at: String,
    pub(crate) author_id: String,
    pub(crate) author_name: String,
}

/// An agent session of the token's app on an issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Session {
    pub(crate) id: String,
    pub(crate) created_at: String,
    pub(crate) dismissed: bool,
    pub(crate) app_user: String,
    /// The issue's identifier, such as `EX-123`.
    pub(crate) issue: Option<String>,
    pub(crate) prompts: Vec<Prompt>,
}

/// What Linear says now of an issue that left the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Looked {
    pub(crate) identifier: String,
    /// The type of its workflow state: `triage`, `backlog`, `unstarted`, `started`,
    /// `completed` or `canceled`.
    pub(crate) state_type: String,
    /// Delegated or assigned to the token's user.
    pub(crate) mine: bool,
}

/// What one activity says: `thought`, `elicitation`, `response` or `error`, with its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Activity {
    pub(crate) kind: &'static str,
    pub(crate) body: String,
}

/// Linear's API, as the token's user.
pub(crate) struct Client {
    endpoint: String,
    token: Secret,
}

impl Client {
    pub(crate) fn new(endpoint: String, token: Secret) -> Client {
        Client { endpoint, token }
    }

    /// One GraphQL request. Ok: the answer's `data`. Err: why, never with the token in it.
    pub(crate) fn call(&self, query: &str, variables: Value) -> Result<Value, String> {
        self.post(query, variables).map_err(|e| self.scrub(&e))
    }

    /// Takes the token out of a text, and keeps the text to one short line.
    pub(crate) fn scrub(&self, text: &str) -> String {
        let t = self.token.expose();
        let clean = if t.is_empty() {
            text.to_string()
        } else {
            text.replace(t, "[token]")
        };
        let line = clean.lines().next().unwrap_or("").trim();
        line.chars().take(300).collect()
    }

    fn post(&self, query: &str, variables: Value) -> Result<Value, String> {
        use std::io::Write;
        let body = json!({ "query": query, "variables": variables }).to_string();
        let config = curl_config(&self.endpoint, &auth_header(self.token.expose()), &body);
        let mut child = std::process::Command::new(CURL)
            .args([
                "-q",
                "--config",
                "-",
                "--silent",
                "--show-error",
                "--max-time",
                "20",
                "--max-redirs",
                "0",
                "--proto",
                "=http,https",
                "--write-out",
                "\\n%{http_code}",
            ])
            .env_clear()
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run {CURL}: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(config.as_bytes());
        }
        let out = child.wait_with_output().map_err(|e| format!("curl: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let line = err.lines().next().unwrap_or("").trim();
            return Err(format!(
                "{} ({})",
                if line.is_empty() { "curl failed" } else { line },
                out.status
            ));
        }
        if out.stdout.len() > MAX_ANSWER {
            return Err("Linear's answer is too long".into());
        }
        answer(&String::from_utf8_lossy(&out.stdout))
    }

    /// The token's user and every open issue delegated or assigned to it in `team`.
    pub(crate) fn issues(&self, team: &str) -> Result<(Viewer, Vec<Issue>), String> {
        let mut after = Value::Null;
        let mut out = Vec::new();
        for _ in 0..MAX_PAGES {
            let data = self.call(ISSUES, json!({ "team": team, "after": after }))?;
            let viewer = parse_viewer(&data)?;
            let (page, next) = parse_issues(&data)?;
            out.extend(page);
            match next {
                Some(c) => after = json!(c),
                None => return Ok((viewer, out)),
            }
        }
        Err(format!(
            "more than {} issues are delegated or assigned to herd's agent in {team}",
            MAX_PAGES * 50
        ))
    }

    /// The newest agent sessions the token can see.
    pub(crate) fn sessions(&self) -> Result<Vec<Session>, String> {
        parse_sessions(&self.call(SESSIONS, json!({}))?)
    }

    /// What Linear says now of the issues with these numbers in `team`.
    pub(crate) fn lookup(&self, team: &str, numbers: &[i64]) -> Result<Vec<Looked>, String> {
        parse_lookup(&self.call(LOOKUP, json!({ "team": team, "numbers": numbers }))?)
    }

    /// Puts one activity on an agent session.
    pub(crate) fn activity(&self, session: &str, a: &Activity) -> Result<(), String> {
        let data = self.call(
            ACTIVITY,
            json!({ "input": {
                "agentSessionId": session,
                "content": { "type": a.kind, "body": a.body },
            }}),
        )?;
        succeeded(&data, "agentActivityCreate")
    }

    /// Replaces the plan of an agent session.
    pub(crate) fn plan(&self, session: &str, plan: &Value) -> Result<(), String> {
        let data = self.call(PLAN, json!({ "id": session, "input": { "plan": plan } }))?;
        succeeded(&data, "agentSessionUpdate")
    }
}

/// The `Authorization` header: a personal API key (`lin_api_…`) as it is, any other token, an
/// OAuth one, as `Bearer` ([GraphQL API](https://linear.app/developers/graphql)).
pub(crate) fn auth_header(token: &str) -> String {
    if token.starts_with("lin_api_") {
        format!("Authorization: {token}")
    } else {
        format!("Authorization: Bearer {token}")
    }
}

/// A value in curl's config syntax: in double quotes, with `\` and `"` escaped. JSON from
/// serde holds no raw line break or control character, so nothing else needs escaping.
pub(crate) fn quoted(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            _ => o.push(c),
        }
    }
    o.push('"');
    o
}

/// The config curl reads from its standard input: the URL, the headers and the body.
pub(crate) fn curl_config(url: &str, auth: &str, body: &str) -> String {
    format!(
        "url = {}\nheader = {}\nheader = {}\ndata-binary = {}\n",
        quoted(url),
        quoted(auth),
        quoted("Content-Type: application/json"),
        quoted(body)
    )
}

/// The answer curl printed: the body, a line break and the HTTP status. Ok: `data`.
pub(crate) fn answer(text: &str) -> Result<Value, String> {
    let (body, code) = text.rsplit_once('\n').unwrap_or(("", text));
    let code = code.trim();
    let v: Option<Value> = serde_json::from_str(body).ok();
    let first_error = v
        .as_ref()
        .and_then(|v| v.get("errors"))
        .and_then(Value::as_array)
        .and_then(|e| e.first())
        .map(|e| {
            e.get("message")
                .and_then(Value::as_str)
                .unwrap_or("an error with no message")
                .to_string()
        });
    if code != "200" {
        return Err(match first_error {
            Some(m) => format!("Linear answered {code}: {m}"),
            None => format!("Linear answered {code}"),
        });
    }
    if let Some(m) = first_error {
        return Err(format!("Linear refused the request: {m}"));
    }
    v.and_then(|mut v| v.get_mut("data").map(Value::take))
        .filter(|d| !d.is_null())
        .ok_or_else(|| "Linear's answer has no data".to_string())
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

fn nodes<'a>(v: &'a Value, k: &str) -> Result<&'a Vec<Value>, String> {
    v.get(k)
        .and_then(|c| c.get("nodes"))
        .and_then(Value::as_array)
        .ok_or_else(|| format!("Linear's answer has no {k}"))
}

fn parse_viewer(data: &Value) -> Result<Viewer, String> {
    let v = data
        .get("viewer")
        .filter(|v| v.is_object())
        .ok_or("Linear's answer has no viewer")?;
    Ok(Viewer {
        id: text(v, "id"),
        name: text(v, "name"),
        display_name: text(v, "displayName"),
    })
}

/// One page of issues and the cursor of the next, if there is one.
pub(crate) fn parse_issues(data: &Value) -> Result<(Vec<Issue>, Option<String>), String> {
    let page = nodes(data, "issues")?
        .iter()
        .map(|n| Issue {
            identifier: text(n, "identifier"),
            number: n.get("number").and_then(Value::as_f64).unwrap_or(0.0) as i64,
            title: text(n, "title"),
            description: text(n, "description"),
            url: text(n, "url"),
        })
        .filter(|i| !i.identifier.is_empty())
        .collect();
    let info = data.get("issues").and_then(|i| i.get("pageInfo"));
    let more = info
        .and_then(|p| p.get("hasNextPage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let next = info
        .and_then(|p| p.get("endCursor"))
        .and_then(Value::as_str)
        .filter(|_| more)
        .map(str::to_string);
    Ok((page, next))
}

pub(crate) fn parse_sessions(data: &Value) -> Result<Vec<Session>, String> {
    Ok(nodes(data, "agentSessions")?
        .iter()
        .map(|n| Session {
            id: text(n, "id"),
            created_at: text(n, "createdAt"),
            dismissed: n.get("dismissedAt").is_some_and(|d| !d.is_null()),
            app_user: n.get("appUser").map(|u| text(u, "id")).unwrap_or_default(),
            issue: n
                .get("issue")
                .map(|i| text(i, "identifier"))
                .filter(|s| !s.is_empty()),
            prompts: n
                .get("activities")
                .and_then(|a| a.get("nodes"))
                .and_then(Value::as_array)
                .map(|ps| {
                    ps.iter()
                        .map(|p| Prompt {
                            id: text(p, "id"),
                            signal: p.get("signal").and_then(Value::as_str).map(str::to_string),
                            created_at: text(p, "createdAt"),
                            author_id: p
                                .get("promptAuthor")
                                .map(|a| text(a, "id"))
                                .unwrap_or_default(),
                            author_name: p
                                .get("promptAuthor")
                                .map(|a| text(a, "displayName"))
                                .unwrap_or_default(),
                        })
                        .filter(|p| !p.id.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
        })
        .filter(|s| !s.id.is_empty())
        .collect())
}

pub(crate) fn parse_lookup(data: &Value) -> Result<Vec<Looked>, String> {
    let me = |n: &Value, k: &str| {
        n.get(k)
            .and_then(|u| u.get("isMe"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    Ok(nodes(data, "issues")?
        .iter()
        .map(|n| Looked {
            identifier: text(n, "identifier"),
            state_type: n.get("state").map(|s| text(s, "type")).unwrap_or_default(),
            mine: me(n, "delegate") || me(n, "assignee"),
        })
        .collect())
}

fn succeeded(data: &Value, field: &str) -> Result<(), String> {
    match data
        .get(field)
        .and_then(|r| r.get("success"))
        .and_then(Value::as_bool)
    {
        Some(true) => Ok(()),
        _ => Err(format!("Linear did not take the {field}")),
    }
}
