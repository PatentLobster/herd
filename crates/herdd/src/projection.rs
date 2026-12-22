//! The board projection: a function over a store view. Plans
//! are on it since the board; `safe_to_close` and `orphans` since the
//! forge: a live worker or reviewer whose item is `done` or `closed` and that rests is safe to
//! close, and an item whose PR the forge reads as open with no live worker or reviewer is an
//! orphan. `stale` stays empty.

use std::collections::{HashSet, VecDeque};

use herd_protocol::types::{BoardPlan, BoardResult, BoardRow, BoardSections};
use herd_protocol::{
    format_ms, CommandStatus, Cursor, IncidentKind, ItemState, SessionState, SessionStatus,
};
use herd_store::model::{
    CommandFilter, EventFilter, EventQuery, ItemFilter, Reader, SessionFilter,
};
use herd_store::View;
use serde_json::json;

use crate::HerdrView;

/// The most rows of `needs_you` that come from the owner's news (unknown outcomes, restored
/// sessions, unmapped permission modes).
const BOARD_NEWS: usize = 200;
/// The most rows of `notices` (the newest).
const BOARD_NOTICES: usize = 50;
/// The most owner events one `board.get` reads (and counts in `unseen`).
const BOARD_NEWS_SCAN: u64 = 5_000;

/// `board.get`: `needs_you` (what the owner must act on: blocked, suggestions, and after the
/// owner's `inbox` cursor unknown commands, restored sessions and unmapped permission modes),
/// `notices` (the other notices after that cursor, newest first, to read), `finished` (open
/// `session.turn_done`), `working`, `idle`.
pub fn board(
    view: &View<'_>,
    owner_cursor: Option<i64>,
    herdr: &HerdrView,
    web_session: bool,
    forge: (String, Option<String>),
) -> herd_store::Result<BoardResult> {
    let head = view.head()?;
    let epoch = view.identity().epoch.clone();
    let mut sections = BoardSections::default();
    let mut placed: HashSet<String> = HashSet::new();
    let live = view.sessions(&SessionFilter {
        states: vec![SessionState::Live],
        ..SessionFilter::default()
    })?;
    let open = view.open_incidents()?;
    let session_value = |s: &herd_store::model::Session| json!({"id": s.id, "name": s.name, "role": s.role, "status": s.status.as_str(), "item": s.item_id});
    for i in &open {
        if i.kind != IncidentKind::SessionBlocked.as_str() {
            continue;
        }
        if let Some(sid) = &i.session_id {
            if let Some(s) = live.iter().find(|s| &s.id == sid) {
                placed.insert(s.id.clone());
                sections.needs_you.push(BoardRow {
                    key: format!("session:{}", s.id),
                    why: Some("blocked".into()),
                    text: s.blocked_text.clone(),
                    session: Some(session_value(s)),
                    item: s.item_id.as_ref().map(|i| json!({"id": i})),
                    commands: Vec::new(),
                    since: None,
                    supervisor: None,
                    card: None,
                    promote: None,
                    notice: None,
                });
            }
        }
    }
    for c in view.commands(&CommandFilter {
        statuses: vec![CommandStatus::Suggested],
        ..CommandFilter::default()
    })? {
        sections.needs_you.push(BoardRow {
            key: format!("command:{}", c.id),
            why: Some("suggestion".into()),
            text: c.reason.clone(),
            session: c.session_id.as_ref().map(|s| json!({"id": s})),
            item: c.item_id.as_ref().map(|i| json!({"id": i})),
            commands: vec![json!({"id": c.id, "kind": c.kind, "level": c.level})],
            since: None,
            supervisor: None,
            card: None,
            promote: None,
            notice: None,
        });
    }
    // The owner's news through the store's one inbox rule (data.md section 6: `notice.raised`
    // and `cmd.finished` with status `unknown`), so the board and `events.read inbox` agree.
    // What needs a look is a `needs_you` row (at most BOARD_NEWS such rows): a command that
    // ended unknown, a session herdd found restored without herd's flags (`unconfirmed`) and a
    // session whose permission mode the manifest does not map (`perm_unknown`). Any other
    // notice is there to read, not to act on: it goes to `notices`, newest
    // first, at most BOARD_NOTICES, and `unseen` counts those notices up to BOARD_NEWS_SCAN
    // events.
    let since = Cursor::new(epoch, owner_cursor.unwrap_or(0));
    let mut unseen = 0u64;
    let mut scanned = 0u64;
    let mut notices: VecDeque<BoardRow> = VecDeque::new();
    let mut q = EventQuery::after(since)
        .limit(EventQuery::MAX_LIMIT)
        .filter(EventFilter {
            inbox: Some(Reader::Owner),
            ..EventFilter::default()
        });
    loop {
        let page = view.events(&q)?;
        for e in &page.events {
            let p = e.payload.to_value();
            let notice = (e.kind == "notice.raised")
                .then(|| p.get("kind").and_then(|k| k.as_str()).unwrap_or(""));
            // "profile files wait for acknowledgement" only announces an `ack` command,
            // and the open ack itself is already a row of needs_you. Shown as well, the
            // notices piled up (one per filed ack) and outlived the approve (seen 28 Nov).
            // A notice of kind `unknown` tells of a command whose `cmd.finished` with
            // status `unknown` is already a row of needs_you; shown as well, one event
            // showed twice. The board leaves both out; they stay in the inbox for
            // `events.read`.
            if let Some("ack" | "unknown") = notice {
                continue;
            }
            scanned += 1;
            let session = e.session_id.as_ref().map(|s| json!({"id": s}));
            let item = e.item_id.as_ref().map(|i| json!({"id": i}));
            let text = p.get("text").and_then(|t| t.as_str()).map(str::to_string);
            let why = match notice {
                None => "unknown",
                Some("restored") => "unconfirmed",
                Some("perm_unknown") => "perm_unknown",
                // A model call failed where herdr showed a finished turn.
                Some("turn_failed") => "turn_failed",
                // A breaker tripped: herd handed the item back to the owner.
                Some("breaker") => "breaker",
                Some(_) => {
                    unseen += 1;
                    if notices.len() == BOARD_NOTICES {
                        notices.pop_front();
                    }
                    // A card of herd's supervisor carries its decision and, for `act`, the
                    // command it suggests.
                    let supervisor = (notice == Some("supervisor"))
                        .then(|| p.get("decision").and_then(|d| d.as_str()))
                        .flatten()
                        .map(|d| match p.get("command").and_then(|c| c.as_str()) {
                            Some(c) => json!({"decision": d, "command": c}),
                            None => json!({"decision": d}),
                        });
                    // herd's card that a lane meets the bar names the light it earned, which
                    // the board's button sets on the owner's click.
                    let promote = (notice == Some("grades"))
                        .then(|| (p.get("lane"), p.get("light")))
                        .and_then(|(l, to)| {
                            Some(json!({"lane": l?.as_str()?, "light": to?.as_str()?}))
                        });
                    // A notice the board offers a button for: start the reviewer herd did not
                    // start past [reviews] rounds, or open the thin issue an item came from.
                    let offer = match notice {
                        Some("review") if p.get("capped") == Some(&json!(true)) => p
                            .get("sha")
                            .and_then(|x| x.as_str())
                            .map(|sha| json!({"kind": "review", "sha": sha})),
                        Some("intake") if p.get("thin") == Some(&json!(true)) => p
                            .get("url")
                            .and_then(|x| x.as_str())
                            .map(|url| json!({"kind": "intake", "url": url})),
                        _ => None,
                    };
                    notices.push_back(BoardRow {
                        key: format!("event:{}", e.id()),
                        why: Some("notice".into()),
                        text,
                        session,
                        item,
                        commands: Vec::new(),
                        since: Some(format_ms(e.ts)),
                        supervisor,
                        card: None,
                        promote,
                        notice: offer,
                    });
                    continue;
                }
            };
            if sections.needs_you.len() >= BOARD_NEWS {
                continue;
            }
            let text = if notice.is_none() {
                Some(format!(
                    "command {} ended unknown",
                    p.get("command").and_then(|c| c.as_str()).unwrap_or("")
                ))
            } else {
                text
            };
            sections.needs_you.push(BoardRow {
                key: format!("event:{}", e.id()),
                why: Some(why.into()),
                text,
                session,
                item,
                commands: Vec::new(),
                since: None,
                supervisor: None,
                card: None,
                promote: None,
                notice: None,
            });
        }
        if !page.more || scanned >= BOARD_NEWS_SCAN {
            break;
        }
        q = EventQuery::after(page.next)
            .limit(EventQuery::MAX_LIMIT)
            .filter(q.filter.clone());
    }
    sections.notices = notices.into_iter().rev().collect();
    let turn_done: HashSet<&str> = open
        .iter()
        .filter(|i| i.kind == IncidentKind::SessionTurnDone.as_str())
        .filter_map(|i| i.session_id.as_deref())
        .collect();
    for s in &live {
        if placed.contains(&s.id) {
            continue;
        }
        let row = BoardRow {
            key: format!("session:{}", s.id),
            why: None,
            text: None,
            session: Some(session_value(s)),
            item: s.item_id.as_ref().map(|i| json!({"id": i})),
            commands: Vec::new(),
            since: None,
            supervisor: None,
            card: None,
            promote: None,
            notice: None,
        };
        if view.safe_to_close(s)? {
            sections.safe_to_close.push(row);
        } else if turn_done.contains(s.id.as_str()) {
            sections.finished.push(row);
        } else if s.status == SessionStatus::Working {
            sections.working.push(row);
        } else {
            sections.idle.push(row);
        }
    }
    Ok(BoardResult {
        schema: herd_protocol::types::BRIDGE_SCHEMA,
        cursor: head.to_string(),
        profile: view.identity().profile.clone(),
        paused: view.paused()?,
        away_until: None,
        herdr: crate::dispatch::herdr_text(*herdr).to_string(),
        forge: forge.0,
        forge_why: forge.1,
        web_session,
        sections,
        orphans: orphans(view)?,
        plans: plans(view)?,
        unseen,
        supervisor: None,
        backpressure: None,
        costs: None,
    })
}

/// Items whose PR the forge reads as open and that no live (or starting) worker or reviewer
/// works on (wire.md section 7, `orphans`).
fn orphans(view: &View<'_>) -> herd_store::Result<Vec<serde_json::Value>> {
    let mut out = Vec::new();
    for i in view.items(&ItemFilter {
        plan: None,
        states: vec![
            ItemState::Todo,
            ItemState::Running,
            ItemState::Draft,
            ItemState::Blocked,
            ItemState::Ready,
        ],
    })? {
        let Some((pr, snap, _)) = crate::forge::pr_fact(view, &i)? else {
            continue;
        };
        if snap["state"] != "open" {
            continue;
        }
        let worked = view
            .sessions(&SessionFilter {
                item: Some(i.id.clone()),
                states: vec![SessionState::Starting, SessionState::Live],
                ..SessionFilter::default()
            })?
            .iter()
            .any(|s| matches!(s.role.as_deref(), Some("worker" | "reviewer")));
        if !worked {
            out.push(json!({"item": i.id, "pr": pr.short(), "why": "open PR, no live session"}));
        }
    }
    Ok(out)
}

/// Every plan with its items counted per state (every state present) and its startable
/// items (wire.md section 7).
fn plans(view: &View<'_>) -> herd_store::Result<Vec<BoardPlan>> {
    let mut out = Vec::new();
    for p in view.plans()? {
        let mut counts: std::collections::BTreeMap<String, u64> = ItemState::ALL
            .iter()
            .map(|s| (s.as_str().to_string(), 0))
            .collect();
        for i in view.items(&ItemFilter {
            plan: Some(p.id.clone()),
            states: Vec::new(),
        })? {
            *counts.entry(i.state.as_str().to_string()).or_default() += 1;
        }
        out.push(BoardPlan {
            startable: view.startable(&p.id)?,
            id: p.id,
            title: p.title,
            state: p.state.as_str().to_string(),
            planner: p.planner_session_id,
            counts,
        });
    }
    Ok(out)
}
