//! Decision cards (wire.md section 7, "Decision cards"): what the board's Inbox row asks the
//! owner to decide and the answers it takes.
//!
//! - An act command waiting at `click` (approve, deny).
//! - A question a session asked with `herd ask` (reply, later).
//!
//! A card is only a view of the row: its answers run through the board's own calls.

use herd_protocol::types::{BoardResult, Card};
use herd_protocol::{format_ms, CommandClass, CommandStatus, IncidentKind, Ms, SessionState};
use herd_store::model::{Command, CommandFilter, IncidentSource, Session, SessionFilter};
use herd_store::View;

/// The decision cards open now: each act command waiting for the owner's click, then each
/// question a live session asked with `herd ask`.
fn cards(v: &View<'_>, now: Ms) -> herd_store::Result<Vec<Card>> {
    let live = v.sessions(&SessionFilter {
        states: vec![SessionState::Live],
        ..SessionFilter::default()
    })?;
    let mut out = Vec::new();
    for c in v.commands(&CommandFilter {
        statuses: vec![CommandStatus::Suggested],
        ..CommandFilter::default()
    })? {
        // A command names its session by id; the card names it as the board does.
        // A session.start names a session that is not there yet: its role and plan say who.
        let who = match &c.session_id {
            Some(sid) => Some(match v.session(sid)? {
                Some(s) => name_of(&s),
                None => to_start(&c).unwrap_or_else(|| sid.clone()),
            }),
            None => None,
        };
        out.extend(approval(&c, now, who));
    }
    for i in v.open_incidents()? {
        if i.kind != IncidentKind::SessionBlocked.as_str() || !i.source_is(IncidentSource::Ask) {
            continue;
        }
        let Some(s) = i
            .session_id
            .as_ref()
            .and_then(|id| live.iter().find(|s| &s.id == id))
        else {
            continue;
        };
        let item = i.item_id.clone().or_else(|| s.item_id.clone());
        let who = name_of(s);
        out.push(Card {
            key: format!("ask:{}", i.id),
            kind: "question".into(),
            title: match &item {
                Some(it) => format!("{who} asks you a question about {it}"),
                None => format!("{who} asks you a question"),
            },
            ask: s
                .blocked_text
                .clone()
                .unwrap_or_else(|| "a question".into()),
            options: vec!["reply".into(), "later".into()],
            link: "/#home".into(),
            expires_at: None,
            command: None,
            session: Some(s.id.clone()),
            item,
        });
    }
    Ok(out)
}

/// A session as a person reads it: its name, else its role in its plan ("the demo
/// planner"), else its id.
fn name_of(s: &Session) -> String {
    match (&s.name, &s.role, &s.plan_id) {
        (Some(n), _, _) => n.clone(),
        (None, Some(r), Some(p)) => format!("the {p} {r}"),
        _ => s.id.clone(),
    }
}

/// The session a `session.start` asks for, read from its params ("the demo planner").
fn to_start(c: &Command) -> Option<String> {
    let p = c.params.to_value();
    let role = p.get("role")?.as_str()?;
    Some(match p.get("plan").and_then(|v| v.as_str()) {
        Some(plan) => format!("the {plan} {role}"),
        None => format!("a new {role}"),
    })
}

/// An approval card: an act command at `click` that still waits. A loosening (an `ack`, a
/// grant, a lane switch) never is one: those are approved at the board only.
fn approval(c: &Command, now: Ms, who: Option<String>) -> Option<Card> {
    if c.status != CommandStatus::Suggested
        || c.class() != Some(CommandClass::Act)
        || c.level.as_deref() != Some("click")
        || c.expires_at.is_some_and(|at| at <= now)
    {
        return None;
    }
    let about = c.item_id.clone().or(who);
    Some(Card {
        key: format!("command:{}", c.id),
        kind: "approval".into(),
        title: match about {
            Some(a) => format!("Approve {} for {a}?", c.kind),
            None => format!("Approve {}?", c.kind),
        },
        ask: c
            .reason
            .clone()
            .unwrap_or_else(|| format!("{} waits for your click", c.kind)),
        options: vec!["approve".into(), "deny".into()],
        link: format!("/#cmd/{}", c.id),
        expires_at: c.expires_at.map(format_ms),
        command: Some(c.id.clone()),
        session: c.session_id.clone(),
        item: c.item_id.clone(),
    })
}

/// `board.get`: each `needs_you` row that asks for a decision gets its card.
pub(crate) fn decorate(v: &View<'_>, b: &mut BoardResult, now: Ms) -> herd_store::Result<()> {
    let mut open = cards(v, now)?;
    for row in &mut b.sections.needs_you {
        let found = if let Some(id) = row.key.strip_prefix("command:") {
            open.iter().position(|c| c.command.as_deref() == Some(id))
        } else if let Some(sid) = row.key.strip_prefix("session:") {
            open.iter()
                .position(|c| c.kind == "question" && c.session.as_deref() == Some(sid))
        } else {
            None
        };
        if let Some(i) = found {
            row.card = Some(open.swap_remove(i));
        }
    }
    Ok(())
}
