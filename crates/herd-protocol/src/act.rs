//! The act check's plain data, shared by herd-exec (which answers it) and herdd (which asks
//! through its executor port), so no adapter maps between them.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::envelope::{ErrorBody, ErrorCode};
use crate::values::{ActorKind, PermMode, Role};

/// Who asks for an act.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckCaller {
    /// The derived actor kind.
    pub actor: ActorKind,
    /// The calling session, for actor `session`.
    pub session: Option<String>,
    /// That session's role.
    pub role: Option<Role>,
    /// True for the owner on the web channel: the request is the click.
    pub owner_web: bool,
    /// The rule id, for actor `rule` (a routine's agent name is `r-{rule}`, harness.md
    /// section 3; `rule.exec` runs only its own rule).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
}

/// What the act check established about the command, all resolved before the decision.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActFacts {
    /// `session.start`: the session id fixed at submit; `session.close`: the target.
    pub session: Option<String>,
    /// The manifest id.
    pub harness: Option<String>,
    /// The permission mode.
    pub perm: Option<PermMode>,
    /// The model.
    pub model: Option<String>,
    /// The exact first prompt or typed text.
    pub rendered: Option<String>,
    /// Plan id.
    pub plan: Option<String>,
    /// Item id.
    pub item: Option<String>,
    /// `owner/name`.
    pub repo: Option<String>,
    /// The act types into a pane.
    pub typing: bool,
    /// It types and the harness version has no composer pattern.
    pub typing_without_composer: bool,
    /// Whether `repo` is public, from the forge's facts; None = not known (treated as public
    /// by the comment cap: fail closed).
    #[serde(default)]
    pub repo_public: Option<bool>,
    /// The act points an agent at review comments (`nudge.comments`, `pr_session.start` with
    /// task `comments`): capped at `click` on a public repository unless `review.public_auto`.
    #[serde(default)]
    pub comments: bool,
    /// `dispatch.next`: no merge herd watched led to the item (it waits for nothing, the last
    /// of its dependencies became `done` some other way, or it or its dependencies changed
    /// after that), or herd already has an answer about the item (the owner dismissed an
    /// earlier `dispatch.next` of it, one ran, or one was refused for good). Such a dispatch
    /// is capped at `click`: herd starts by itself only what a merge it saw happen led to,
    /// and never what it was already answered about.
    #[serde(default)]
    pub bare: bool,
    /// `pr.merge`: the whole head the item's ready gate passed, the one the merge names.
    #[serde(default)]
    pub sha: Option<String>,
}

/// Why the act check said no.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Refusal {
    /// `Refused`, `Precondition`, `NotFound`, `BadRequest` or `Unavailable`.
    pub code: ErrorCode,
    /// The `detail.reason` value (an open set, for example `not_allowed`, `no_composer`).
    pub reason: String,
    /// One line for a person.
    pub message: String,
    /// True: store the command `refused` with `reason`. False: answer the error and store
    /// nothing.
    pub stored: bool,
}

impl Refusal {
    /// The error a caller sees for this refusal.
    pub fn to_error(&self) -> ErrorBody {
        ErrorBody::new(self.code, self.message.clone()).detail("reason", self.reason.clone())
    }
}

/// What the board may offer for one session (`sessions.list`): whether
/// `pane.focus` would pass the act check now, and the reason the act check (or `decide()`)
/// refuses `pane.reply`, `session.wake` or `session.restart` for a reason the board cannot
/// see in the row itself.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    /// `pane.focus` by the owner passes the act check: a live row with a pane whose binding
    /// is current, herd's own or one herd did not start.
    pub focusable: bool,
    /// Why `pane.focus` does not pass, when it does not.
    pub focus_refused: Option<String>,
    /// Act kind to reason: `pane.reply` and `session.wake` `no_composer`, `session.restart`
    /// `no_harness_session` or `no_resume`.
    pub unavailable: BTreeMap<String, String>,
    /// How herd's messages reach the session now, `hook` or `keys`: managed rows only.
    pub delivery: Option<String>,
}

/// `why` of the `item.state` event that makes an item `done` when herd watched its pull
/// request merge: herd's stored fact said the pull request was open, and this read says
/// merged. Only such a merge leads to a `dispatch.next` herd runs by itself.
///
/// It is not `pr merged`: that is what herd wrote for every merge before it told a watched
/// one from one it found, and a database from then still holds those events. An event that
/// says `pr merged` is read as any other `why` is: the merge was not watched.
pub const PR_MERGED: &str = "pr merged while herd watched";

/// `why` of the same event when herd found the pull request already merged: it never read
/// it open, or the item was recorded on a pull request herd knew as merged. The item is
/// `done` all the same, but anyone who may write an item can point one at an old merge, so
/// it leads to no start herd makes itself.
pub const PR_ALREADY_MERGED: &str = "pr already merged";

/// What herdd's dispatch rule finds to do in one look at the store. herd-exec answers it,
/// because whether an item may be dispatched and at which level are the act check's and
/// `decide()`'s to say; herdd files and withdraws.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchDue {
    /// The params of each `dispatch.next` to file.
    pub file: Vec<serde_json::Map<String, serde_json::Value>>,
    /// Waiting `dispatch.next` commands to withdraw.
    pub withdraw: Vec<DispatchWithdraw>,
}

/// One waiting `dispatch.next` that has nothing left to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchWithdraw {
    /// The command.
    pub command: String,
    /// The reason stored with it: `not_ready` (the item was started some other way, or is no
    /// longer `todo`), `superseded` (herd files it again: it would run by itself now, or it
    /// waited to run by itself and may not any more) or `dispatch_off` (the approved
    /// `policy.toml` has no `[dispatch]` table any more).
    pub reason: String,
    /// One line for a person.
    pub note: String,
}

/// The reasons a `dispatch.next` ends with when its item was not ready (or no longer was),
/// or when herdr was not connected at its moment of acting ([`HERDR_DOWN`]). A command that
/// ended so says nothing about whether the owner wants the item started, so it does not
/// count as the item's one command of a readiness, and herd raises no notice for it.
pub const DISPATCH_NOT_READY: &[&str] = &[
    "not_ready",
    "superseded",
    "dispatch_off",
    "state",
    "deps",
    "thin",
    "plan_archived",
    "worker_exists",
    "start_waiting",
    "start_unknown",
    HERDR_DOWN,
];

/// The reason the act check refuses a `dispatch.next` with while herdr is not connected:
/// nothing can be started, and nothing was tried. An outage must cost an item nothing, so
/// the refusal is no answer about the item ([`DISPATCH_NOT_READY`]).
pub const HERDR_DOWN: &str = "herdr_down";

/// The reason a start ends `failed` with when it lost herdr before an `agent.start` of it
/// launched anything: herd could not reach herdr for one of its requests (the request never
/// left), or a request or a check of the start came to nothing before `agent.start` was
/// sent and herdr had gone away (herdd held it for not connected, or for connected anew).
/// Either way no agent was started. For a `dispatch.next` it is the same outage as
/// [`HERDR_DOWN`], found a moment after the command began to run, and no answer about the
/// item either: herd files the item again when herdr is back, and raises no notice
/// ([`dispatch_notice`]).
pub const HERDR_UNAVAILABLE: &str = "herdr_unavailable";

/// The level a command was refused at, when its `reason` says it was refused only because
/// of its level: `level_off`, and `level_observe`, which a command gets that herd had let
/// run and whose level had fallen to `observe` right before herd acted. `None` for every
/// other reason. Such a refusal says what the level was at that moment and nothing about
/// what the command was about.
pub fn refused_at_level(reason: &str) -> Option<crate::Level> {
    match reason {
        "level_off" => Some(crate::Level::Off),
        "level_observe" => Some(crate::Level::Observe),
        _ => None,
    }
}

/// The reasons the start's check refuses a `dispatch.next` with for something the item
/// itself lacks. herdd files the item again once it has changed since that refusal.
pub const DISPATCH_ITEM_FACTS: &[&str] = &["repo", "worktree_exists"];

/// The notice herd raises when a `dispatch.next` it filed itself was refused, or ran and
/// `failed`: an item herd will not start by itself is never silent. `None` for an ending
/// that needs no notice: it was refused only for its level ([`refused_at_level`]), the item
/// was not ready any more, or herdr was not connected ([`HERDR_DOWN`], [`HERDR_UNAVAILABLE`]:
/// herd files the item again when herdr is back).
pub fn dispatch_notice(item: &str, command: &str, failed: bool, reason: &str) -> Option<String> {
    if refused_at_level(reason).is_some() || DISPATCH_NOT_READY.contains(&reason) {
        return None;
    }
    if failed && reason == HERDR_UNAVAILABLE {
        return None;
    }
    if failed {
        // A start can fail with its pane open (a trust dialog, say).
        return Some(format!(
            "the start herd made for {item} failed: dispatch.next {command} ({reason}). herd \
             does not file it again while the item stays ready; look at its pane if one \
             opened, or start it yourself with herd spawn"
        ));
    }
    let next = if DISPATCH_ITEM_FACTS.contains(&reason) {
        "herd files it again when the item changes"
    } else {
        "herd does not file it again while the item stays ready"
    };
    // `herd spawn` alone meets the same worktree and is refused as well.
    let how = if reason == "worktree_exists" {
        "to start it yourself in the worktree that is there, use herd spawn --force"
    } else {
        "to start it yourself, use herd spawn"
    };
    Some(format!(
        "herd did not start {item}: dispatch.next {command} was refused ({reason}). {next}; {how}"
    ))
}

/// What came of asking the judge about one worker that rests without progress (profile.md
/// section 6, "The judge"). herd-exec answers it; herdd records it and acts on it.
#[derive(Clone, Debug, PartialEq)]
pub enum Judged {
    /// No judge runs: the approved `rules.toml` has no `[judge]`, or it is not one the owner
    /// approved on the board. herd nudges as it does without a judge.
    Off,
    /// The judge answered.
    Answer {
        /// What it said.
        verdict: crate::JudgeVerdict,
        /// Its one line, cut to [`JUDGE_REASON_MAX`] characters.
        reason: String,
        /// What the call cost in US dollars, when the program said.
        cost_usd: Option<f64>,
    },
    /// No answer. herd nudges as it does without a judge.
    Failed {
        /// One word: `no_pane` (herd did not ask: it could not read the pane), `argv0`,
        /// `spawn`, `log`, `timeout`, `exit` or `malformed`.
        error: String,
        /// One line for a person.
        why: String,
        /// What the call cost in US dollars, when the program said.
        cost_usd: Option<f64>,
    },
    /// herdd stopped while the judge ran. Nothing is recorded, so herd asks again about the
    /// same stretch after the restart.
    Stopped,
}

/// The longest reason herd keeps from a judge's answer, in characters.
pub const JUDGE_REASON_MAX: usize = 200;

/// What came of giving one notice to the program `[notices]` of the approved `profile.toml`
/// names (profile.md section 2, `[notices]`). herd-exec runs it; herdd says so once when it
/// fails, and goes on with the next notice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoticeSent {
    /// No program is named: the notice goes nowhere.
    Off,
    /// The program read it and exited 0.
    Sent,
    /// It did not. Nothing is tried again.
    Failed {
        /// One word: `argv0`, `spawn`, `log`, `timeout` or `exit`.
        error: String,
        /// One line for a person.
        why: String,
    },
    /// herdd stopped while the program ran.
    Stopped,
}

/// The answer of a program herd asks something (the judge, the supervisor), and the cost the
/// program reported, from its standard output. The output is either the answer itself, one
/// JSON object with an optional `cost_usd`, or the result envelope of a CLI such as `claude -p
/// --output-format json`: an object whose `result` string holds the answer and whose
/// `total_cost_usd` is the cost. The answer object is the text from the first `{` to the last
/// `}`, so a Markdown code fence or a line around it doesn't matter. The cost comes back
/// whether or not the answer could be read: the call was paid for. Err says why the output is
/// no answer.
fn answer_object(out: &str) -> (Result<serde_json::Value, String>, Option<f64>) {
    let cost_of = |v: &serde_json::Value, key: &str| {
        v.get(key)
            .and_then(serde_json::Value::as_f64)
            .filter(|c| c.is_finite() && *c >= 0.0)
    };
    let whole: Option<serde_json::Value> = serde_json::from_str(out.trim()).ok();
    let envelope = whole
        .as_ref()
        .filter(|v| v.get("decision").is_none() && v.get("verdict").is_none())
        .and_then(|v| {
            v.get("result")
                .and_then(serde_json::Value::as_str)
                .map(|r| (v, r))
        });
    let (body, cost) = match envelope {
        Some((v, result)) => {
            let cost = cost_of(v, "total_cost_usd");
            if v.get("is_error").and_then(serde_json::Value::as_bool) == Some(true) {
                let why = first_line(result, SUPERVISOR_TEXT_MAX);
                return (Err(format!("the program reported an error: {why}")), cost);
            }
            (result.to_string(), cost)
        }
        None => (out.to_string(), None),
    };
    let object = match (body.find('{'), body.rfind('}')) {
        (Some(a), Some(b)) if a < b => &body[a..=b],
        _ => return (Err("the output holds no JSON object".into()), cost),
    };
    match serde_json::from_str::<serde_json::Value>(object) {
        Ok(v) => {
            let cost = cost.or_else(|| cost_of(&v, "cost_usd"));
            (Ok(v), cost)
        }
        Err(e) => (Err(format!("the output is not JSON: {e}")), cost),
    }
}

/// The judge's answer from its standard output, and the cost the program reported
/// ([`answer_object`]): one JSON object with a `verdict` (`done`, `continue`, `needs_user` or
/// `blocked`), an optional `reason` and an optional `cost_usd`, bare or in a CLI's result
/// envelope. The reason is cut to its first line and [`JUDGE_REASON_MAX`] characters. Err
/// says why the output is no answer.
pub fn judge_answer(out: &str) -> (Result<(crate::JudgeVerdict, String), String>, Option<f64>) {
    let (v, cost) = answer_object(out);
    let v = match v {
        Ok(v) => v,
        Err(why) => return (Err(why), cost),
    };
    let Some(verdict) = v.get("verdict").and_then(serde_json::Value::as_str) else {
        return (Err("the answer has no verdict".into()), cost);
    };
    let Ok(verdict) = crate::JudgeVerdict::parse(verdict) else {
        return (
            Err(format!(
                "the verdict {verdict:?} is not done, continue, needs_user or blocked"
            )),
            cost,
        );
    };
    let reason = v
        .get("reason")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(JUDGE_REASON_MAX)
        .collect();
    (Ok((verdict, reason)), cost)
}

/// What came of waking the supervisor once (profile.md section 6, "The supervisor").
/// herd-exec runs the program and answers it; herdd records it and posts what was decided.
#[derive(Clone, Debug, PartialEq)]
pub enum Supervised {
    /// No supervisor runs: the approved `rules.toml` has no `[supervisor]`, or it is not one
    /// the owner approved on the board.
    Off,
    /// The supervisor answered.
    Answer {
        /// What it decided, and its words.
        answer: SupervisorAnswer,
        /// What the call cost in US dollars, when the program said.
        cost_usd: Option<f64>,
    },
    /// No answer herd can use. herd posts nothing for the wake.
    Failed {
        /// One word: `argv0`, `spawn`, `log`, `timeout`, `exit` or `malformed`.
        error: String,
        /// One line for a person.
        why: String,
        /// What the call cost in US dollars, when the program said.
        cost_usd: Option<f64>,
    },
    /// herdd stopped while the supervisor ran. Nothing is recorded.
    Stopped,
}

/// The supervisor's decision about one wake, as herd keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupervisorAnswer {
    /// `silent`, `digest`, `tell` or `act`.
    pub decision: crate::SupervisorDecision,
    /// One line, cut to [`SUPERVISOR_TEXT_MAX`] characters; empty only for `silent`.
    pub text: String,
    /// For `act` only: the one herd command line it suggests for the owner to run. herd
    /// never runs it.
    pub command: Option<String>,
    /// For `act` only: the command herd files for it while it is on shift, as a kind and its
    /// params. Which kinds it may file, and about what, is herdd's to check.
    pub kind: Option<crate::CommandKind>,
    /// The params of `kind`; an empty object when the answer gives none.
    pub params: Option<serde_json::Map<String, serde_json::Value>>,
}

/// The longest params of a supervisor's `act`, as JSON, in bytes.
pub const SUPERVISOR_PARAMS_MAX: usize = 2000;

/// The longest line herd keeps from a supervisor's answer, in characters.
pub const SUPERVISOR_TEXT_MAX: usize = 200;

/// The longest herd command an `act` may suggest, in characters.
pub const SUPERVISOR_COMMAND_MAX: usize = 300;

/// The first non-empty line of `s`, trimmed and cut to `max` characters.
fn first_line(s: &str, max: usize) -> String {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect()
}

/// The suggested command of an `act`: one `herd` command line with no shell operators, so
/// the card shows exactly one herd command and nothing a shell would run beside it. Err says
/// why it is not.
pub fn supervisor_command(s: &str) -> Result<String, String> {
    let c = s.trim();
    if c.contains('\n') || c.chars().any(char::is_control) {
        return Err("the command is not one line".into());
    }
    if c.chars().count() > SUPERVISOR_COMMAND_MAX {
        return Err(format!(
            "the command is longer than {SUPERVISOR_COMMAND_MAX} characters"
        ));
    }
    if c.split_whitespace().next() != Some("herd") || c == "herd" {
        return Err("the command is not a herd command".into());
    }
    if let Some(op) = ['`', '$', ';', '|', '&', '<', '>', '\\']
        .into_iter()
        .find(|o| c.contains(*o))
    {
        return Err(format!("the command holds the shell operator {op:?}"));
    }
    Ok(c.to_string())
}

/// The supervisor's answer from its standard output, and the cost the program reported.
///
/// The output is either the decision itself, one JSON object such as `{"decision": "tell",
/// "text": "…"}` with an optional `cost_usd`, or the result envelope of a CLI such as `claude
/// -p --output-format json`: an object whose `result` string holds the decision and whose
/// `total_cost_usd` is the cost. The decision object is the text from the first `{` to the
/// last `}`, so a code fence around it doesn't matter. `decision` is `silent`, `digest`,
/// `tell` or `act`; `text` is required for all but `silent` and cut to its first line. An
/// `act` names `command`, one herd command line for the owner ([`supervisor_command`]), or
/// `kind` with optional `params`, the command herd files on shift, or both; they are dropped
/// for the other decisions. The cost comes back whether or not the answer could be read: the
/// call was paid for.
pub fn supervisor_answer(out: &str) -> (Result<SupervisorAnswer, String>, Option<f64>) {
    let (v, cost) = answer_object(out);
    let v = match v {
        Ok(v) => v,
        Err(why) => return (Err(why), cost),
    };
    let Some(decision) = v.get("decision").and_then(serde_json::Value::as_str) else {
        return (Err("the answer has no decision".into()), cost);
    };
    let Ok(decision) = crate::SupervisorDecision::parse(decision) else {
        return (
            Err(format!(
                "the decision {decision:?} is not silent, digest, tell or act"
            )),
            cost,
        );
    };
    let text = first_line(
        v.get("text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(""),
        SUPERVISOR_TEXT_MAX,
    );
    if text.is_empty() && decision != crate::SupervisorDecision::Silent {
        return (Err(format!("a {decision} needs a text")), cost);
    }
    if decision != crate::SupervisorDecision::Act {
        return (
            Ok(SupervisorAnswer {
                decision,
                text,
                command: None,
                kind: None,
                params: None,
            }),
            cost,
        );
    }
    let command = match v.get("command").and_then(serde_json::Value::as_str) {
        Some(c) => match supervisor_command(c) {
            Ok(c) => Some(c),
            Err(why) => return (Err(why), cost),
        },
        None => None,
    };
    let (kind, params) = match supervisor_filing(&v) {
        Ok(k) => k,
        Err(why) => return (Err(why), cost),
    };
    if command.is_none() && kind.is_none() {
        return (Err("an act needs a command or a kind".into()), cost);
    }
    (
        Ok(SupervisorAnswer {
            decision,
            text,
            command,
            kind,
            params,
        }),
        cost,
    )
}

/// The `kind` and `params` of an `act`, when it names a kind: a command kind herd knows, and
/// params that are one JSON object of at most [`SUPERVISOR_PARAMS_MAX`] bytes.
#[allow(clippy::type_complexity)]
fn supervisor_filing(
    v: &serde_json::Value,
) -> Result<
    (
        Option<crate::CommandKind>,
        Option<serde_json::Map<String, serde_json::Value>>,
    ),
    String,
> {
    let Some(k) = v.get("kind").filter(|k| !k.is_null()) else {
        return Ok((None, None));
    };
    let Some(k) = k.as_str() else {
        return Err("the kind is not a string".into());
    };
    let kind = crate::CommandKind::parse(k).map_err(|_| {
        format!(
            "the kind {:?} is not a herd command kind",
            first_line(k, 64)
        )
    })?;
    let params = match v.get("params") {
        None | Some(serde_json::Value::Null) => serde_json::Map::new(),
        Some(serde_json::Value::Object(m)) => m.clone(),
        Some(_) => return Err("the params are not a JSON object".into()),
    };
    if serde_json::to_string(&params).map_or(true, |s| s.len() > SUPERVISOR_PARAMS_MAX) {
        return Err(format!(
            "the params are longer than {SUPERVISOR_PARAMS_MAX} bytes"
        ));
    }
    Ok((Some(kind), Some(params)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::JudgeVerdict;

    #[test]
    fn a_judge_answer_is_one_json_object_with_a_known_verdict() {
        // The four answers, bare and in the code fence a model likes to add.
        for (text, want) in [
            (
                r#"{"verdict":"done","reason":"PR open"}"#,
                JudgeVerdict::Done,
            ),
            (
                "```json\n{\"verdict\": \"continue\", \"reason\": \"tests left\"}\n```\n",
                JudgeVerdict::Continue,
            ),
            (
                "Here it is: {\"verdict\":\"needs_user\",\"reason\":\"asks which API\"}",
                JudgeVerdict::NeedsUser,
            ),
            (r#"{"verdict":"blocked"}"#, JudgeVerdict::Blocked),
        ] {
            assert_eq!(judge_answer(text).0.map(|a| a.0), Ok(want), "{text}");
        }
        // The reason is one line, cut.
        let long = format!(
            r#"{{"verdict":"done","reason":"\n  first line  \nsecond {}"}}"#,
            "x".repeat(400)
        );
        assert_eq!(judge_answer(&long).0.unwrap().1, "first line");
        let long = format!(r#"{{"verdict":"done","reason":"{}"}}"#, "y".repeat(400));
        assert_eq!(
            judge_answer(&long).0.unwrap().1.chars().count(),
            JUDGE_REASON_MAX
        );
        // A malformed answer is no answer: herd falls back to the nudge.
        for bad in [
            "",
            "I think it is done.",
            "{not json}",
            r#"{"reason":"no verdict"}"#,
            r#"{"verdict":"stop"}"#,
            r#"{"verdict":"Done"}"#,
            r#"{"verdict":1}"#,
            "} {",
        ] {
            assert!(judge_answer(bad).0.is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_judge_reports_its_cost_beside_the_answer_or_in_its_envelope() {
        // Bare: `cost_usd` beside the verdict. None when it says nothing.
        let (a, cost) = judge_answer(r#"{"verdict":"done","cost_usd":0.004}"#);
        assert_eq!(a.unwrap().0, JudgeVerdict::Done);
        assert_eq!(cost, Some(0.004));
        assert_eq!(judge_answer(r#"{"verdict":"done"}"#).1, None);
        // A cost that is no amount is no cost.
        for bad in [r#""0.1""#, "-1", "null"] {
            let (_, cost) = judge_answer(&format!(r#"{{"verdict":"done","cost_usd":{bad}}}"#));
            assert_eq!(cost, None, "{bad}");
        }
        // The envelope of `claude -p --output-format json`: the verdict in `result`, the cost
        // beside it, a code fence or not.
        let envelope = serde_json::json!({
            "type": "result", "subtype": "success", "is_error": false,
            "result": "```json\n{\"verdict\":\"continue\",\"reason\":\"tests left\"}\n```",
            "total_cost_usd": 0.0021,
        })
        .to_string();
        let (a, cost) = judge_answer(&envelope);
        assert_eq!(
            a.unwrap(),
            (JudgeVerdict::Continue, "tests left".to_string())
        );
        assert_eq!(cost, Some(0.0021));
        // An answer herd can't read, or an error the CLI reports, still has its cost: the
        // call was paid for.
        let unread = serde_json::json!({"type": "result", "is_error": false,
                                        "result": "It is done.", "total_cost_usd": 0.002})
        .to_string();
        assert_eq!(judge_answer(&unread).1, Some(0.002));
        assert!(judge_answer(&unread).0.is_err());
        let failed = serde_json::json!({"type": "result", "is_error": true,
                                        "result": "API error", "total_cost_usd": 0.001})
        .to_string();
        let (a, cost) = judge_answer(&failed);
        assert!(a.unwrap_err().contains("API error"));
        assert_eq!(cost, Some(0.001));
    }
    #[test]
    fn a_supervisor_answer_is_one_decision_with_its_line() {
        use crate::SupervisorDecision as D;
        let (a, cost) = supervisor_answer(r#"{"decision":"silent"}"#);
        assert_eq!(a.unwrap().decision, D::Silent);
        assert_eq!(cost, None);
        let (a, cost) = supervisor_answer(
            "```json\n{\"decision\":\"tell\",\"text\":\"3b waits on you\",\"cost_usd\":0.02}\n```",
        );
        let a = a.unwrap();
        assert_eq!(
            (a.decision, a.text.as_str(), a.command),
            (D::Tell, "3b waits on you", None)
        );
        assert_eq!(cost, Some(0.02));
        // An act carries one herd command line.
        let (a, _) = supervisor_answer(
            r#"{"decision":"act","text":"start 3c","command":"herd spawn demo/3c"}"#,
        );
        assert_eq!(a.unwrap().command.as_deref(), Some("herd spawn demo/3c"));
        // A digest's command is dropped.
        let (a, _) = supervisor_answer(
            r#"{"decision":"digest","text":"3b is fine","command":"herd spawn demo/3c"}"#,
        );
        assert_eq!(a.unwrap().command, None);
        // The envelope of `claude -p --output-format json`: the decision in `result`, the cost
        // beside it.
        let envelope = serde_json::json!({
            "type": "result", "subtype": "success", "is_error": false,
            "result": "{\"decision\":\"digest\",\"text\":\"all quiet\"}",
            "total_cost_usd": 0.0123,
        })
        .to_string();
        let (a, cost) = supervisor_answer(&envelope);
        assert_eq!(a.unwrap().decision, D::Digest);
        assert_eq!(cost, Some(0.0123));
        // A CLI that reports an error still reports its cost.
        let failed = serde_json::json!({
            "type": "result", "is_error": true, "result": "API error", "total_cost_usd": 0.01,
        })
        .to_string();
        let (a, cost) = supervisor_answer(&failed);
        assert!(a.unwrap_err().contains("API error"));
        assert_eq!(cost, Some(0.01));
        // On shift an act names the command herd files, as a kind and its params.
        let (a, _) = supervisor_answer(
            r#"{"decision":"act","text":"hold 3c","kind":"lit.force","params":{"item":"demo/3c"}}"#,
        );
        let a = a.unwrap();
        assert_eq!(a.kind, Some(crate::CommandKind::LitForce));
        assert_eq!(a.params.unwrap()["item"], "demo/3c");
        assert_eq!(a.command, None);
        let (a, _) =
            supervisor_answer(r#"{"decision":"act","text":"stop it","kind":"session.close"}"#);
        assert_eq!(a.unwrap().params, Some(serde_json::Map::new()));
        // A tell's kind is dropped like its command.
        let (a, _) =
            supervisor_answer(r#"{"decision":"tell","text":"fine","kind":"session.close"}"#);
        assert_eq!(a.unwrap().kind, None);
    }

    #[test]
    fn a_malformed_supervisor_answer_is_no_answer() {
        for bad in [
            "",
            "Nothing to do.",
            "{not json}",
            r#"{"text":"no decision"}"#,
            r#"{"decision":"merge","text":"x"}"#,
            r#"{"decision":"tell"}"#,
            r#"{"decision":"tell","text":"   "}"#,
            r#"{"decision":"act","text":"do it"}"#,
            r#"{"decision":"act","text":"do it","command":"rm -rf ~"}"#,
            r#"{"decision":"act","text":"do it","command":"herd spawn demo/3c; rm -rf ~"}"#,
            r#"{"decision":"act","text":"do it","command":"herd tell demo -m $(cat ~/.ssh/id)"}"#,
            r#"{"decision":"act","text":"do it","command":"herd"}"#,
            r#"{"decision":"act","text":"do it","kind":"rm.rf"}"#,
            r#"{"decision":"act","text":"do it","kind":3}"#,
            r#"{"decision":"act","text":"do it","kind":"lit.force","params":"demo/3c"}"#,
        ] {
            assert!(supervisor_answer(bad).0.is_err(), "{bad:?}");
        }
        // The text is one line, cut.
        let long = format!(r#"{{"decision":"tell","text":"{}"}}"#, "y".repeat(400));
        assert_eq!(
            supervisor_answer(&long).0.unwrap().text.chars().count(),
            SUPERVISOR_TEXT_MAX
        );
    }
}
