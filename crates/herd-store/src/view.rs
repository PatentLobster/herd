//! Reads. A [`View`] is one consistent snapshot of the store: either a read
//! transaction on a read-only connection (`Store::read`) or the inside of a
//! write transaction (a `Tx` dereferences to a `View`).

use std::collections::{HashMap, HashSet};

use crate::engine::Conn;
use crate::error::{Error, Gap, GapReason, Result};
use crate::model::*;
use crate::schema::{self, Counts};

/// How many rows one event read looks at before it answers with what it has
/// and `more = true`. Keeps a filtered read over a long log bounded.
const SCAN_BUDGET: usize = 20_000;

pub struct View<'a> {
    pub(crate) conn: &'a Conn,
    pub(crate) ident: &'a Identity,
}

impl View<'_> {
    /// Machine id, epoch and profile of this store.
    pub fn identity(&self) -> &Identity {
        self.ident
    }

    // ----------------------------------------------------------------- events

    /// The newest cursor; `<epoch>:0` for an empty log.
    pub fn head(&self) -> Result<Cursor> {
        Ok(Cursor::new(
            &self.ident.epoch,
            schema::event_max_seq(self.conn)?,
        ))
    }

    /// The cursor of the oldest event kept; equal to `head` for an empty log.
    pub fn oldest(&self) -> Result<Cursor> {
        Ok(Cursor::new(
            &self.ident.epoch,
            schema::event_min_seq(self.conn)?,
        ))
    }

    /// Checks a cursor against the log (wire.md section 6). Returns the seq
    /// to read after.
    pub(crate) fn check_cursor(&self, c: &Cursor) -> Result<i64> {
        let head = schema::event_max_seq(self.conn)?;
        let oldest = schema::event_min_seq(self.conn)?;
        let reason = if c.epoch != self.ident.epoch {
            Some(GapReason::EpochChanged)
        } else if c.seq > head {
            Some(GapReason::Ahead)
        } else if c.seq < 0 || (oldest > 0 && c.seq + 1 < oldest) {
            // At least one event after the cursor is gone.
            Some(GapReason::Pruned)
        } else {
            None
        };
        match reason {
            Some(reason) => Err(Error::Gap(Gap {
                reason,
                oldest: Cursor::new(&self.ident.epoch, oldest),
                head: Cursor::new(&self.ident.epoch, head),
            })),
            None => Ok(c.seq),
        }
    }

    /// Reads events after a cursor: the only way to read events.
    pub fn events(&self, q: &EventQuery) -> Result<EventPage> {
        let head_seq = schema::event_max_seq(self.conn)?;
        let head = Cursor::new(&self.ident.epoch, head_seq);
        let start = match &q.since {
            Since::Head => {
                return Ok(EventPage {
                    events: Vec::new(),
                    next: head.clone(),
                    head,
                    more: false,
                })
            }
            Since::Zero => (schema::event_min_seq(self.conn)? - 1).max(0),
            Since::Cursor(c) => self.check_cursor(c)?,
        };
        let limit = q.limit.clamp(1, EventQuery::MAX_LIMIT);
        let unfiltered = q.filter == EventFilter::default();
        // The reader of an inbox is resolved once per read, from the rows of this snapshot.
        let mut inbox = match &q.filter.inbox {
            Some(reader) => Some(Inbox::resolve(self, reader)?),
            None => None,
        };
        let chunk = if unfiltered { limit } else { limit.max(512) } as i64;
        let mut at = start;
        let mut scanned = 0usize;
        let mut events = Vec::new();
        'scan: while scanned < SCAN_BUDGET {
            let rows = schema::events_after(self.conn, at, chunk)?;
            let last_chunk = (rows.len() as i64) < chunk;
            for e in rows {
                at = e.seq;
                scanned += 1;
                let keep = unfiltered
                    || (q.filter.matches_fields(&e)
                        && match inbox.as_mut() {
                            Some(inbox) => inbox.has_news(self, &e)?,
                            None => true,
                        });
                if keep {
                    events.push(e);
                    if events.len() == limit {
                        break 'scan;
                    }
                }
            }
            if last_chunk {
                break;
            }
        }
        Ok(EventPage {
            events,
            next: Cursor::new(&self.ident.epoch, at),
            more: at < head_seq,
            head,
        })
    }

    /// The saved cursor of a named reader.
    pub fn consumer(&self, name: &str) -> Result<Option<Consumer>> {
        schema::consumer_get(self.conn, name)
    }

    // ------------------------------------------------------- plans and items

    pub fn plan(&self, id: &str) -> Result<Option<Plan>> {
        schema::plan_get(self.conn, id)
    }

    pub fn plans(&self) -> Result<Vec<Plan>> {
        schema::plan_list(self.conn)
    }

    /// The plans whose planner is this session, by id.
    pub fn plans_of_planner(&self, session_id: &str) -> Result<Vec<Plan>> {
        schema::plans_of_planner(self.conn, session_id)
    }

    pub fn item(&self, id: &str) -> Result<Option<Item>> {
        schema::item_get(self.conn, id)
    }

    pub(crate) fn need_item(&self, id: &str) -> Result<Item> {
        self.item(id)?.ok_or_else(|| Error::not_found("item", id))
    }

    pub fn items(&self, filter: &ItemFilter) -> Result<Vec<Item>> {
        let mut rows = schema::item_list(self.conn, filter.plan.as_deref())?;
        if !filter.states.is_empty() {
            rows.retain(|i| filter.states.contains(&i.state));
        }
        Ok(rows)
    }

    pub fn items_by_pr(&self, repo: &str, pr_number: i64) -> Result<Vec<Item>> {
        schema::item_by_pr(self.conn, repo, pr_number)
    }

    /// v1 addressing: the items of one note.
    pub fn items_by_note(&self, note_path: &str) -> Result<Vec<Item>> {
        schema::item_by_note(self.conn, note_path)
    }

    /// The items this item depends on (direct edges).
    pub fn deps(&self, item: &str) -> Result<Vec<ItemDep>> {
        schema::deps_of(self.conn, item)
    }

    /// The items that depend on this item (direct edges).
    pub fn dependents(&self, item: &str) -> Result<Vec<ItemDep>> {
        schema::dependents_of(self.conn, item)
    }

    /// What herd's own log says about when an item was made, when it last changed and how
    /// it came to its state. Three reads of the `events_by_item` index, each from the newest
    /// (or oldest) event of the item to the first of the kinds wanted, never the whole log.
    pub fn item_log(&self, item: &str) -> Result<ItemLog> {
        schema::item_log(self.conn, item, &[])
    }

    /// As [`View::item_log`], but for `changed` an `item.changed` event whose cause is one
    /// of `causes` (command ids) is not counted: what those commands wrote on the item is
    /// no change of it.
    pub fn item_log_without(&self, item: &str, causes: &[String]) -> Result<ItemLog> {
        schema::item_log(self.conn, item, causes)
    }

    /// The startable items of a plan: `todo`, every dependency `done`, no
    /// worker session `starting` or `live` (data.md section 4).
    pub fn startable(&self, plan: &str) -> Result<Vec<String>> {
        schema::startable(self.conn, plan)
    }

    pub fn reports(&self, item: &str) -> Result<Vec<Report>> {
        schema::reports_of_item(self.conn, item)
    }

    pub fn report(&self, id: i64) -> Result<Option<Report>> {
        schema::report_get(self.conn, id)
    }

    /// The head commit the facts hold for an item: its PR's head, else its
    /// branch's head. None when no fact is stored.
    pub fn item_head(&self, item: &Item) -> Result<Option<String>> {
        let Some(repo) = &item.repo else {
            return Ok(None);
        };
        let key = if let Some(n) = item.pr_number {
            (FactSource::Forge, format!("pr:{repo}#{n}"))
        } else if let Some(branch) = &item.branch {
            (FactSource::Git, format!("ref:{repo}@{branch}"))
        } else {
            return Ok(None);
        };
        Ok(schema::fact_get(self.conn, key.0.as_str(), &key.1)?
            .map(|f| f.head)
            .filter(|h| !h.is_empty()))
    }

    /// The review queue of `[backpressure]` (profile.md section 3): what waits for the
    /// owner. An item that is neither `done` nor `closed` waits when it is `ready`, when it
    /// is `draft` with a counted `merge` verdict for the head it has now, or when the forge
    /// reads its pull request as open and ready to merge ([`pr_ready_to_merge`]). Each pull request is
    /// one entry, however many items record it; an item with none is an entry of its own.
    /// Ordered by plan and key.
    pub fn waiting_for_owner(&self) -> Result<Vec<Waiting>> {
        let mut out: Vec<Waiting> = Vec::new();
        for item in self.items(&ItemFilter::default())? {
            if matches!(item.state, ItemState::Done | ItemState::Closed) {
                continue;
            }
            let pr = match (&item.repo, item.pr_number) {
                (Some(repo), Some(n)) => Some(format!("{repo}#{n}")),
                _ => None,
            };
            if pr.is_some() && out.iter().any(|w| w.pr == pr) {
                continue;
            }
            let why = if item.state == ItemState::Ready {
                Some("ready")
            } else if item.state == ItemState::Draft
                && item.verdict == Some(Verdict::Merge)
                && item.verdict_sha.is_some()
                && item.verdict_sha == self.item_head(&item)?
            {
                Some("verdict")
            } else {
                let snap = match &pr {
                    Some(name) => self.fact(FactSource::Forge, &format!("pr:{name}"))?,
                    None => None,
                };
                let open = |s: &serde_json::Value| s["state"].as_str().unwrap_or("open") == "open";
                snap.map(|f| f.snapshot.to_value())
                    .is_some_and(|s| open(&s) && pr_ready_to_merge(&s))
                    .then_some("approved")
            };
            if let Some(why) = why {
                out.push(Waiting {
                    item: item.id,
                    pr,
                    why,
                });
            }
        }
        Ok(out)
    }

    /// The head an item's ready gate passed, as the `item.milestone` that passed it
    /// recorded (`result.gate.head`), while it still speaks for the item: no state change
    /// of the item came after it. None when the item became ready some other way (forced,
    /// or before herd recorded the head) or changed state since.
    pub fn gate_head(&self, item: &Item) -> Result<Option<String>> {
        let rows = self.commands(&CommandFilter {
            item: Some(item.id.clone()),
            kind: Some(herd_protocol::CommandKind::ItemMilestone),
            statuses: vec![herd_protocol::CommandStatus::Done],
            ..CommandFilter::default()
        })?;
        let head = |c: &Command| {
            c.result
                .as_ref()
                .and_then(|r| r.to_value()["gate"]["head"].as_str().map(str::to_string))
        };
        let Some((at, sha)) = rows
            .iter()
            .filter_map(|c| Some((c.created_at, head(c)?)))
            .max_by_key(|(at, _)| *at)
        else {
            return Ok(None);
        };
        let since = self.item_log(&item.id)?.state.map(|m| m.at);
        Ok(since.is_none_or(|s| at >= s).then_some(sha))
    }

    /// The head of an item's pull request that is due for a review (profile.md section 3,
    /// "`[reviews]`"): the item is a `ready` `pr` item that records a PR, its ready gate
    /// passed a head since it last changed state, the forge still reads the PR at that head,
    /// and nobody gave a verdict for it. `Err` says why not: a reason and a sentence. Who
    /// reviews it now is [`View::reviewer_at_work`]'s.
    pub fn review_head(&self, item: &Item) -> Result<std::result::Result<String, ReviewWait>> {
        let wait = |reason: &'static str, why: String| Ok(Err(ReviewWait { reason, why }));
        if item.done_rule != herd_protocol::DoneRule::PrMerged {
            return wait(
                "done_rule",
                format!("item {} is not done by a merged pull request", item.id),
            );
        }
        if item.state != herd_protocol::ItemState::Ready {
            return wait(
                "state",
                format!("item {} is {}, not ready", item.id, item.state),
            );
        }
        if item.repo.is_none() || item.pr_number.is_none() {
            return wait("pr", format!("item {} records no pull request", item.id));
        }
        let Some(sha) = self.gate_head(item)? else {
            return wait(
                "gate",
                format!(
                    "the ready gate has not passed a head since item {} last changed state",
                    item.id
                ),
            );
        };
        let short = |s: &str| s.chars().take(7).collect::<String>();
        match self.item_head(item)? {
            Some(head) if head.eq_ignore_ascii_case(&sha) => {}
            head => {
                return wait(
                    "head_moved",
                    format!(
                        "the pull request of item {} is at {}, not at {}, the head its ready \
                         gate passed",
                        item.id,
                        head.as_deref().map_or("an unknown head".into(), short),
                        short(&sha)
                    ),
                );
            }
        }
        if item
            .verdict_sha
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case(&sha))
        {
            return wait(
                "reviewed",
                format!("item {} has a verdict for {} already", item.id, short(&sha)),
            );
        }
        Ok(Ok(sha))
    }

    /// A reviewer of the item that is at work, if there is one: `starting`, or `live` and
    /// not resting. A reviewer that rests has stopped, whether it gave its verdict or not,
    /// and holds no new review back.
    pub fn reviewer_at_work(&self, item: &str) -> Result<Option<Session>> {
        Ok(self
            .sessions(&SessionFilter {
                item: Some(item.to_string()),
                states: vec![SessionState::Starting, SessionState::Live],
                ..SessionFilter::default()
            })?
            .into_iter()
            .find(|s| {
                s.role.as_deref() == Some(herd_protocol::Role::Reviewer.as_str())
                    && (s.state == SessionState::Starting || !s.status.is_resting())
            }))
    }

    // --------------------------------------------------------------- sessions

    pub fn session(&self, id: &str) -> Result<Option<Session>> {
        schema::session_get(self.conn, id)
    }

    pub(crate) fn need_session(&self, id: &str) -> Result<Session> {
        self.session(id)?
            .ok_or_else(|| Error::not_found("session", id))
    }

    pub fn sessions(&self, filter: &SessionFilter) -> Result<Vec<Session>> {
        let mut rows =
            schema::session_list(self.conn, filter.plan.as_deref(), filter.item.as_deref())?;
        if !filter.states.is_empty() {
            rows.retain(|s| filter.states.contains(&s.state));
        }
        Ok(rows)
    }

    pub fn session_by_terminal(&self, terminal_id: &str) -> Result<Option<Session>> {
        schema::session_by_terminal(self.conn, terminal_id)
    }

    pub fn session_by_harness_id(&self, harness: &str, id: &str) -> Result<Option<Session>> {
        schema::session_by_harness_id(self.conn, harness, id)
    }

    /// The `live` session bound to a pane; of several, the one bound last (actor
    /// derivation, wire.md section 5).
    pub fn live_session_by_pane(&self, pane_id: &str) -> Result<Option<Session>> {
        schema::session_live_by_pane(self.conn, pane_id)
    }

    /// Whether `session.adopt` may give the row `id` what `a` says (wire.md section 8): the
    /// row and its plan id as the adoption would set it. The row has no role and is `live`
    /// and bound; a planner's plan exists and has no starting or live planner; a worker's item
    /// exists, is not `done` or `closed` and has no starting or live worker; a desk is the
    /// only starting or live desk (a restored one does not count, as for `herd desk`).
    ///
    /// `not_found` for the row, the plan or the item. `precondition`: `state` for a row that
    /// has a role or is not live and bound, or an item that is `done` or `closed`; `in_use`
    /// for the planner, worker or desk there is already. `rule` for any other role.
    pub fn adoption_check(&self, id: &str, a: &Adoption) -> Result<(Session, Option<String>)> {
        let s = self.need_session(id)?;
        if s.role.is_some() {
            return Err(Error::precondition(
                "state",
                format!("session {id} is herd's already: there is nothing to adopt"),
            ));
        }
        if s.state != SessionState::Live || s.terminal_id.is_none() || s.pane_id.is_none() {
            return Err(Error::precondition(
                "state",
                format!(
                    "session {id} is {} and not bound: only a live agent is adopted",
                    s.state
                ),
            ));
        }
        let active = |x: &Session| matches!(x.state, SessionState::Starting | SessionState::Live);
        let plan_id = match a.role {
            Role::Planner => {
                let plan = a.plan.as_deref().unwrap_or_default();
                let p = self
                    .plan(plan)?
                    .ok_or_else(|| Error::not_found("plan", plan))?;
                if let Some(ps) = p.planner_session_id.as_deref() {
                    if self.session(ps)?.is_some_and(|x| active(&x)) {
                        return Err(Error::precondition(
                            "in_use",
                            format!(
                                "plan {plan} has planner session {ps}: close it first, then \
                                 adopt this one"
                            ),
                        ));
                    }
                }
                Some(p.id)
            }
            Role::Worker => {
                let item = a.item.as_deref().unwrap_or_default();
                let i = self.need_item(item)?;
                if matches!(i.state, ItemState::Done | ItemState::Closed) {
                    return Err(Error::precondition(
                        "state",
                        format!(
                            "item {item} is {}: there is no work to adopt it for",
                            i.state
                        ),
                    ));
                }
                let worker = Role::Worker.as_str();
                let filter = SessionFilter {
                    item: Some(item.to_string()),
                    ..SessionFilter::default()
                };
                if let Some(w) = self
                    .sessions(&filter)?
                    .into_iter()
                    .find(|x| x.role.as_deref() == Some(worker) && active(x))
                {
                    return Err(Error::precondition(
                        "in_use",
                        format!("item {item} has worker session {} ({})", w.id, w.state),
                    ));
                }
                Some(i.plan_id)
            }
            Role::Desk => {
                let desk = Role::Desk.as_str();
                for x in self.sessions(&SessionFilter {
                    states: vec![SessionState::Starting, SessionState::Live],
                    ..SessionFilter::default()
                })? {
                    let restored = x.terminal_id.is_some() && !self.bound_by_herd(&x.id)?;
                    if x.role.as_deref() == Some(desk) && !restored {
                        return Err(Error::precondition(
                            "in_use",
                            format!("desk session {} is {}: there is one desk", x.id, x.state),
                        ));
                    }
                }
                None
            }
            other => {
                return Err(Error::rule(format!(
                    "an adopted session is a planner, a worker or a desk, not a {other}"
                )))
            }
        };
        Ok((s, plan_id))
    }

    /// Whether the session's current binding is one herd made for an agent it started: the
    /// row has a role (herd started it; an unmanaged row has none), and its newest
    /// `session.bound` event exists and is not `restored`. A restored binding (data.md
    /// section 5, orders 1, 2b, 2c) names an agent herd did not start, and herdr reuses pane
    /// ids, so that agent may be the owner's: herd never reads, types into or closes it.
    pub fn bound_by_herd(&self, session_id: &str) -> Result<bool> {
        match schema::session_get(self.conn, session_id)? {
            Some(s) if s.role.is_some() => {}
            _ => return Ok(false),
        }
        Ok(match schema::session_last_bound(self.conn, session_id)? {
            Some(payload) => serde_json::from_str::<serde_json::Value>(&payload)
                .is_ok_and(|v| v.get("restored") != Some(&serde_json::Value::Bool(true))),
            None => false,
        })
    }

    /// Whether the session's current binding is a restored one: its newest `session.bound`
    /// event says `restored` (data.md section 5). The agent in the pane was started again by
    /// herdr or by the owner, not by herd, and it usually resumes a conversation. A row with
    /// no `session.bound` event answers false.
    pub fn bound_restored(&self, session_id: &str) -> Result<bool> {
        Ok(match schema::session_last_bound(self.conn, session_id)? {
            Some(payload) => serde_json::from_str::<serde_json::Value>(&payload)
                .is_ok_and(|v| v.get("restored") == Some(&serde_json::Value::Bool(true))),
            None => false,
        })
    }

    /// Whether the agent the session is bound to is one herd did not start: its newest
    /// binding is restored ([`View::bound_restored`]), to a terminal herd never bound the
    /// session to itself. A pane that only moved keeps its terminal and the agent herd
    /// started, with herd's flags, so its restored binding answers false (data.md section 5).
    pub fn restored_agent(&self, session_id: &str) -> Result<bool> {
        let bound: Vec<serde_json::Value> =
            schema::session_event_payloads(self.conn, session_id, "session.bound", 200)?
                .iter()
                .filter_map(|p| serde_json::from_str(p).ok())
                .collect();
        let restored = |v: &serde_json::Value| v.get("restored") == Some(&true.into());
        let Some(newest) = bound.first().filter(|v| restored(v)) else {
            return Ok(false);
        };
        let own = bound.iter().find(|v| !restored(v));
        Ok(own.is_none_or(|v| v.get("terminal") != newest.get("terminal")))
    }

    /// Whether herd held this agent of the session once already: a `session.taken_over` by
    /// herdd names `terminal` (profile.md section 5, "Sandbox"). herd holds each agent herdr
    /// restored once, so a hand back sticks.
    pub fn held_agent(&self, session_id: &str, terminal: &str) -> Result<bool> {
        Ok(
            schema::session_event_payloads(self.conn, session_id, "session.taken_over", 200)?
                .iter()
                .filter_map(|p| serde_json::from_str::<serde_json::Value>(p).ok())
                .any(|v| v["by"]["kind"] == "herdd" && v["terminal"] == terminal),
        )
    }

    /// Whether herd itself holds the session until `session.restart` starts it again with
    /// its flags (profile.md section 5, "Sandbox"): its guard is `held` by herdd, and its
    /// binding is not one herd made for an agent it started. herd types nothing into it, no
    /// lane's switch reaches it, and only `session.restart` passes the hold.
    pub fn held_for_restart(&self, session_id: &str) -> Result<bool> {
        let herds = self.guard(session_id)?.is_some_and(|g| {
            g.mode == herd_protocol::GuardMode::Held && g.by.kind == herd_protocol::ActorKind::Herdd
        });
        Ok(herds && !self.bound_by_herd(session_id)?)
    }

    /// When the session's turns finished from `since` on, oldest first: the opening times of
    /// its `session.turn_done` incidents (`[breakers].no_progress`).
    pub fn turns_done_since(&self, session_id: &str, since: Ms) -> Result<Vec<Ms>> {
        schema::turns_done_since(self.conn, session_id, since)
    }

    /// When the session's newest event of `kind` was appended, such as its last
    /// `session.handed_back`.
    pub fn session_event_at(&self, session_id: &str, kind: EventKind) -> Result<Option<Ms>> {
        schema::session_last_event_at(self.conn, session_id, kind.as_str())
    }

    /// Whether anyone but herd took the session over at or after `since`: a
    /// `session.taken_over` whose `by` isn't herdd. herd's own hold of a restored agent is no
    /// take over by the owner.
    pub fn taken_over_since(&self, session_id: &str, since: Ms) -> Result<bool> {
        Ok(
            schema::session_events_since(self.conn, session_id, "session.taken_over", since)?
                .iter()
                .filter_map(|(_, p)| serde_json::from_str::<serde_json::Value>(p).ok())
                .any(|v| v["by"]["kind"] != "herdd"),
        )
    }

    /// The sandbox the session's newest start ran in, from its `sandbox` step (profile.md
    /// section 5, "Sandbox"): the lane and the light, and when that start began. `None` when
    /// that start ran without one, or herd has no start of the session that ended. A start
    /// that runs now hasn't ended, so the start before it answers.
    pub fn start_sandbox(&self, session_id: &str) -> Result<Option<StartSandbox>> {
        const STARTS: [CommandKind; 5] = [
            CommandKind::SessionStart,
            CommandKind::DispatchNext,
            CommandKind::PrSessionStart,
            CommandKind::ReviewStart,
            CommandKind::SessionRestart,
        ];
        let mut starts = Vec::new();
        for kind in STARTS {
            starts.extend(
                self.commands(
                    &CommandFilter::of_session(session_id, kind)
                        .statuses(&[CommandStatus::Done, CommandStatus::Unknown]),
                )?,
            );
        }
        let Some(newest) = starts
            .into_iter()
            .max_by_key(|c| (c.finished_at.unwrap_or(c.created_at), c.created_at))
        else {
            return Ok(None);
        };
        let began = newest.started_at.unwrap_or(newest.created_at);
        let steps = newest
            .result
            .map(|r| r.to_value()["steps"].clone())
            .unwrap_or_default();
        Ok(steps.as_array().into_iter().flatten().find_map(|step| {
            let sb = step.get("sandbox")?;
            Some(StartSandbox {
                lane: sb["lane"].as_str()?.to_string(),
                light: sb["light"].as_str()?.to_string(),
                began,
            })
        }))
    }

    /// The permission mode herd last started the session in: the `perm` of its newest
    /// `session.started`. A restore sets `sessions.perm` to NULL, since the agent herdr brought
    /// back has none of herd's flags; herd's own restart of it starts it in this mode again.
    pub fn start_perm(&self, session_id: &str) -> Result<Option<herd_protocol::PermMode>> {
        let newest = schema::session_event_payloads(self.conn, session_id, "session.started", 1)?;
        Ok(newest
            .first()
            .and_then(|p| serde_json::from_str::<serde_json::Value>(p).ok())
            .and_then(|v| v["perm"].as_str().map(str::to_string))
            .and_then(|p| herd_protocol::PermMode::parse(&p).ok()))
    }

    /// When the session last started a turn (its newest `session.status` event to `working`),
    /// for the board's "last spoke to" timeline.
    pub fn last_turn_at(&self, session_id: &str) -> Result<Option<Ms>> {
        schema::session_last_turn(self.conn, session_id)
    }

    /// The judge's newest answer about the session, its `session.judged` event, for the
    /// board's session panel.
    pub fn last_judged(&self, session_id: &str) -> Result<Option<Event>> {
        schema::session_last_event(
            self.conn,
            session_id,
            herd_protocol::EventKind::SessionJudged.as_str(),
        )
    }

    /// The board's six-hour strip of each session since `since` (board v2): its turns, the
    /// owner's replies and messages, and herd's nudges and wakes that were typed. Each read
    /// is a range of an index (`events_by_session` from the first event at or after `since`,
    /// `commands_by_session` from `since`), never the whole log. A command that ended `done`
    /// without reaching the agent (`typed: false` and no `hook`: a wake whose news was read,
    /// one merged into another) leaves no mark.
    pub fn session_marks(&self, sessions: &[String], since: Ms) -> Result<Vec<SessionMarks>> {
        let from = schema::event_seq_at(self.conn, since)?;
        let mut out = Vec::with_capacity(sessions.len());
        for id in sessions {
            let mut m = SessionMarks {
                session: id.clone(),
                working_at_start: schema::session_working_before(self.conn, id, from)?,
                turns: schema::session_turns_from(self.conn, id, from)?,
                ..SessionMarks::default()
            };
            for (kind, actor, status, at, result) in
                schema::session_typing_since(self.conn, id, since)?
            {
                let typed = result
                    .and_then(|r| serde_json::from_str::<serde_json::Value>(&r).ok())
                    .is_none_or(|r| {
                        r.get("typed") != Some(&serde_json::Value::Bool(false))
                            || crate::model::reached_agent(&r)
                    });
                if status != CommandStatus::Done.as_str() || !typed || at < since {
                    continue;
                }
                if kind == "pane.reply" || kind == "message.post" {
                    if actor == ActorKind::Owner.as_str() || actor == ActorKind::Local.as_str() {
                        m.owner.push(at);
                    }
                } else {
                    m.nudges.push(at);
                }
            }
            m.owner.sort_unstable();
            m.nudges.sort_unstable();
            out.push(m);
        }
        Ok(out)
    }

    /// The terminal of the pane herd created for this `starting` row ([`Tx::place_session`]),
    /// while that placement is the row's current one: the row is `starting`, has no terminal,
    /// and its pane and `bound_at` are the ones the placement wrote. None otherwise.
    ///
    /// [`Tx::place_session`]: crate::Tx::place_session
    pub fn placed_terminal(&self, session_id: &str) -> Result<Option<String>> {
        let Some(s) = schema::session_get(self.conn, session_id)? else {
            return Ok(None);
        };
        if s.state != SessionState::Starting || s.terminal_id.is_some() {
            return Ok(None);
        }
        let (Some(pane), Some(at)) = (s.pane_id.as_deref(), s.bound_at) else {
            return Ok(None);
        };
        for payload in schema::session_changes(self.conn, session_id)? {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&payload) else {
                continue;
            };
            let Some(terminal) = v.get("terminal").and_then(serde_json::Value::as_str) else {
                continue;
            };
            // The newest placement decides: an older one is never the current one.
            let current = v["set"]["pane_id"].as_str() == Some(pane)
                && v["set"]["bound_at"].as_i64() == Some(at);
            return Ok(current.then(|| terminal.to_string()));
        }
        Ok(None)
    }

    /// Whether a `session.start` command with this session as its subject is `approved` or
    /// `running`: while it is, only the executor binds or ends
    /// the row.
    ///
    /// A `session.restart` starts its row again in place, so it counts as well, and so does
    /// a `dispatch.next`, which runs as the start of its item's worker.
    pub fn start_in_flight(&self, session_id: &str) -> Result<bool> {
        for kind in [
            CommandKind::SessionStart,
            CommandKind::SessionRestart,
            CommandKind::DispatchNext,
        ] {
            if schema::commands_in_flight(self.conn, kind.as_str(), session_id)? > 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a `session.close` command with this session as its subject is `running`
    /// (past its intent): while it is, only the executor
    /// ends the row, so the observer does not count it absent. An `approved` close that is
    /// held does not count: it may wait for minutes, and absence must still be seen.
    ///
    /// A running `session.restart` closes its row's pane first, so it counts as well.
    pub fn close_running(&self, session_id: &str) -> Result<bool> {
        for kind in [CommandKind::SessionClose, CommandKind::SessionRestart] {
            if schema::commands_running(self.conn, kind.as_str(), session_id)? > 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The `session.close` precondition: a session may be closed
    /// when it is `live`, or `starting` with a pane and `force`. Otherwise `precondition`
    /// with reason `state`; an unknown session is `not_found`.
    pub fn closable(&self, session_id: &str, force: bool) -> Result<Session> {
        let s = self.need_session(session_id)?;
        let ok = match s.state {
            SessionState::Live => true,
            SessionState::Starting => force && s.pane_id.is_some(),
            SessionState::Exited | SessionState::Lost => false,
        };
        if ok {
            return Ok(s);
        }
        let why = match s.state {
            SessionState::Starting if !force => "is starting; closing it needs force",
            SessionState::Starting => "is starting and has no pane yet",
            _ => "cannot be closed",
        };
        Err(Error::precondition(
            "state",
            format!("session {session_id} is {} and {why}", s.state),
        ))
    }

    /// Whether a session is safe to close: a `live` worker or reviewer that rests and whose
    /// item is `done` or `closed`. The board's **Safe to close** section and herd's own
    /// `close.done` both use this one rule.
    pub fn safe_to_close(&self, s: &Session) -> Result<bool> {
        let worker_like = matches!(s.role.as_deref(), Some("worker" | "reviewer"));
        if s.state != SessionState::Live || !worker_like || !s.status.is_resting() {
            return Ok(false);
        }
        Ok(match &s.item_id {
            Some(i) => self
                .item(i)?
                .is_some_and(|i| matches!(i.state, ItemState::Done | ItemState::Closed)),
            None => false,
        })
    }

    // --------------------------------------------------------------- commands

    pub fn command(&self, id: &str) -> Result<Option<Command>> {
        schema::command_get(self.conn, id)
    }

    pub(crate) fn need_command(&self, id: &str) -> Result<Command> {
        self.command(id)?
            .ok_or_else(|| Error::not_found("command", id))
    }

    /// Commands, oldest first. A filter with a session reads through `commands_by_session`,
    /// one with an item through `commands_by_item`, one with a single status through
    /// `commands_by_status`; the rest of the filter applies to those rows.
    pub fn commands(&self, filter: &CommandFilter) -> Result<Vec<Command>> {
        let kind = filter.kind.map(|k| k.as_str());
        let mut rows = match (&filter.session, &filter.item, filter.statuses.as_slice()) {
            (Some(s), _, _) => schema::commands_of_session(self.conn, s, kind)?,
            (None, None, [one]) => schema::commands_with_status(self.conn, *one)?,
            _ => schema::command_list(self.conn, filter.item.as_deref())?,
        };
        if let Some(item) = &filter.item {
            rows.retain(|c| c.item_id.as_deref() == Some(item.as_str()));
        }
        if let Some(k) = kind {
            rows.retain(|c| c.kind == k);
        }
        if !filter.statuses.is_empty() {
            rows.retain(|c| filter.statuses.contains(&c.status));
        }
        Ok(rows)
    }

    /// The commands an actor kind filed at or after `since`, oldest first.
    pub fn commands_by_actor(&self, actor: ActorKind, since: Ms) -> Result<Vec<Command>> {
        schema::commands_by_actor(self.conn, actor.as_str(), since)
    }

    // ---------------------------------------------------- facts and incidents

    /// What herd grades lanes from: the events of every `done` or `closed` item that
    /// count for a run (profile.md section 3, "`[grades]`"), oldest first.
    pub fn graded_events(&self) -> Result<Vec<Event>> {
        schema::graded_events(self.conn)
    }

    /// The newest commands whose stored trace has a `shadow` layer, newest first.
    pub fn commands_in_shadow(&self, limit: usize) -> Result<Vec<Command>> {
        schema::commands_in_shadow(self.conn, limit as i64)
    }

    /// Whether the owner ended the command `id` about `item` (dismissed it, say).
    pub fn ended_by_owner(&self, item: &str, id: &str) -> Result<bool> {
        schema::ended_by_owner(self.conn, item, id)
    }

    pub fn fact(&self, source: FactSource, subject: &str) -> Result<Option<Fact>> {
        schema::fact_get(self.conn, source.as_str(), subject)
    }

    /// Every fact of one source (the board's PRs screen reads the forge's).
    pub fn facts(&self, source: FactSource) -> Result<Vec<Fact>> {
        schema::fact_list(self.conn, source.as_str())
    }

    pub fn incident(&self, id: i64) -> Result<Option<Incident>> {
        schema::incident_get(self.conn, id)
    }

    pub fn open_incidents(&self) -> Result<Vec<Incident>> {
        schema::incidents_open(self.conn)
    }

    /// The open `session.blocked` incident of a session, whatever its source (the
    /// check T1 and the observer use it). Of several, the oldest.
    pub fn open_blocked(&self, session_id: &str) -> Result<Option<Incident>> {
        Ok(schema::incidents_open_of_session(
            self.conn,
            IncidentKind::SessionBlocked.as_str(),
            session_id,
        )?
        .into_iter()
        .next())
    }

    /// Every open `session.blocked` incident of a session, oldest first, whatever its source.
    /// The gate passes an open one only when every one is a `herd ask` question.
    pub fn open_blocked_all(&self, session_id: &str) -> Result<Vec<Incident>> {
        schema::incidents_open_of_session(
            self.conn,
            IncidentKind::SessionBlocked.as_str(),
            session_id,
        )
    }

    /// The oldest event that is news for the session (data.md section 6, "Who has news") and
    /// lies past its saved cursor; None when it has read everything. A cursor of an earlier
    /// epoch reads from the oldest event kept.
    pub fn first_news(&self, session_id: &str) -> Result<Option<Event>> {
        let since = match self.consumer(session_id)? {
            Some(c) if c.epoch == self.ident.epoch => {
                let cursor = Cursor::new(&self.ident.epoch, c.seq);
                match self.check_cursor(&cursor) {
                    Ok(_) => Since::Cursor(cursor),
                    Err(Error::Gap(_)) => Since::Zero,
                    Err(e) => return Err(e),
                }
            }
            _ => Since::Zero,
        };
        let page = self.events(&EventQuery {
            since,
            limit: 1,
            filter: EventFilter {
                inbox: Some(Reader::Session(session_id.to_string())),
                ..EventFilter::default()
            },
        })?;
        Ok(page.events.into_iter().next())
    }

    /// Every incident, open or closed, of an item or a session.
    pub fn incidents_of(&self, item: Option<&str>, session: Option<&str>) -> Result<Vec<Incident>> {
        schema::incidents_of(self.conn, item, session)
    }

    // ----------------------------------------------------------------- policy

    /// Grants that are not revoked and not expired at `now`.
    pub fn live_grants(&self, now: Ms) -> Result<Vec<Grant>> {
        schema::grants_live(self.conn, now)
    }

    pub fn grant(&self, id: &str) -> Result<Option<Grant>> {
        schema::grant_get(self.conn, id)
    }

    pub fn policy(&self, key: &str) -> Result<Option<PolicyValue>> {
        schema::policy_get(self.conn, key)
    }

    pub fn policies(&self) -> Result<Vec<PolicyValue>> {
        schema::policy_list(self.conn)
    }

    /// The lanes' later starts, by lane (profile.md section 3, "Lanes"). A row that doesn't
    /// read as one is left out.
    pub fn lane_starts(&self) -> Result<Vec<LaneStart>> {
        Ok(schema::policy_list(self.conn)?
            .iter()
            .filter_map(LaneStart::from_row)
            .collect())
    }

    /// The guard of a session (wire.md section 8, "Take over and hand back"): `None` while it
    /// is free. A row that does not read as a guard is an error, which callers count as held.
    pub fn guard(&self, session: &str) -> Result<Option<Guard>> {
        match schema::policy_get(self.conn, &Guard::key(session))? {
            None => Ok(None),
            Some(row) => {
                let g = Guard::from_row(session, &row)?;
                Ok((g.mode != herd_protocol::GuardMode::Free).then_some(g))
            }
        }
    }

    /// The acts on a session that herd parked for a hold that began at `since`
    /// ([`parked_since`]), oldest first. Read through the session's index.
    pub fn parked(&self, session: &str, since: Ms) -> Result<Vec<Command>> {
        let mut rows: Vec<Command> = schema::commands_of_session(self.conn, session, None)?
            .into_iter()
            .filter(|c| parked_since(c, since))
            .collect();
        rows.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        Ok(rows)
    }

    /// The holds of an item, oldest first (profile.md section 3, "Lanes"). The item is
    /// forced Lit while it has one: no lane grant applies to it until the owner has cleared
    /// them all.
    pub fn lit_holds(&self, item_id: &str) -> Result<Vec<LitHold>> {
        schema::lit_holds(self.conn, item_id)
    }

    /// Every hold of every item, by item and then oldest first.
    pub fn lit_holds_all(&self) -> Result<Vec<LitHold>> {
        schema::lit_holds_all(self.conn)
    }

    /// The event with this seq, when it is still kept (a policy row's `cause_seq`).
    pub fn event_at(&self, seq: i64) -> Result<Option<Event>> {
        Ok(schema::events_after(self.conn, seq - 1, 1)?
            .into_iter()
            .next()
            .filter(|e| e.seq == seq))
    }

    /// True unless the pause row says `0`. A missing row counts as paused.
    pub fn paused(&self) -> Result<bool> {
        Ok(schema::policy_get(self.conn, schema::POLICY_PAUSE)?
            .map(|p| p.value != "0")
            .unwrap_or(true))
    }

    /// The newest window of a counter and its count (a rule's last period, C5).
    pub fn counter_latest(&self, name: &str) -> Result<Option<(Ms, i64)>> {
        schema::counter_latest(self.conn, name)
    }

    pub fn counter(&self, name: &str, window_start: Ms) -> Result<i64> {
        schema::counter_get(self.conn, name, window_start)
    }

    /// A counter's windows from `since` on, oldest first, with their counts: what herd's
    /// supervisor posted in the last hour.
    pub fn counter_windows(&self, name: &str, since: Ms) -> Result<Vec<(Ms, i64)>> {
        schema::counter_windows(self.conn, name, since)
    }

    /// A counter over all its windows: what herd's own calls cost in all (the cost ledger).
    pub fn counter_sum(&self, name: &str) -> Result<i64> {
        schema::counter_sum(self.conn, name)
    }

    // ----------------------------------------------------------------- ledger

    /// Every row of the cost ledger (data.md section 3, "The cost ledger").
    pub fn ledger(&self) -> Result<Vec<LedgerRow>> {
        schema::ledger_all(self.conn)
    }

    /// How the last read of each session's transcript went.
    pub fn ledger_reads(&self) -> Result<Vec<LedgerRead>> {
        schema::ledger_reads(self.conn)
    }

    /// What a lane with a budget spent on the day herdd last counted; the row
    /// [`TOTAL_SPEND`](crate::model::TOTAL_SPEND) is everything herd counted that day.
    pub fn lane_spend(&self, lane: &str) -> Result<Option<LaneSpend>> {
        schema::lane_spend(self.conn, lane)
    }

    // ------------------------------------------------------------------ whole

    pub fn counts(&self) -> Result<Counts> {
        schema::counts(self.conn)
    }

    /// How many events name `cause` (a command id or an event id).
    pub fn events_caused_by(&self, cause: &str) -> Result<i64> {
        schema::events_caused_by(self.conn, cause)
    }

    /// The engine's page-level check plus the rules every committed state
    /// keeps. Empty means sound.
    pub fn problems(&self) -> Result<Vec<String>> {
        let mut out = self.conn.integrity_problems()?;
        if out.is_empty() {
            out.extend(schema::snapshot_problems(self.conn)?);
        }
        Ok(out)
    }
}

/// The reader of an inbox, resolved from the rows of one snapshot, and the rule of data.md
/// section 6 "Who has news" (wire.md section 6, `inbox: true`).
enum Inbox {
    Owner,
    Session {
        id: String,
        /// The plans whose planner the reader is.
        plans: HashSet<String>,
        /// The reader's item, when the reader is a `live` worker.
        live_worker_item: Option<String>,
        /// Plan of a session or an item, looked up once per read.
        plan_of: HashMap<(bool, String), Option<String>>,
    },
}

impl Inbox {
    fn resolve(view: &View<'_>, reader: &Reader) -> Result<Inbox> {
        Ok(match reader {
            Reader::Owner => Inbox::Owner,
            Reader::Session(id) => {
                let plans = view
                    .plans_of_planner(id)?
                    .into_iter()
                    .map(|p| p.id)
                    .collect();
                let live_worker_item = view.session(id)?.and_then(|s| {
                    (s.state == SessionState::Live
                        && s.role.as_deref() == Some(Role::Worker.as_str()))
                    .then_some(s.item_id)
                    .flatten()
                });
                Inbox::Session {
                    id: id.clone(),
                    plans,
                    live_worker_item,
                    plan_of: HashMap::new(),
                }
            }
        })
    }

    fn has_news(&mut self, view: &View<'_>, e: &Event) -> Result<bool> {
        let payload = || e.payload.to_value();
        let text = |v: &serde_json::Value, key: &str| {
            v.get(key).and_then(|x| x.as_str()).map(str::to_string)
        };
        match self {
            Inbox::Owner => Ok(match e.kind.as_str() {
                "notice.raised" => true,
                "cmd.finished" => {
                    text(&payload(), "status").as_deref() == Some(CommandStatus::Unknown.as_str())
                }
                _ => false,
            }),
            Inbox::Session {
                id,
                plans,
                live_worker_item,
                plan_of,
            } => {
                // Never news for the session that caused it.
                if e.actor_kind == ActorKind::Session.as_str() && e.actor_id == *id {
                    return Ok(false);
                }
                let about_me = e.session_id.as_deref() == Some(id.as_str());
                // A signal about a session, or the cmd.* of a command typed into it, is
                // never news for that session.
                if about_me && (e.kind.starts_with("signal.") || e.kind.starts_with("cmd.")) {
                    return Ok(false);
                }
                let mut plan_of_event = |view: &View<'_>| -> Result<Option<String>> {
                    if e.plan_id.is_some() {
                        return Ok(e.plan_id.clone());
                    }
                    // Older events may lack the plan: take it from the rows.
                    let key = match (&e.item_id, &e.session_id) {
                        (Some(item), _) => (true, item.clone()),
                        (None, Some(session)) => (false, session.clone()),
                        (None, None) => return Ok(None),
                    };
                    if let Some(found) = plan_of.get(&key) {
                        return Ok(found.clone());
                    }
                    let found = if key.0 {
                        view.item(&key.1)?.map(|i| i.plan_id)
                    } else {
                        view.session(&key.1)?.and_then(|s| s.plan_id)
                    };
                    plan_of.insert(key, found.clone());
                    Ok(found)
                };
                let my_plan = |p: Option<String>| p.is_some_and(|p| plans.contains(&p));
                Ok(match e.kind.as_str() {
                    "item.milestone" | "item.report" => my_plan(plan_of_event(view)?),
                    "item.verdict" => {
                        let fix_for_my_item = live_worker_item.is_some()
                            && e.item_id == *live_worker_item
                            && text(&payload(), "verdict").as_deref()
                                == Some(Verdict::Fix.as_str());
                        fix_for_my_item || my_plan(plan_of_event(view)?)
                    }
                    "item.state" => {
                        let to = text(&payload(), "to");
                        matches!(to.as_deref(), Some("done") | Some("closed"))
                            && my_plan(plan_of_event(view)?)
                    }
                    "signal.session.gone" => my_plan(plan_of_event(view)?),
                    "message.posted" | "spool.rejected" => about_me,
                    "cmd.finished" => {
                        let v = payload();
                        text(&v, "by").as_deref() == Some(id.as_str())
                            && text(&v, "kind")
                                .and_then(|k| CommandKind::parse(&k).ok())
                                .is_some_and(|k| k.class() == CommandClass::Act)
                    }
                    _ => false,
                })
            }
        }
    }
}
