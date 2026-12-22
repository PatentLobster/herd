//! A twin of Linear's GraphQL API, as herd's intake uses it.

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::http::{now_ms, Handler, Reply, Request, Server};

/// One request herd sent: the operation, the `Authorization` header and the variables.
#[derive(Clone, Debug)]
pub struct LinearCall {
    /// `HerdIssues`, `HerdSessions`, `HerdLookup`, `HerdActivity`, `HerdPlan`, or `unknown`.
    pub op: String,
    /// The `Authorization` header as sent (`""` when there was none).
    pub auth: String,
    /// The request's variables.
    pub vars: Value,
}

#[derive(Clone, Debug)]
struct Issue {
    number: i64,
    title: String,
    /// Its description in Markdown; `""` is none, which Linear gives as `null`.
    description: String,
    /// The type of its workflow state: `triage`, `backlog`, `unstarted`, `started`,
    /// `completed` or `canceled`.
    state: String,
    /// Delegated to the agent user.
    delegated: bool,
}

#[derive(Clone, Debug)]
struct AgentSession {
    id: String,
    issue: i64,
    created_at: String,
    /// What people sent in it: prompts, a stop among them.
    prompts: Vec<Value>,
    /// What the agent put on it, oldest first: `{"type", "body"}`.
    activities: Vec<Value>,
    /// Every plan the agent set, oldest first.
    plans: Vec<Value>,
}

#[derive(Default)]
struct World {
    issues: Vec<Issue>,
    sessions: Vec<AgentSession>,
    calls: Vec<LinearCall>,
}

/// A twin of Linear's GraphQL API on a free local port: one workspace (`example-org`), one
/// team ([`LinearTwin::TEAM`]) and herd's agent user ([`LinearTwin::AGENT_ID`], named
/// [`LinearTwin::AGENT_NAME`]), whose token the twin is started with.
///
/// It answers, by operation name, the five operations herd sends: `HerdIssues` (the open
/// issues of the team delegated to the agent, with their descriptions, 50 a page),
/// `HerdSessions` (the agent's sessions with the prompts people sent in them), `HerdLookup`
/// (issues by number, in any state), `HerdActivity` (an activity on a session) and `HerdPlan`
/// (a session's plan, replaced whole). A request without the token is answered `401`; an
/// activity of a type or a plan step of a status Linear doesn't have, or one for a session
/// that doesn't exist, is refused with a GraphQL error and changes nothing. Every request is
/// recorded, refused or not.
pub struct LinearTwin {
    server: Server,
    world: Arc<Mutex<World>>,
}

impl LinearTwin {
    /// The team's key: issues are `EX-<number>`.
    pub const TEAM: &'static str = "EX";
    /// The id of herd's agent user.
    pub const AGENT_ID: &'static str = "agent-user-1";
    /// The name of herd's agent user, for `[linear] agent`.
    pub const AGENT_NAME: &'static str = "herd";

    /// Starts the twin on `127.0.0.1` and a free port; `token` is the agent user's token
    /// (sent as `Bearer <token>`, or bare for a personal key `lin_api_…`).
    pub fn start(token: &str) -> LinearTwin {
        let world: Arc<Mutex<World>> = Arc::default();
        let w = world.clone();
        let token = token.to_string();
        let handler: Handler = Arc::new(move |req| answer(req, &w, &token));
        LinearTwin {
            server: Server::start(handler),
            world,
        }
    }

    /// The endpoint to give herdd: `http://127.0.0.1:<port>/graphql`.
    pub fn url(&self) -> String {
        format!("http://{}/graphql", self.server.addr)
    }

    fn with<R>(&self, f: impl FnOnce(&mut World) -> R) -> R {
        f(&mut self.world.lock().unwrap())
    }

    /// An issue `EX-<number>` delegated to the agent, not started: a new one, or one that
    /// was there before, delegated again and not started.
    pub fn delegate(&self, number: i64, title: &str) {
        self.with(|w| {
            w.issues.retain(|i| i.number != number);
            w.issues.push(Issue {
                number,
                title: title.into(),
                description: String::new(),
                state: "unstarted".into(),
                delegated: true,
            });
        });
    }

    /// Writes an issue's description, as anyone who can edit the issue may; `""` takes it
    /// away. Panics for an issue the twin doesn't have.
    pub fn describe(&self, number: i64, description: &str) {
        self.with(|w| {
            w.issues
                .iter_mut()
                .find(|i| i.number == number)
                .unwrap_or_else(|| panic!("the Linear twin has no EX-{number}"))
                .description = description.into();
        });
    }

    /// Moves an issue to the workflow state of this type, and delegates it to the agent or
    /// takes it back. Panics for an issue the twin doesn't have.
    pub fn set(&self, number: i64, state: &str, delegated: bool) {
        self.with(|w| {
            let i = w
                .issues
                .iter_mut()
                .find(|i| i.number == number)
                .unwrap_or_else(|| panic!("the Linear twin has no EX-{number}"));
            i.state = state.into();
            i.delegated = delegated;
        });
    }

    /// An agent session of herd's agent on `EX-<number>`, created now.
    pub fn session(&self, id: &str, number: i64) {
        let at = herd_protocol::format_ms(now_ms());
        self.with(|w| {
            w.sessions.push(AgentSession {
                id: id.into(),
                issue: number,
                created_at: at,
                prompts: Vec::new(),
                activities: Vec::new(),
                plans: Vec::new(),
            })
        });
    }

    /// A person presses stop in a session, now. Panics for a session the twin doesn't have.
    pub fn stop(&self, session: &str, activity: &str, author_id: &str, author_name: &str) {
        let at = herd_protocol::format_ms(now_ms());
        self.with(|w| {
            let s = w
                .sessions
                .iter_mut()
                .find(|s| s.id == session)
                .unwrap_or_else(|| panic!("the Linear twin has no session {session}"));
            s.prompts.push(json!({
                "id": activity, "signal": "stop", "createdAt": at,
                "promptAuthor": {"id": author_id, "displayName": author_name},
            }));
        });
    }

    /// Every request of one operation, oldest first.
    pub fn calls(&self, op: &str) -> Vec<LinearCall> {
        self.with(|w| w.calls.iter().filter(|c| c.op == op).cloned().collect())
    }

    /// Every request, oldest first.
    pub fn all_calls(&self) -> Vec<LinearCall> {
        self.with(|w| w.calls.clone())
    }

    /// The activities herd put on a session, oldest first, as (type, body).
    pub fn activities(&self, session: &str) -> Vec<(String, String)> {
        self.with(|w| {
            w.sessions
                .iter()
                .filter(|s| s.id == session)
                .flat_map(|s| s.activities.iter())
                .map(|a| {
                    (
                        a["type"].as_str().unwrap_or("").to_string(),
                        a["body"].as_str().unwrap_or("").to_string(),
                    )
                })
                .collect()
        })
    }

    /// Each plan herd set on a session, oldest first, as its steps' statuses.
    pub fn plans(&self, session: &str) -> Vec<Vec<String>> {
        self.plan_steps(session)
            .into_iter()
            .map(|p| p.into_iter().map(|(_, status)| status).collect())
            .collect()
    }

    /// Each plan herd set on a session, oldest first, as its steps' (content, status).
    pub fn plan_steps(&self, session: &str) -> Vec<Vec<(String, String)>> {
        self.with(|w| {
            w.sessions
                .iter()
                .filter(|s| s.id == session)
                .flat_map(|s| s.plans.iter())
                .map(|p| {
                    p.as_array()
                        .into_iter()
                        .flatten()
                        .map(|step| {
                            (
                                step["content"].as_str().unwrap_or("").to_string(),
                                step["status"].as_str().unwrap_or("").to_string(),
                            )
                        })
                        .collect()
                })
                .collect()
        })
    }
}

const OPS: [&str; 5] = [
    "HerdIssues",
    "HerdSessions",
    "HerdLookup",
    "HerdActivity",
    "HerdPlan",
];

const ACTIVITY_TYPES: [&str; 5] = ["thought", "action", "elicitation", "response", "error"];
const PLAN_STATUSES: [&str; 4] = ["pending", "inProgress", "completed", "canceled"];

fn error(message: &str) -> Value {
    json!({"data": null, "errors": [{"message": message}]})
}

fn identifier(number: i64) -> String {
    format!("{}-{number}", LinearTwin::TEAM)
}

fn answer(req: Request, world: &Mutex<World>, token: &str) -> Reply {
    if req.method != "POST" || req.path() != "/graphql" {
        return Reply::json(404, &error("not found"));
    }
    let body = req.json().unwrap_or(Value::Null);
    let query = body["query"].as_str().unwrap_or("");
    // The operation's name, as `query HerdIssues(` or `mutation HerdPlan(` names it.
    let op = OPS
        .into_iter()
        .find(|op| {
            query.contains(&format!("query {op}")) || query.contains(&format!("mutation {op}"))
        })
        .unwrap_or("unknown")
        .to_string();
    let vars = body["variables"].clone();
    let auth = req.header("authorization").unwrap_or("").to_string();
    let mut w = world.lock().unwrap();
    w.calls.push(LinearCall {
        op: op.clone(),
        auth: auth.clone(),
        vars: vars.clone(),
    });
    if token.is_empty() || (auth != token && auth != format!("Bearer {token}")) {
        return Reply::json(
            401,
            &json!({"errors": [{"message": "Authentication required, not authenticated",
                                "extensions": {"code": "AUTHENTICATION_ERROR"}}]}),
        );
    }
    let team_ok = |v: &Value| v["team"].as_str() == Some(LinearTwin::TEAM);
    let answer = match op.as_str() {
        "HerdIssues" => {
            let open: Vec<&Issue> = w
                .issues
                .iter()
                .filter(|_| team_ok(&vars))
                .filter(|i| i.delegated && !["completed", "canceled"].contains(&i.state.as_str()))
                .collect();
            let from: usize = vars["after"]
                .as_str()
                .and_then(|c| c.strip_prefix('c'))
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            let page: Vec<Value> = open
                .iter()
                .skip(from)
                .take(50)
                .map(|i| {
                    let description = Some(&i.description).filter(|d| !d.is_empty());
                    json!({"id": format!("issue-{}", i.number), "identifier": identifier(i.number),
                           "number": i.number, "title": i.title, "description": description,
                           "url": format!("https://linear.app/example-org/issue/{}", identifier(i.number))})
                })
                .collect();
            let more = open.len() > from + 50;
            json!({"data": {
                "viewer": {"id": LinearTwin::AGENT_ID, "name": LinearTwin::AGENT_NAME,
                           "displayName": LinearTwin::AGENT_NAME},
                "issues": {"nodes": page, "pageInfo": {"hasNextPage": more,
                    "endCursor": if more { json!(format!("c{}", from + 50)) } else { Value::Null }}},
            }})
        }
        "HerdSessions" => {
            let mut sessions = w.sessions.clone();
            sessions.reverse();
            let nodes: Vec<Value> = sessions
                .iter()
                .take(50)
                .map(|s| {
                    let last: Vec<Value> = s
                        .prompts
                        .iter()
                        .skip(s.prompts.len().saturating_sub(20))
                        .cloned()
                        .collect();
                    json!({"id": s.id, "createdAt": s.created_at, "dismissedAt": null,
                           "appUser": {"id": LinearTwin::AGENT_ID},
                           "issue": {"identifier": identifier(s.issue)},
                           "activities": {"nodes": last}})
                })
                .collect();
            json!({"data": {"agentSessions": {"nodes": nodes}}})
        }
        "HerdLookup" => {
            let wanted: Vec<i64> = vars["numbers"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_f64)
                        .map(|n| n as i64)
                        .collect()
                })
                .unwrap_or_default();
            let nodes: Vec<Value> = w
                .issues
                .iter()
                .filter(|i| team_ok(&vars) && wanted.contains(&i.number))
                .map(|i| {
                    json!({"identifier": identifier(i.number), "state": {"type": i.state},
                           "delegate": if i.delegated { json!({"isMe": true}) } else { Value::Null },
                           "assignee": null})
                })
                .collect();
            json!({"data": {"issues": {"nodes": nodes}}})
        }
        "HerdActivity" => {
            let input = &vars["input"];
            let kind = input["content"]["type"].as_str().unwrap_or("");
            let id = input["agentSessionId"].as_str().unwrap_or("");
            match w.sessions.iter_mut().find(|s| s.id == id) {
                _ if !ACTIVITY_TYPES.contains(&kind) => error(&format!(
                    "Argument Validation Error: no activity type {kind:?}"
                )),
                None => error("Entity not found: AgentSession"),
                Some(s) => {
                    s.activities.push(input["content"].clone());
                    json!({"data": {"agentActivityCreate": {"success": true}}})
                }
            }
        }
        "HerdPlan" => {
            let plan = vars["input"]["plan"].clone();
            let id = vars["id"].as_str().unwrap_or("");
            let steps_ok = plan.as_array().is_some_and(|steps| {
                steps.iter().all(|s| {
                    s["content"].is_string()
                        && PLAN_STATUSES.contains(&s["status"].as_str().unwrap_or(""))
                })
            });
            match w.sessions.iter_mut().find(|s| s.id == id) {
                _ if !steps_ok => error("Argument Validation Error: a plan step Linear can't take"),
                None => error("Entity not found: AgentSession"),
                Some(s) => {
                    s.plans.push(plan);
                    json!({"data": {"agentSessionUpdate": {"success": true}}})
                }
            }
        }
        _ => return Reply::json(400, &error("unknown operation")),
    };
    Reply::json(200, &answer)
}
