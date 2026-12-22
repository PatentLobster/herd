//! Everything that knows the schema: migration files, SQL text, and the
//! mapping between rows and the types of `model`.
//!
//! data.md revision 3 is a draft and columns other than the event and
//! command rows may still change. A changed column touches this file (and
//! the row struct in `model` if the column is new) and nothing else: the
//! rules in `tx.rs` and the reads in `view.rs` never name a column.
//!
//! The statement shapes S1 to S15 are kept word for word as data.md
//! section 8 writes them. `contract_check.rs` compares the two.

use crate::engine::{p, Conn, Row, Val};
use crate::error::{Error, Result};
use crate::model::*;

// ----------------------------------------------------------------- migrations

pub(crate) struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub sql: &'static str,
}

/// Numbered `.sql` files, tracked by `PRAGMA user_version` (data.md R6).
pub(crate) const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "0001_init",
        sql: include_str!("../migrations/0001_init.sql"),
    },
    Migration {
        version: 2,
        name: "0002_incident_source",
        sql: include_str!("../migrations/0002_incident_source.sql"),
    },
    Migration {
        version: 3,
        name: "0003_session_harness_version",
        sql: include_str!("../migrations/0003_session_harness_version.sql"),
    },
    Migration {
        version: 4,
        name: "0004_commands_by_session",
        sql: include_str!("../migrations/0004_commands_by_session.sql"),
    },
    Migration {
        version: 5,
        name: "0005_session_completion",
        sql: include_str!("../migrations/0005_session_completion.sql"),
    },
    Migration {
        version: 6,
        name: "0006_grant_lane",
        sql: include_str!("../migrations/0006_grant_lane.sql"),
    },
    Migration {
        version: 7,
        name: "0007_command_approved_by",
        sql: include_str!("../migrations/0007_command_approved_by.sql"),
    },
    Migration {
        version: 8,
        name: "0008_cost_ledger",
        sql: include_str!("../migrations/0008_cost_ledger.sql"),
    },
];

/// The schema version this build writes.
pub const SCHEMA_VERSION: i64 = 8;

/// Migrations whose change data.md does not hold yet, each with a label for
/// the change. The contract check
/// applies them to data.md's schema block before it compares; once data.md holds a change,
/// applying it again fails and the entry must go.
#[cfg(test)]
pub(crate) const AWAITING_CONTRACT: &[(&str, &str)] = &[
    ("0002_incident_source", "incident source"),
    ("0003_session_harness_version", "session harness version"),
    ("0005_session_completion", "session completion counter"),
    (
        "0006_grant_lane",
        "the lane and light of a grant, and the holds of a forced Lit",
    ),
    ("0007_command_approved_by", "who approved a command"),
    ("0008_cost_ledger", "the cost ledger"),
];

/// The SQL of every migration, in order. For the contract check.
#[cfg(test)]
pub(crate) fn migration_sql() -> Vec<(&'static str, &'static str)> {
    MIGRATIONS.iter().map(|m| (m.name, m.sql)).collect()
}

/// The statement shapes of data.md section 8 as this crate runs them. For
/// the contract check.
#[cfg(test)]
pub(crate) fn contract_statements() -> Vec<(&'static str, &'static str)> {
    vec![
        ("S1", S1_APPEND_EVENT),
        ("S2", S2_READ_EVENTS),
        ("S3", S3_STARTABLE),
        ("S4", S4_STORE_COMMAND),
        ("S5", S5_RECORD_INTENT),
        ("S6", S6_AFTER_RESTART),
        ("S7", S7_EXPIRE),
        ("S8", S8_PAUSE),
        ("S9", S9_STORE_SNAPSHOT),
        ("S10", S10_OPEN_INCIDENT),
        ("S11", S11_COUNT),
        ("S12", S12_LIVE_GRANTS),
        ("S13", S13_SAVE_CURSOR),
        ("S14", S14_BIND_SESSION),
        ("S15", S15_SET_POLICY),
    ]
}

// ------------------------------------------------- statement shapes (data.md)

const S1_APPEND_EVENT: &str = "
INSERT INTO events (seq, machine_id, epoch, ts, kind, actor_kind, actor_id, channel, cause,
                    plan_id, item_id, session_id, payload)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)";

const S2_READ_EVENTS: &str = "
SELECT seq, machine_id, epoch, ts, kind, actor_kind, actor_id, channel, cause,
       plan_id, item_id, session_id, payload
FROM events
WHERE seq > ?1
ORDER BY seq
LIMIT ?2";

const S3_STARTABLE: &str = "
SELECT i.id
FROM items i
WHERE i.plan_id = ?1
  AND i.state = 'todo'
  AND NOT EXISTS (
    SELECT 1
    FROM item_deps d
    JOIN items p ON p.id = d.depends_on
    WHERE d.item_id = i.id AND p.state <> 'done')
  AND NOT EXISTS (
    SELECT 1
    FROM sessions s
    WHERE s.item_id = i.id AND s.role = 'worker' AND s.state IN ('starting', 'live'))
ORDER BY i.key";

const S4_STORE_COMMAND: &str = "
INSERT INTO commands (id, kind, params, actor_kind, actor_id, channel, cause,
                      plan_id, item_id, session_id, created_at, expires_at,
                      level, trace, status, reason, rendered)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
ON CONFLICT (id) DO NOTHING
RETURNING id";

const S5_RECORD_INTENT: &str = "
UPDATE commands
SET status = 'running', started_at = ?2
WHERE id = ?1 AND status = 'approved' AND expires_at > ?2
  AND (SELECT value FROM policy_state WHERE key = 'pause') = '0'
RETURNING id";

const S6_AFTER_RESTART: &str = "
UPDATE commands
SET status = 'unknown', finished_at = ?1, reason = 'herdd stopped while this command was running'
WHERE status = 'running'
RETURNING id";

const S7_EXPIRE: &str = "
UPDATE commands
SET status = 'expired', finished_at = ?1
WHERE status IN ('suggested', 'approved') AND expires_at <= ?1
RETURNING id";

const S8_PAUSE: &str = "
UPDATE commands
SET status = 'suggested', reason = 'paused', approved_by = NULL
WHERE status = 'approved'
RETURNING id";

const S9_STORE_SNAPSHOT: &str = "
INSERT INTO facts (source, subject, head, snapshot, fetched_at)
VALUES (?1, ?2, ?3, ?4, ?5)
ON CONFLICT (source, subject) DO UPDATE
SET head = excluded.head, snapshot = excluded.snapshot, fetched_at = excluded.fetched_at";

const S10_OPEN_INCIDENT: &str = "
INSERT INTO incidents (kind, subject, head, item_id, session_id, opened_at, opened_seq)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
ON CONFLICT (kind, subject, head) DO NOTHING
RETURNING id";

const S11_COUNT: &str = "
INSERT INTO counters (name, window_start, n)
VALUES (?1, ?2, ?3)
ON CONFLICT (name, window_start) DO UPDATE SET n = n + excluded.n
RETURNING n";

const S12_LIVE_GRANTS: &str = "
SELECT id, origin, plan_id, repo, kinds, level, expires_at
FROM grants
WHERE revoked_at IS NULL AND expires_at > ?1";

const S13_SAVE_CURSOR: &str = "
INSERT INTO consumers (name, epoch, seq, updated_at)
VALUES (?1, ?2, ?3, ?4)
ON CONFLICT (name) DO UPDATE
SET epoch = excluded.epoch, seq = excluded.seq, updated_at = excluded.updated_at";

const S14_BIND_SESSION: &str = "
UPDATE sessions
SET terminal_id = ?2, pane_id = ?3, bound_at = ?4, state = 'live'
WHERE id = ?1
RETURNING id";

const S15_SET_POLICY: &str = "
INSERT INTO policy_state (key, value, set_at, cause_seq)
VALUES (?1, ?2, ?3, ?4)
ON CONFLICT (key) DO UPDATE
SET value = excluded.value, set_at = excluded.set_at, cause_seq = excluded.cause_seq";

// ----------------------------------------------------------------------- meta

pub(crate) const META_MACHINE_ID: &str = "machine_id";
pub(crate) const META_DB_EPOCH: &str = "db_epoch";
pub(crate) const META_PROFILE: &str = "profile";
pub(crate) const META_CREATED_AT: &str = "created_at";
/// The plan that holds items that belong to no plan.
pub const ADHOC_PLAN: &str = "adhoc";
pub(crate) const POLICY_PAUSE: &str = "pause";

pub(crate) fn meta_get(c: &Conn, key: &str) -> Result<Option<String>> {
    match c.query_one("SELECT value FROM meta WHERE key = ?1", p![key])? {
        Some(mut r) => Ok(Some(r.text(0)?)),
        None => Ok(None),
    }
}

pub(crate) fn meta_set(c: &Conn, key: &str, value: &str) -> Result<()> {
    c.exec(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        p![key, value],
    )?;
    Ok(())
}

/// True when the database has no table yet.
pub(crate) fn is_blank(c: &Conn) -> Result<bool> {
    Ok(c.query_i64("SELECT count(*) FROM sqlite_schema", &[])? == 0)
}

fn closed<T, E>(what: &'static str, parsed: std::result::Result<T, E>) -> Result<T> {
    parsed.map_err(|_| Error::Engine {
        busy: false,
        message: format!("the database holds a {what} this build does not know"),
    })
}

// ---------------------------------------------------------------------- plans

const PLAN_COLS: &str =
    "id, title, state, source_kind, source_ref, planner_session_id, created_at, updated_at";

fn plan_row(mut r: Row) -> Result<Plan> {
    Ok(Plan {
        id: r.text(0)?,
        title: r.text(1)?,
        state: closed("plan state", PlanState::parse(&r.text(2)?))?,
        source_kind: r.text(3)?,
        source_ref: r.opt_text(4)?,
        planner_session_id: r.opt_text(5)?,
        created_at: r.i64(6)?,
        updated_at: r.i64(7)?,
    })
}

pub(crate) fn plan_insert(c: &Conn, x: &Plan) -> Result<()> {
    c.exec(
        &format!("INSERT INTO plans ({PLAN_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"),
        p![
            &x.id,
            &x.title,
            x.state.as_str(),
            &x.source_kind,
            x.source_ref.as_ref(),
            x.planner_session_id.as_ref(),
            x.created_at,
            x.updated_at
        ],
    )?;
    Ok(())
}

pub(crate) fn plan_update(c: &Conn, x: &Plan) -> Result<()> {
    c.exec(
        "UPDATE plans SET title = ?2, state = ?3, source_kind = ?4, source_ref = ?5,
                planner_session_id = ?6, updated_at = ?7
         WHERE id = ?1",
        p![
            &x.id,
            &x.title,
            x.state.as_str(),
            &x.source_kind,
            x.source_ref.as_ref(),
            x.planner_session_id.as_ref(),
            x.updated_at
        ],
    )?;
    Ok(())
}

pub(crate) fn plan_get(c: &Conn, id: &str) -> Result<Option<Plan>> {
    c.query_one(
        &format!("SELECT {PLAN_COLS} FROM plans WHERE id = ?1"),
        p![id],
    )?
    .map(plan_row)
    .transpose()
}

/// The plans whose planner is `session`, by id.
pub(crate) fn plans_of_planner(c: &Conn, session: &str) -> Result<Vec<Plan>> {
    c.query(
        &format!("SELECT {PLAN_COLS} FROM plans WHERE planner_session_id = ?1 ORDER BY id"),
        p![session],
    )?
    .into_iter()
    .map(plan_row)
    .collect()
}

pub(crate) fn plan_list(c: &Conn) -> Result<Vec<Plan>> {
    c.query(&format!("SELECT {PLAN_COLS} FROM plans ORDER BY id"), &[])?
        .into_iter()
        .map(plan_row)
        .collect()
}

// ---------------------------------------------------------------------- items

const ITEM_COLS: &str = "id, plan_id, key, title, done_rule, state, blocked_from, repo, ticket, \
     branch, pr_number, base_sha, land_sha, done_ref, verdict, verdict_sha, note_path, extra, \
     created_at, updated_at, started_at, done_at";

fn item_row(mut r: Row) -> Result<Item> {
    Ok(Item {
        id: r.text(0)?,
        plan_id: r.text(1)?,
        key: r.text(2)?,
        title: r.text(3)?,
        done_rule: closed("done rule", DoneRule::parse(&r.text(4)?))?,
        state: closed("item state", ItemState::parse(&r.text(5)?))?,
        blocked_from: match r.opt_text(6)? {
            Some(s) => Some(closed("item state", ItemState::parse(&s))?),
            None => None,
        },
        repo: r.opt_text(7)?,
        ticket: r.opt_text(8)?,
        branch: r.opt_text(9)?,
        pr_number: r.opt_i64(10)?,
        base_sha: r.opt_text(11)?,
        land_sha: r.opt_text(12)?,
        done_ref: r.opt_text(13)?,
        verdict: match r.opt_text(14)? {
            Some(s) => Some(closed("verdict", Verdict::parse(&s))?),
            None => None,
        },
        verdict_sha: r.opt_text(15)?,
        note_path: r.opt_text(16)?,
        extra: Json::stored(r.text(17)?),
        created_at: r.i64(18)?,
        updated_at: r.i64(19)?,
        started_at: r.opt_i64(20)?,
        done_at: r.opt_i64(21)?,
    })
}

fn item_params(x: &Item) -> Vec<Val> {
    vec![
        (&x.id).into(),
        (&x.plan_id).into(),
        (&x.key).into(),
        (&x.title).into(),
        x.done_rule.as_str().into(),
        x.state.as_str().into(),
        x.blocked_from.map(ItemState::as_str).into(),
        x.repo.as_ref().into(),
        x.ticket.as_ref().into(),
        x.branch.as_ref().into(),
        x.pr_number.into(),
        x.base_sha.as_ref().into(),
        x.land_sha.as_ref().into(),
        x.done_ref.as_ref().into(),
        x.verdict.map(Verdict::as_str).into(),
        x.verdict_sha.as_ref().into(),
        x.note_path.as_ref().into(),
        x.extra.as_str().into(),
        x.created_at.into(),
        x.updated_at.into(),
        x.started_at.into(),
        x.done_at.into(),
    ]
}

pub(crate) fn item_insert(c: &Conn, x: &Item) -> Result<()> {
    c.exec(
        &format!(
            "INSERT INTO items ({ITEM_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, \
             ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)"
        ),
        &item_params(x),
    )?;
    Ok(())
}

/// Writes every mutable column of the row. One writer, so the row read
/// earlier in the same transaction is still the row.
pub(crate) fn item_update(c: &Conn, x: &Item) -> Result<()> {
    c.exec(
        "UPDATE items SET plan_id = ?2, key = ?3, title = ?4, done_rule = ?5, state = ?6,
                blocked_from = ?7, repo = ?8, ticket = ?9, branch = ?10, pr_number = ?11,
                base_sha = ?12, land_sha = ?13, done_ref = ?14, verdict = ?15,
                verdict_sha = ?16, note_path = ?17, extra = ?18, created_at = ?19,
                updated_at = ?20, started_at = ?21, done_at = ?22
         WHERE id = ?1",
        &item_params(x),
    )?;
    Ok(())
}

pub(crate) fn item_get(c: &Conn, id: &str) -> Result<Option<Item>> {
    c.query_one(
        &format!("SELECT {ITEM_COLS} FROM items WHERE id = ?1"),
        p![id],
    )?
    .map(item_row)
    .transpose()
}

pub(crate) fn item_list(c: &Conn, plan: Option<&str>) -> Result<Vec<Item>> {
    c.query(
        &format!(
            "SELECT {ITEM_COLS} FROM items WHERE (?1 IS NULL OR plan_id = ?1) ORDER BY plan_id, key"
        ),
        p![plan],
    )?
    .into_iter()
    .map(item_row)
    .collect()
}

pub(crate) fn item_by_pr(c: &Conn, repo: &str, pr_number: i64) -> Result<Vec<Item>> {
    c.query(
        &format!("SELECT {ITEM_COLS} FROM items WHERE repo = ?1 AND pr_number = ?2 ORDER BY id"),
        p![repo, pr_number],
    )?
    .into_iter()
    .map(item_row)
    .collect()
}

pub(crate) fn item_by_note(c: &Conn, note_path: &str) -> Result<Vec<Item>> {
    c.query(
        &format!("SELECT {ITEM_COLS} FROM items WHERE note_path = ?1 ORDER BY id"),
        p![note_path],
    )?
    .into_iter()
    .map(item_row)
    .collect()
}

/// S3.
pub(crate) fn startable(c: &Conn, plan: &str) -> Result<Vec<String>> {
    c.query(S3_STARTABLE, p![plan])?
        .into_iter()
        .map(|mut r| r.text(0))
        .collect()
}

// ------------------------------------------------------------------ item_deps

pub(crate) fn dep_insert(c: &Conn, x: &ItemDep) -> Result<()> {
    c.exec(
        "INSERT INTO item_deps (item_id, depends_on, note) VALUES (?1, ?2, ?3)",
        p![&x.item_id, &x.depends_on, x.note.as_ref()],
    )?;
    Ok(())
}

pub(crate) fn dep_delete(c: &Conn, item: &str, depends_on: &str) -> Result<bool> {
    Ok(c.exec(
        "DELETE FROM item_deps WHERE item_id = ?1 AND depends_on = ?2",
        p![item, depends_on],
    )? > 0)
}

fn dep_row(mut r: Row) -> Result<ItemDep> {
    Ok(ItemDep {
        item_id: r.text(0)?,
        depends_on: r.text(1)?,
        note: r.opt_text(2)?,
    })
}

pub(crate) fn deps_of(c: &Conn, item: &str) -> Result<Vec<ItemDep>> {
    c.query(
        "SELECT item_id, depends_on, note FROM item_deps WHERE item_id = ?1 ORDER BY depends_on",
        p![item],
    )?
    .into_iter()
    .map(dep_row)
    .collect()
}

pub(crate) fn dependents_of(c: &Conn, item: &str) -> Result<Vec<ItemDep>> {
    c.query(
        "SELECT item_id, depends_on, note FROM item_deps WHERE depends_on = ?1 ORDER BY item_id",
        p![item],
    )?
    .into_iter()
    .map(dep_row)
    .collect()
}

// -------------------------------------------------------------------- reports

fn report_row(mut r: Row) -> Result<Report> {
    Ok(Report {
        id: r.i64(0)?,
        item_id: r.opt_text(1)?,
        session_id: r.opt_text(2)?,
        body: r.text(3)?,
        created_at: r.i64(4)?,
    })
}

pub(crate) fn report_insert(
    c: &Conn,
    item: Option<&str>,
    session: Option<&str>,
    body: &str,
    now: Ms,
) -> Result<i64> {
    match c.query_one(
        "INSERT INTO reports (item_id, session_id, body, created_at) VALUES (?1, ?2, ?3, ?4)
         RETURNING id",
        p![item, session, body, now],
    )? {
        Some(mut r) => r.i64(0),
        None => Err(Error::Engine {
            busy: false,
            message: "insert of a report returned no id".into(),
        }),
    }
}

pub(crate) fn reports_of_item(c: &Conn, item: &str) -> Result<Vec<Report>> {
    c.query(
        "SELECT id, item_id, session_id, body, created_at FROM reports
         WHERE item_id = ?1 ORDER BY created_at, id",
        p![item],
    )?
    .into_iter()
    .map(report_row)
    .collect()
}

pub(crate) fn report_get(c: &Conn, id: i64) -> Result<Option<Report>> {
    c.query_one(
        "SELECT id, item_id, session_id, body, created_at FROM reports WHERE id = ?1",
        p![id],
    )?
    .map(report_row)
    .transpose()
}

// ------------------------------------------------------------------- sessions

const SESSION_COLS: &str = "id, harness, harness_session_id, harness_session_path, role, name, \
     plan_id, item_id, cwd, worktree, perm, model, state, status, blocked_kind, blocked_text, \
     status_at, last_milestone_at, terminal_id, pane_id, bound_at, contract_via, composer_dirty, \
     created_at, ended_at, harness_version, completion_seq, last_turn_done_at";

fn session_row(mut r: Row) -> Result<Session> {
    Ok(Session {
        id: r.text(0)?,
        harness: r.text(1)?,
        harness_session_id: r.opt_text(2)?,
        harness_session_path: r.opt_text(3)?,
        role: r.opt_text(4)?,
        name: r.opt_text(5)?,
        plan_id: r.opt_text(6)?,
        item_id: r.opt_text(7)?,
        cwd: r.opt_text(8)?,
        worktree: r.opt_text(9)?,
        perm: r.opt_text(10)?,
        model: r.opt_text(11)?,
        state: closed("session state", SessionState::parse(&r.text(12)?))?,
        status: closed("session status", SessionStatus::parse(&r.text(13)?))?,
        blocked_kind: match r.opt_text(14)? {
            Some(s) => Some(closed("blocked kind", BlockedKind::parse(&s))?),
            None => None,
        },
        blocked_text: r.opt_text(15)?,
        status_at: r.opt_i64(16)?,
        last_milestone_at: r.opt_i64(17)?,
        terminal_id: r.opt_text(18)?,
        pane_id: r.opt_text(19)?,
        bound_at: r.opt_i64(20)?,
        contract_via: r.opt_text(21)?,
        composer_dirty: r.bool(22)?,
        created_at: r.i64(23)?,
        ended_at: r.opt_i64(24)?,
        harness_version: r.opt_text(25)?,
        completion_seq: r.opt_i64(26)?,
        last_turn_done_at: r.opt_i64(27)?,
    })
}

fn session_params(x: &Session) -> Vec<Val> {
    vec![
        (&x.id).into(),
        (&x.harness).into(),
        x.harness_session_id.as_ref().into(),
        x.harness_session_path.as_ref().into(),
        x.role.as_ref().into(),
        x.name.as_ref().into(),
        x.plan_id.as_ref().into(),
        x.item_id.as_ref().into(),
        x.cwd.as_ref().into(),
        x.worktree.as_ref().into(),
        x.perm.as_ref().into(),
        x.model.as_ref().into(),
        x.state.as_str().into(),
        x.status.as_str().into(),
        x.blocked_kind.map(BlockedKind::as_str).into(),
        x.blocked_text.as_ref().into(),
        x.status_at.into(),
        x.last_milestone_at.into(),
        x.terminal_id.as_ref().into(),
        x.pane_id.as_ref().into(),
        x.bound_at.into(),
        x.contract_via.as_ref().into(),
        x.composer_dirty.into(),
        x.created_at.into(),
        x.ended_at.into(),
        x.harness_version.as_ref().into(),
        x.completion_seq.into(),
        x.last_turn_done_at.into(),
    ]
}

pub(crate) fn session_insert(c: &Conn, x: &Session) -> Result<()> {
    c.exec(
        &format!(
            "INSERT INTO sessions ({SESSION_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, \
             ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, \
             ?27, ?28)"
        ),
        &session_params(x),
    )?;
    Ok(())
}

pub(crate) fn session_update(c: &Conn, x: &Session) -> Result<()> {
    c.exec(
        "UPDATE sessions SET harness = ?2, harness_session_id = ?3, harness_session_path = ?4,
                role = ?5, name = ?6, plan_id = ?7, item_id = ?8, cwd = ?9, worktree = ?10,
                perm = ?11, model = ?12, state = ?13, status = ?14, blocked_kind = ?15,
                blocked_text = ?16, status_at = ?17, last_milestone_at = ?18, terminal_id = ?19,
                pane_id = ?20, bound_at = ?21, contract_via = ?22, composer_dirty = ?23,
                created_at = ?24, ended_at = ?25, harness_version = ?26,
                completion_seq = ?27, last_turn_done_at = ?28
         WHERE id = ?1",
        &session_params(x),
    )?;
    Ok(())
}

pub(crate) fn session_get(c: &Conn, id: &str) -> Result<Option<Session>> {
    c.query_one(
        &format!("SELECT {SESSION_COLS} FROM sessions WHERE id = ?1"),
        p![id],
    )?
    .map(session_row)
    .transpose()
}

pub(crate) fn session_list(
    c: &Conn,
    plan: Option<&str>,
    item: Option<&str>,
) -> Result<Vec<Session>> {
    c.query(
        &format!(
            "SELECT {SESSION_COLS} FROM sessions
             WHERE (?1 IS NULL OR plan_id = ?1) AND (?2 IS NULL OR item_id = ?2)
             ORDER BY created_at, id"
        ),
        p![plan, item],
    )?
    .into_iter()
    .map(session_row)
    .collect()
}

pub(crate) fn session_by_terminal(c: &Conn, terminal_id: &str) -> Result<Option<Session>> {
    c.query_one(
        &format!("SELECT {SESSION_COLS} FROM sessions WHERE terminal_id = ?1"),
        p![terminal_id],
    )?
    .map(session_row)
    .transpose()
}

pub(crate) fn session_by_harness_id(
    c: &Conn,
    harness: &str,
    harness_session_id: &str,
) -> Result<Option<Session>> {
    c.query_one(
        &format!(
            "SELECT {SESSION_COLS} FROM sessions WHERE harness = ?1 AND harness_session_id = ?2"
        ),
        p![harness, harness_session_id],
    )?
    .map(session_row)
    .transpose()
}

/// The `live` session bound to a pane; of several, the one bound last. Uses
/// `sessions_by_state`: few rows are `live`.
pub(crate) fn session_live_by_pane(c: &Conn, pane_id: &str) -> Result<Option<Session>> {
    c.query_one(
        &format!(
            "SELECT {SESSION_COLS} FROM sessions
             WHERE state = 'live' AND pane_id = ?1
             ORDER BY bound_at DESC, id DESC
             LIMIT 1"
        ),
        p![pane_id],
    )?
    .map(session_row)
    .transpose()
}

/// What the log holds about one item ([`ItemLog`]). Only herd's own event log is read. For
/// `changed`, an `item.changed` event caused by one of `but` is passed over.
pub(crate) fn item_log(c: &Conn, id: &str, but: &[String]) -> Result<ItemLog> {
    let mut log = ItemLog::default();
    if let Some(mut r) = c.query_one(
        "SELECT ts FROM events
         WHERE item_id = ?1 AND kind = 'item.created'
         ORDER BY seq
         LIMIT 1",
        p![id],
    )? {
        log.made_at = Some(r.i64(0)?);
    }
    let mut params = vec![Val::from(id)];
    params.extend(but.iter().map(Val::from));
    let passed_over = if but.is_empty() {
        String::new()
    } else {
        let marks: Vec<String> = (2..=params.len()).map(|n| format!("?{n}")).collect();
        format!(
            "AND NOT (kind = 'item.changed' AND cause IS NOT NULL AND cause IN ({}))",
            marks.join(", ")
        )
    };
    if let Some(mut r) = c.query_one(
        &format!(
            "SELECT seq, ts FROM events
             WHERE item_id = ?1 AND kind IN ('item.created', 'item.changed', 'item.state')
               {passed_over}
             ORDER BY seq DESC
             LIMIT 1"
        ),
        &params,
    )? {
        log.changed = Some((r.i64(0)?, r.i64(1)?));
    }
    if let Some(mut r) = c.query_one(
        "SELECT seq, ts, kind, payload FROM events
         WHERE item_id = ?1 AND kind IN ('item.created', 'item.state')
         ORDER BY seq DESC
         LIMIT 1",
        p![id],
    )? {
        let (seq, at, kind) = (r.i64(0)?, r.i64(1)?, r.text(2)?);
        let payload = serde_json::from_str::<serde_json::Value>(&r.text(3)?).unwrap_or_default();
        let text = |name: &str| {
            payload
                .get(name)
                .and_then(|v| v.as_str())
                .map(str::to_string)
        };
        log.state = Some(if kind == "item.state" {
            ItemStateMark {
                seq,
                at,
                to: text("to").unwrap_or_default(),
                why: text("why"),
            }
        } else {
            ItemStateMark {
                seq,
                at,
                to: text("state").unwrap_or_else(|| "todo".to_string()),
                why: None,
            }
        });
    }
    Ok(log)
}

/// The payload of the session's newest `session.bound` event, if it has one.
pub(crate) fn session_last_bound(c: &Conn, id: &str) -> Result<Option<String>> {
    match c.query_one(
        "SELECT payload FROM events
         WHERE session_id = ?1 AND kind = 'session.bound'
         ORDER BY seq DESC
         LIMIT 1",
        p![id],
    )? {
        Some(mut r) => Ok(Some(r.text(0)?)),
        None => Ok(None),
    }
}

/// The payloads of a session's newest `limit` events of `kind`, newest first.
pub(crate) fn session_event_payloads(
    c: &Conn,
    id: &str,
    kind: &str,
    limit: i64,
) -> Result<Vec<String>> {
    c.query(
        "SELECT payload FROM events
         WHERE session_id = ?1 AND kind = ?2
         ORDER BY seq DESC
         LIMIT ?3",
        p![id, kind, limit],
    )?
    .into_iter()
    .map(|mut r| r.text(0))
    .collect()
}

/// The times and payloads of a session's events of `kind` appended at or after `since`,
/// newest first.
pub(crate) fn session_events_since(
    c: &Conn,
    id: &str,
    kind: &str,
    since: i64,
) -> Result<Vec<(i64, String)>> {
    c.query(
        "SELECT ts, payload FROM events
         WHERE session_id = ?1 AND kind = ?2 AND ts >= ?3
         ORDER BY seq DESC",
        p![id, kind, since],
    )?
    .into_iter()
    .map(|mut r| Ok((r.i64(0)?, r.text(1)?)))
    .collect()
}

/// When the session's newest event of `kind` was appended.
pub(crate) fn session_last_event_at(c: &Conn, id: &str, kind: &str) -> Result<Option<i64>> {
    match c.query_one(
        "SELECT ts FROM events
         WHERE session_id = ?1 AND kind = ?2
         ORDER BY seq DESC
         LIMIT 1",
        p![id, kind],
    )? {
        Some(mut r) => Ok(Some(r.i64(0)?)),
        None => Ok(None),
    }
}

/// When the session's turns that finished at or after `since` finished: the opening times of
/// its `session.turn_done` incidents, oldest first. Read through the incidents' unique key.
pub(crate) fn turns_done_since(c: &Conn, id: &str, since: i64) -> Result<Vec<i64>> {
    c.query(
        "SELECT opened_at FROM incidents
         WHERE kind = 'session.turn_done' AND subject = ?1 AND opened_at >= ?2
         ORDER BY opened_at",
        p![format!("session:{id}"), since],
    )?
    .into_iter()
    .map(|mut r| r.i64(0))
    .collect()
}

/// When the session last started a turn: the time of its newest `session.status` event to
/// `working`, among its newest 200 status events (a session that rested longer than that has
/// none). Only herd's own event log is read.
pub(crate) fn session_last_turn(c: &Conn, id: &str) -> Result<Option<i64>> {
    for mut r in c.query(
        "SELECT ts, payload FROM events
         WHERE session_id = ?1 AND kind = 'session.status'
         ORDER BY seq DESC
         LIMIT 200",
        p![id],
    )? {
        let ts = r.i64(0)?;
        let payload = r.text(1)?;
        let working = serde_json::from_str::<serde_json::Value>(&payload)
            .is_ok_and(|v| v.get("status").and_then(|s| s.as_str()) == Some("working"));
        if working {
            return Ok(Some(ts));
        }
    }
    Ok(None)
}

/// The payloads of a session's `session.changed` events, newest first.
pub(crate) fn session_changes(c: &Conn, id: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for mut r in c.query(
        "SELECT payload FROM events
         WHERE session_id = ?1 AND kind = 'session.changed'
         ORDER BY seq DESC",
        p![id],
    )? {
        out.push(r.text(0)?);
    }
    Ok(out)
}

/// S14. False when no such session.
pub(crate) fn session_bind(
    c: &Conn,
    id: &str,
    terminal_id: &str,
    pane_id: &str,
    now: Ms,
) -> Result<bool> {
    Ok(!c
        .query(S14_BIND_SESSION, p![id, terminal_id, pane_id, now])?
        .is_empty())
}

// --------------------------------------------------------------------- events

fn event_row(mut r: Row) -> Result<Event> {
    Ok(Event {
        seq: r.i64(0)?,
        machine_id: r.text(1)?,
        epoch: r.text(2)?,
        ts: r.i64(3)?,
        kind: r.text(4)?,
        actor_kind: r.text(5)?,
        actor_id: r.text(6)?,
        channel: r.text(7)?,
        cause: r.opt_text(8)?,
        plan_id: r.opt_text(9)?,
        item_id: r.opt_text(10)?,
        session_id: r.opt_text(11)?,
        payload: Json::stored(r.text(12)?),
    })
}

/// S1.
pub(crate) fn event_insert(c: &Conn, e: &Event) -> Result<()> {
    c.exec(
        S1_APPEND_EVENT,
        p![
            e.seq,
            &e.machine_id,
            &e.epoch,
            e.ts,
            &e.kind,
            &e.actor_kind,
            &e.actor_id,
            &e.channel,
            e.cause.as_ref(),
            e.plan_id.as_ref(),
            e.item_id.as_ref(),
            e.session_id.as_ref(),
            e.payload.as_str()
        ],
    )?;
    Ok(())
}

/// S2.
pub(crate) fn events_after(c: &Conn, seq: i64, limit: i64) -> Result<Vec<Event>> {
    c.query(S2_READ_EVENTS, p![seq, limit])?
        .into_iter()
        .map(event_row)
        .collect()
}

/// A session's newest event of `kind`, read backwards along `events_by_session`.
pub(crate) fn session_last_event(c: &Conn, id: &str, kind: &str) -> Result<Option<Event>> {
    c.query(
        "SELECT seq, machine_id, epoch, ts, kind, actor_kind, actor_id, channel, cause,
                plan_id, item_id, session_id, payload
         FROM events
         WHERE session_id = ?1 AND kind = ?2
         ORDER BY seq DESC
         LIMIT 1",
        p![id, kind],
    )?
    .into_iter()
    .map(event_row)
    .next()
    .transpose()
}

/// What herd grades a lane's runs from (profile.md section 3, "`[grades]`"), oldest first:
/// of every item that is `done` or `closed`, its verdicts, its state changes, the holds put
/// on it, the take-overs of its sessions, the commands about it the owner ended, and the
/// notices that herd found a revert of its pull request.
pub(crate) fn graded_events(c: &Conn) -> Result<Vec<Event>> {
    c.query(
        "SELECT seq, machine_id, epoch, ts, kind, actor_kind, actor_id, channel, cause,
                plan_id, item_id, session_id, payload
         FROM events
         WHERE item_id IN (SELECT id FROM items WHERE state IN ('done', 'closed'))
           AND (kind IN ('item.verdict', 'item.state', 'policy.tightened', 'session.taken_over')
                OR (kind = 'cmd.finished' AND actor_kind = 'owner')
                OR (kind = 'notice.raised' AND json_extract(payload, '$.kind') = 'revert'))
         ORDER BY seq",
        &[],
    )?
    .into_iter()
    .map(event_row)
    .collect()
}

/// Whether the owner ended the command `id` about `item`: its `cmd.finished` is the owner's.
pub(crate) fn ended_by_owner(c: &Conn, item: &str, id: &str) -> Result<bool> {
    Ok(c.query_one(
        "SELECT 1 FROM events
             WHERE item_id = ?1 AND kind = 'cmd.finished' AND cause = ?2 AND actor_kind = 'owner'
             LIMIT 1",
        p![item, id],
    )?
    .is_some())
}

/// The newest seq, 0 for an empty log.
pub(crate) fn event_max_seq(c: &Conn) -> Result<i64> {
    c.query_i64("SELECT max(seq) FROM events", &[])
}

/// The oldest seq kept, 0 for an empty log.
pub(crate) fn event_min_seq(c: &Conn) -> Result<i64> {
    c.query_i64("SELECT min(seq) FROM events", &[])
}

pub(crate) fn event_ts(c: &Conn, seq: i64) -> Result<Option<Ms>> {
    match c.query_one("SELECT ts FROM events WHERE seq = ?1", p![seq])? {
        Some(mut r) => Ok(Some(r.i64(0)?)),
        None => Ok(None),
    }
}

/// Removes events from the oldest end, never the newest row (data.md R1a).
/// Returns the rows removed.
pub(crate) fn events_delete_before(c: &Conn, seq: i64) -> Result<usize> {
    c.exec(
        "DELETE FROM events WHERE seq < ?1 AND seq < (SELECT max(seq) FROM events)",
        p![seq],
    )
}

pub(crate) fn event_count(c: &Conn) -> Result<i64> {
    c.query_i64("SELECT count(*) FROM events", &[])
}

// ------------------------------------------------------------------- commands

const COMMAND_COLS: &str = "id, kind, params, actor_kind, actor_id, channel, cause, plan_id, \
     item_id, session_id, created_at, expires_at, level, trace, status, reason, rendered, \
     started_at, finished_at, result, approved_by";

fn command_row(mut r: Row) -> Result<Command> {
    Ok(Command {
        id: r.text(0)?,
        kind: r.text(1)?,
        params: Json::stored(r.text(2)?),
        actor_kind: r.text(3)?,
        actor_id: r.text(4)?,
        channel: r.text(5)?,
        cause: r.opt_text(6)?,
        plan_id: r.opt_text(7)?,
        item_id: r.opt_text(8)?,
        session_id: r.opt_text(9)?,
        created_at: r.i64(10)?,
        expires_at: r.opt_i64(11)?,
        level: r.opt_text(12)?,
        trace: r.opt_text(13)?.map(Json::stored),
        status: closed("command status", CommandStatus::parse(&r.text(14)?))?,
        reason: r.opt_text(15)?,
        rendered: r.opt_text(16)?,
        started_at: r.opt_i64(17)?,
        finished_at: r.opt_i64(18)?,
        result: r.opt_text(19)?.map(Json::stored),
        approved_by: r.opt_text(20)?,
    })
}

/// S4. False when the id already exists.
pub(crate) fn command_insert(c: &Conn, x: &Command) -> Result<bool> {
    let rows = c.query(
        S4_STORE_COMMAND,
        p![
            &x.id,
            &x.kind,
            x.params.as_str(),
            &x.actor_kind,
            &x.actor_id,
            &x.channel,
            x.cause.as_ref(),
            x.plan_id.as_ref(),
            x.item_id.as_ref(),
            x.session_id.as_ref(),
            x.created_at,
            x.expires_at,
            x.level.as_ref(),
            x.trace.as_ref().map(Json::as_str),
            x.status.as_str(),
            x.reason.as_ref(),
            x.rendered.as_ref()
        ],
    )?;
    Ok(!rows.is_empty())
}

pub(crate) fn command_get(c: &Conn, id: &str) -> Result<Option<Command>> {
    c.query_one(
        &format!("SELECT {COMMAND_COLS} FROM commands WHERE id = ?1"),
        p![id],
    )?
    .map(command_row)
    .transpose()
}

pub(crate) fn command_list(c: &Conn, item: Option<&str>) -> Result<Vec<Command>> {
    c.query(
        &format!(
            "SELECT {COMMAND_COLS} FROM commands WHERE (?1 IS NULL OR item_id = ?1)
             ORDER BY created_at, id"
        ),
        p![item],
    )?
    .into_iter()
    .map(command_row)
    .collect()
}

/// The commands of one subject session, of one kind when `kind` is given, oldest first.
/// Uses `commands_by_session` (migration 0004).
pub(crate) fn commands_of_session(
    c: &Conn,
    session: &str,
    kind: Option<&str>,
) -> Result<Vec<Command>> {
    c.query(
        &format!(
            "SELECT {COMMAND_COLS} FROM commands WHERE session_id = ?1 AND (?2 IS NULL OR kind = ?2)
             ORDER BY created_at, id"
        ),
        p![session, kind],
    )?
    .into_iter()
    .map(command_row)
    .collect()
}

/// The commands one kind of actor filed at or after `since`, oldest first. No index: the
/// board reads it only on a day herd's supervisor filed something.
pub(crate) fn commands_by_actor(c: &Conn, actor_kind: &str, since: Ms) -> Result<Vec<Command>> {
    c.query(
        &format!(
            "SELECT {COMMAND_COLS} FROM commands WHERE actor_kind = ?1 AND created_at >= ?2
             ORDER BY created_at, id"
        ),
        p![actor_kind, since],
    )?
    .into_iter()
    .map(command_row)
    .collect()
}

/// The newest commands whose stored trace has a `shadow` layer, newest first, at most
/// `limit` (profile.md section 3, "Lanes": shadow).
pub(crate) fn commands_in_shadow(c: &Conn, limit: i64) -> Result<Vec<Command>> {
    c.query(
        &format!(
            "SELECT {COMMAND_COLS} FROM commands WHERE trace LIKE '%\"layer\":\"shadow\"%'
             ORDER BY created_at DESC, id DESC
             LIMIT ?1"
        ),
        p![limit],
    )?
    .into_iter()
    .map(command_row)
    .collect()
}

pub(crate) fn commands_with_status(c: &Conn, status: CommandStatus) -> Result<Vec<Command>> {
    c.query(
        &format!("SELECT {COMMAND_COLS} FROM commands WHERE status = ?1 ORDER BY created_at, id"),
        p![status.as_str()],
    )?
    .into_iter()
    .map(command_row)
    .collect()
}

/// How many commands of `kind` with subject session `session` are `approved` or `running`.
/// Uses `commands_by_status`: few rows are in those two statuses.
pub(crate) fn commands_in_flight(c: &Conn, kind: &str, session: &str) -> Result<i64> {
    c.query_i64(
        "SELECT count(*) FROM commands
         WHERE status IN ('approved', 'running') AND kind = ?1 AND session_id = ?2",
        p![kind, session],
    )
}

/// How many commands of `kind` with subject session `session` are `running`.
pub(crate) fn commands_running(c: &Conn, kind: &str, session: &str) -> Result<i64> {
    c.query_i64(
        "SELECT count(*) FROM commands
         WHERE status = 'running' AND kind = ?1 AND session_id = ?2",
        p![kind, session],
    )
}

fn id_column(rows: Vec<Row>) -> Result<Vec<String>> {
    rows.into_iter().map(|mut r| r.text(0)).collect()
}

/// S5. True when the command is now `running`.
pub(crate) fn command_record_intent(c: &Conn, id: &str, now: Ms) -> Result<bool> {
    Ok(!c.query(S5_RECORD_INTENT, p![id, now])?.is_empty())
}

/// S6. Returns the ids that became `unknown`.
pub(crate) fn commands_running_to_unknown(c: &Conn, now: Ms) -> Result<Vec<String>> {
    id_column(c.query(S6_AFTER_RESTART, p![now])?)
}

/// S7. Returns the ids that became `expired`.
pub(crate) fn commands_expire(c: &Conn, now: Ms) -> Result<Vec<String>> {
    id_column(c.query(S7_EXPIRE, p![now])?)
}

/// S8. Returns the ids that went back to `suggested`.
pub(crate) fn commands_approved_to_suggested(c: &Conn) -> Result<Vec<String>> {
    id_column(c.query(S8_PAUSE, &[])?)
}

/// What a status change writes besides the status.
pub(crate) struct StatusChange<'a> {
    pub from: CommandStatus,
    pub to: CommandStatus,
    /// None keeps the stored reason.
    pub reason: Option<&'a str>,
    pub finished_at: Option<Ms>,
    /// None keeps the stored result.
    pub result: Option<&'a str>,
    /// What `decide()` said this time. None keeps the stored value.
    pub level: Option<&'a str>,
    pub trace: Option<&'a str>,
    /// Who approves it, for a change to `approved`. A change to `suggested` clears the
    /// stored approver, and every other change keeps it.
    pub approved_by: Option<&'a str>,
}

/// Moves one command from one status to another. False when the command is
/// not in `from` (or does not exist): nothing was written.
pub(crate) fn command_set_status(c: &Conn, id: &str, ch: &StatusChange<'_>) -> Result<bool> {
    let rows = c.query(
        "UPDATE commands
         SET status = ?2, reason = coalesce(?3, reason), finished_at = ?4,
             result = coalesce(?5, result), level = coalesce(?7, level),
             trace = coalesce(?8, trace),
             approved_by = CASE ?2 WHEN 'approved' THEN ?9 WHEN 'suggested' THEN NULL
                           ELSE approved_by END
         WHERE id = ?1 AND status = ?6
         RETURNING id",
        p![
            id,
            ch.to.as_str(),
            ch.reason,
            ch.finished_at,
            ch.result,
            ch.from.as_str(),
            ch.level,
            ch.trace,
            ch.approved_by
        ],
    )?;
    Ok(!rows.is_empty())
}

/// Who approved a command that is stored `approved` (S4 has no such column).
pub(crate) fn command_set_approved_by(c: &Conn, id: &str, by: &str) -> Result<()> {
    c.exec(
        "UPDATE commands SET approved_by = ?2 WHERE id = ?1",
        p![id, by],
    )?;
    Ok(())
}

/// For a command stored already finished (S4 has no such columns).
pub(crate) fn command_set_finished(
    c: &Conn,
    id: &str,
    finished_at: Ms,
    result: Option<&str>,
) -> Result<()> {
    c.exec(
        "UPDATE commands SET finished_at = ?2, result = ?3 WHERE id = ?1",
        p![id, finished_at, result],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------- facts

fn fact_row(mut r: Row) -> Result<Fact> {
    Ok(Fact {
        source: r.text(0)?,
        subject: r.text(1)?,
        head: r.text(2)?,
        snapshot: Json::stored(r.text(3)?),
        fetched_at: r.i64(4)?,
    })
}

pub(crate) fn fact_get(c: &Conn, source: &str, subject: &str) -> Result<Option<Fact>> {
    c.query_one(
        "SELECT source, subject, head, snapshot, fetched_at FROM facts
         WHERE source = ?1 AND subject = ?2",
        p![source, subject],
    )?
    .map(fact_row)
    .transpose()
}

/// Every fact of one source, by subject.
pub(crate) fn fact_list(c: &Conn, source: &str) -> Result<Vec<Fact>> {
    c.query(
        "SELECT source, subject, head, snapshot, fetched_at FROM facts
         WHERE source = ?1 ORDER BY subject",
        p![source],
    )?
    .into_iter()
    .map(fact_row)
    .collect()
}

/// S9.
pub(crate) fn fact_store(c: &Conn, x: &Fact) -> Result<()> {
    c.exec(
        S9_STORE_SNAPSHOT,
        p![
            &x.source,
            &x.subject,
            &x.head,
            x.snapshot.as_str(),
            x.fetched_at
        ],
    )?;
    Ok(())
}

pub(crate) fn fact_touch(c: &Conn, source: &str, subject: &str, now: Ms) -> Result<()> {
    c.exec(
        "UPDATE facts SET fetched_at = ?3 WHERE source = ?1 AND subject = ?2",
        p![source, subject, now],
    )?;
    Ok(())
}

// ------------------------------------------------------------------ incidents

const INCIDENT_COLS: &str = "id, kind, subject, head, item_id, session_id, opened_at, opened_seq, \
     closed_at, closed_seq, source";

fn incident_row(mut r: Row) -> Result<Incident> {
    Ok(Incident {
        id: r.i64(0)?,
        kind: r.text(1)?,
        subject: r.text(2)?,
        head: r.text(3)?,
        item_id: r.opt_text(4)?,
        session_id: r.opt_text(5)?,
        opened_at: r.i64(6)?,
        opened_seq: r.i64(7)?,
        closed_at: r.opt_i64(8)?,
        closed_seq: r.opt_i64(9)?,
        source: r.text(10)?,
    })
}

/// Records who opened an incident (the column of migration 0002; S10 stays as data.md
/// writes it).
pub(crate) fn incident_set_source(c: &Conn, id: i64, source: &str) -> Result<()> {
    c.exec(
        "UPDATE incidents SET source = ?2 WHERE id = ?1",
        p![id, source],
    )?;
    Ok(())
}

/// The open incidents of one (kind, subject), oldest first.
pub(crate) fn incidents_open_for(c: &Conn, kind: &str, subject: &str) -> Result<Vec<Incident>> {
    c.query(
        &format!(
            "SELECT {INCIDENT_COLS} FROM incidents
             WHERE closed_at IS NULL AND kind = ?1 AND subject = ?2
             ORDER BY id"
        ),
        p![kind, subject],
    )?
    .into_iter()
    .map(incident_row)
    .collect()
}

/// The open incidents of one kind about one session, oldest first.
pub(crate) fn incidents_open_of_session(
    c: &Conn,
    kind: &str,
    session: &str,
) -> Result<Vec<Incident>> {
    c.query(
        &format!(
            "SELECT {INCIDENT_COLS} FROM incidents
             WHERE closed_at IS NULL AND kind = ?1 AND session_id = ?2
             ORDER BY id"
        ),
        p![kind, session],
    )?
    .into_iter()
    .map(incident_row)
    .collect()
}

/// S10. None when the incident already fired.
#[allow(clippy::too_many_arguments)]
pub(crate) fn incident_open(
    c: &Conn,
    kind: &str,
    subject: &str,
    head: &str,
    item: Option<&str>,
    session: Option<&str>,
    now: Ms,
    seq: i64,
) -> Result<Option<i64>> {
    match c.query_one(
        S10_OPEN_INCIDENT,
        p![kind, subject, head, item, session, now, seq],
    )? {
        Some(mut r) => Ok(Some(r.i64(0)?)),
        None => Ok(None),
    }
}

pub(crate) fn incident_get(c: &Conn, id: i64) -> Result<Option<Incident>> {
    c.query_one(
        &format!("SELECT {INCIDENT_COLS} FROM incidents WHERE id = ?1"),
        p![id],
    )?
    .map(incident_row)
    .transpose()
}

pub(crate) fn incident_close(c: &Conn, id: i64, now: Ms, seq: i64) -> Result<bool> {
    Ok(!c
        .query(
            "UPDATE incidents SET closed_at = ?2, closed_seq = ?3
             WHERE id = ?1 AND closed_at IS NULL
             RETURNING id",
            p![id, now, seq],
        )?
        .is_empty())
}

pub(crate) fn incidents_open(c: &Conn) -> Result<Vec<Incident>> {
    c.query(
        &format!("SELECT {INCIDENT_COLS} FROM incidents WHERE closed_at IS NULL ORDER BY id"),
        &[],
    )?
    .into_iter()
    .map(incident_row)
    .collect()
}

pub(crate) fn incidents_of(
    c: &Conn,
    item: Option<&str>,
    session: Option<&str>,
) -> Result<Vec<Incident>> {
    c.query(
        &format!(
            "SELECT {INCIDENT_COLS} FROM incidents
             WHERE (?1 IS NULL OR item_id = ?1) AND (?2 IS NULL OR session_id = ?2)
             ORDER BY id"
        ),
        p![item, session],
    )?
    .into_iter()
    .map(incident_row)
    .collect()
}

// --------------------------------------------------------------------- grants

const GRANT_COLS: &str = "id, origin, plan_id, repo, kinds, level, created_at, expires_at, \
     revoked_at, cause_seq, lane, light";

fn grant_row(mut r: Row) -> Result<Grant> {
    Ok(Grant {
        id: r.text(0)?,
        origin: r.text(1)?,
        plan_id: r.opt_text(2)?,
        repo: r.opt_text(3)?,
        kinds: Json::stored(r.text(4)?),
        level: r.text(5)?,
        created_at: r.i64(6)?,
        expires_at: r.i64(7)?,
        revoked_at: r.opt_i64(8)?,
        cause_seq: r.i64(9)?,
        lane: r.opt_text(10)?,
        light: r.opt_text(11)?,
    })
}

pub(crate) fn grant_insert(c: &Conn, x: &Grant) -> Result<()> {
    c.exec(
        &format!(
            "INSERT INTO grants ({GRANT_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, \
             ?11, ?12)"
        ),
        p![
            &x.id,
            &x.origin,
            x.plan_id.as_ref(),
            x.repo.as_ref(),
            x.kinds.as_str(),
            &x.level,
            x.created_at,
            x.expires_at,
            x.revoked_at,
            x.cause_seq,
            x.lane.as_ref(),
            x.light.as_ref()
        ],
    )?;
    Ok(())
}

pub(crate) fn grant_get(c: &Conn, id: &str) -> Result<Option<Grant>> {
    c.query_one(
        &format!("SELECT {GRANT_COLS} FROM grants WHERE id = ?1"),
        p![id],
    )?
    .map(grant_row)
    .transpose()
}

/// S12, then the full rows (S12 leaves out three columns).
pub(crate) fn grants_live(c: &Conn, now: Ms) -> Result<Vec<Grant>> {
    let mut out = Vec::new();
    for mut r in c.query(S12_LIVE_GRANTS, p![now])? {
        let id = r.text(0)?;
        if let Some(g) = grant_get(c, &id)? {
            out.push(g);
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// Narrows a live grant: its kinds and its end. False when it is revoked already.
pub(crate) fn grant_narrow(c: &Conn, id: &str, kinds: &str, expires_at: Ms) -> Result<bool> {
    Ok(!c
        .query(
            "UPDATE grants SET kinds = ?2, expires_at = ?3 WHERE id = ?1 AND revoked_at IS NULL \
             RETURNING id",
            p![id, kinds, expires_at],
        )?
        .is_empty())
}

pub(crate) fn grant_revoke(c: &Conn, id: &str, now: Ms) -> Result<bool> {
    Ok(!c
        .query(
            "UPDATE grants SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL RETURNING id",
            p![id, now],
        )?
        .is_empty())
}

// ------------------------------------------------------------------ lit_holds

const HOLD_COLS: &str = "item_id, source, holder, reason, by_kind, by_id, made_at, cause_seq";

fn hold_row(mut r: Row) -> Result<LitHold> {
    Ok(LitHold {
        item_id: r.text(0)?,
        source: r.text(1)?,
        holder: r.text(2)?,
        reason: r.text(3)?,
        by_kind: r.text(4)?,
        by_id: r.text(5)?,
        made_at: r.i64(6)?,
        cause_seq: r.i64(7)?,
    })
}

/// The holds of one item, oldest first. The item is forced Lit while there is one.
pub(crate) fn lit_holds(c: &Conn, item_id: &str) -> Result<Vec<LitHold>> {
    c.query(
        &format!(
            "SELECT {HOLD_COLS} FROM lit_holds WHERE item_id = ?1 \
             ORDER BY cause_seq, source, holder"
        ),
        p![item_id],
    )?
    .into_iter()
    .map(hold_row)
    .collect()
}

/// Every hold, by item and then oldest first.
pub(crate) fn lit_holds_all(c: &Conn) -> Result<Vec<LitHold>> {
    c.query(
        &format!("SELECT {HOLD_COLS} FROM lit_holds ORDER BY item_id, cause_seq, source, holder"),
        &[],
    )?
    .into_iter()
    .map(hold_row)
    .collect()
}

/// Stores a hold in the place of the one with its item, source and holder, if there is one.
/// Whether a hold of `source` on the item ever named `head`: its `policy.tightened` event
/// says so, whether or not the hold is still there. Read through `events_by_item`.
pub(crate) fn lit_held_at_head(c: &Conn, item_id: &str, source: &str, head: &str) -> Result<bool> {
    Ok(c.query_one(
        "SELECT 1 FROM events
         WHERE item_id = ?1 AND kind = 'policy.tightened'
           AND json_extract(payload, '$.what') = 'lit'
           AND json_extract(payload, '$.source') = ?2
           AND json_extract(payload, '$.head') = ?3
         LIMIT 1",
        p![item_id, source, head],
    )?
    .is_some())
}

pub(crate) fn lit_hold_put(c: &Conn, x: &LitHold) -> Result<()> {
    c.exec(
        &format!(
            "INSERT OR REPLACE INTO lit_holds ({HOLD_COLS}) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
        ),
        p![
            &x.item_id,
            &x.source,
            &x.holder,
            &x.reason,
            &x.by_kind,
            &x.by_id,
            x.made_at,
            x.cause_seq
        ],
    )?;
    Ok(())
}

pub(crate) fn lit_hold_delete(c: &Conn, x: &LitHold) -> Result<()> {
    c.exec(
        "DELETE FROM lit_holds WHERE item_id = ?1 AND source = ?2 AND holder = ?3",
        p![&x.item_id, &x.source, &x.holder],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------- ledger

const LEDGER_COLS: &str = "session_id, day, model, input, output, cache_read, cache_write";

fn ledger_row(mut r: Row) -> Result<LedgerRow> {
    Ok(LedgerRow {
        session_id: r.text(0)?,
        day: r.i64(1)?,
        model: r.text(2)?,
        input: r.i64(3)?,
        output: r.i64(4)?,
        cache_read: r.i64(5)?,
        cache_write: r.i64(6)?,
    })
}

/// Every row of the ledger, by session, day and model.
pub(crate) fn ledger_all(c: &Conn) -> Result<Vec<LedgerRow>> {
    c.query(
        &format!("SELECT {LEDGER_COLS} FROM ledger ORDER BY session_id, day, model"),
        &[],
    )?
    .into_iter()
    .map(ledger_row)
    .collect()
}

/// Replaces every row of one session with `rows`.
pub(crate) fn ledger_put(c: &Conn, session_id: &str, rows: &[LedgerRow]) -> Result<()> {
    c.exec("DELETE FROM ledger WHERE session_id = ?1", p![session_id])?;
    for x in rows {
        c.exec(
            &format!("INSERT INTO ledger ({LEDGER_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"),
            p![
                session_id,
                x.day,
                &x.model,
                x.input,
                x.output,
                x.cache_read,
                x.cache_write
            ],
        )?;
    }
    Ok(())
}

const READ_COLS: &str = "session_id, status, why, files, read_at";

fn read_row(mut r: Row) -> Result<LedgerRead> {
    Ok(LedgerRead {
        session_id: r.text(0)?,
        status: r.text(1)?,
        why: r.opt_text(2)?,
        files: Json::stored(r.text(3)?),
        read_at: r.i64(4)?,
    })
}

/// How the last read of every session went, by session.
pub(crate) fn ledger_reads(c: &Conn) -> Result<Vec<LedgerRead>> {
    c.query(
        &format!("SELECT {READ_COLS} FROM ledger_reads ORDER BY session_id"),
        &[],
    )?
    .into_iter()
    .map(read_row)
    .collect()
}

pub(crate) fn ledger_read_put(c: &Conn, x: &LedgerRead) -> Result<()> {
    c.exec(
        &format!("INSERT OR REPLACE INTO ledger_reads ({READ_COLS}) VALUES (?1, ?2, ?3, ?4, ?5)"),
        p![
            &x.session_id,
            &x.status,
            x.why.as_deref(),
            x.files.as_str(),
            x.read_at
        ],
    )?;
    Ok(())
}

const SPEND_COLS: &str = "lane, day, until, micros, read_at";

/// The spend of one lane, if herdd wrote one.
pub(crate) fn lane_spend(c: &Conn, lane: &str) -> Result<Option<LaneSpend>> {
    c.query_one(
        &format!("SELECT {SPEND_COLS} FROM lane_spend WHERE lane = ?1"),
        p![lane],
    )?
    .map(|mut r| {
        Ok(LaneSpend {
            lane: r.text(0)?,
            day: r.i64(1)?,
            until: r.i64(2)?,
            micros: r.i64(3)?,
            read_at: r.i64(4)?,
        })
    })
    .transpose()
}

/// Replaces every lane's spend with `rows`.
pub(crate) fn lane_spend_put(c: &Conn, rows: &[LaneSpend]) -> Result<()> {
    c.exec("DELETE FROM lane_spend", &[])?;
    for x in rows {
        c.exec(
            &format!("INSERT INTO lane_spend ({SPEND_COLS}) VALUES (?1, ?2, ?3, ?4, ?5)"),
            p![&x.lane, x.day, x.until, x.micros, x.read_at],
        )?;
    }
    Ok(())
}

// --------------------------------------------------------------- policy_state

fn policy_row(mut r: Row) -> Result<PolicyValue> {
    Ok(PolicyValue {
        key: r.text(0)?,
        value: r.text(1)?,
        set_at: r.i64(2)?,
        cause_seq: r.i64(3)?,
    })
}

pub(crate) fn policy_get(c: &Conn, key: &str) -> Result<Option<PolicyValue>> {
    c.query_one(
        "SELECT key, value, set_at, cause_seq FROM policy_state WHERE key = ?1",
        p![key],
    )?
    .map(policy_row)
    .transpose()
}

pub(crate) fn policy_list(c: &Conn) -> Result<Vec<PolicyValue>> {
    c.query(
        "SELECT key, value, set_at, cause_seq FROM policy_state ORDER BY key",
        &[],
    )?
    .into_iter()
    .map(policy_row)
    .collect()
}

/// S15.
pub(crate) fn policy_set(c: &Conn, key: &str, value: &str, now: Ms, cause_seq: i64) -> Result<()> {
    c.exec(S15_SET_POLICY, p![key, value, now, cause_seq])?;
    Ok(())
}

/// Deletes a policy row; false when there was none.
pub(crate) fn policy_delete(c: &Conn, key: &str) -> Result<bool> {
    Ok(c.exec("DELETE FROM policy_state WHERE key = ?1", p![key])? > 0)
}

// ------------------------------------------------------------------- counters

/// S11. Returns the new count.
pub(crate) fn counter_bump(c: &Conn, name: &str, window_start: Ms, by: i64) -> Result<i64> {
    match c.query_one(S11_COUNT, p![name, window_start, by])? {
        Some(mut r) => r.i64(0),
        None => Err(Error::Engine {
            busy: false,
            message: "counter upsert returned no row".into(),
        }),
    }
}

/// The newest window of a counter and its count, if it has any row.
pub(crate) fn counter_latest(c: &Conn, name: &str) -> Result<Option<(Ms, i64)>> {
    match c.query_one(
        "SELECT window_start, n FROM counters WHERE name = ?1 ORDER BY window_start DESC LIMIT 1",
        p![name],
    )? {
        Some(mut r) => Ok(Some((r.i64(0)?, r.i64(1)?))),
        None => Ok(None),
    }
}

pub(crate) fn counter_get(c: &Conn, name: &str, window_start: Ms) -> Result<i64> {
    c.query_i64(
        "SELECT n FROM counters WHERE name = ?1 AND window_start = ?2",
        p![name, window_start],
    )
}

/// A counter's windows that start at or after `since`, oldest first, with their counts.
pub(crate) fn counter_windows(c: &Conn, name: &str, since: Ms) -> Result<Vec<(Ms, i64)>> {
    c.query(
        "SELECT window_start, n FROM counters WHERE name = ?1 AND window_start >= ?2 \
         ORDER BY window_start",
        p![name, since],
    )?
    .into_iter()
    .map(|mut r| Ok((r.i64(0)?, r.i64(1)?)))
    .collect()
}

pub(crate) fn counter_sum(c: &Conn, name: &str) -> Result<i64> {
    c.query_i64(
        "SELECT COALESCE(SUM(n), 0) FROM counters WHERE name = ?1",
        p![name],
    )
}

// ------------------------------------------------------------------ consumers

pub(crate) fn consumer_get(c: &Conn, name: &str) -> Result<Option<Consumer>> {
    match c.query_one(
        "SELECT name, epoch, seq, updated_at FROM consumers WHERE name = ?1",
        p![name],
    )? {
        Some(mut r) => Ok(Some(Consumer {
            name: r.text(0)?,
            epoch: r.text(1)?,
            seq: r.i64(2)?,
            updated_at: r.i64(3)?,
        })),
        None => Ok(None),
    }
}

/// S13.
pub(crate) fn consumer_save(c: &Conn, name: &str, epoch: &str, seq: i64, now: Ms) -> Result<()> {
    c.exec(S13_SAVE_CURSOR, p![name, epoch, seq, now])?;
    Ok(())
}

// --------------------------------------------------------------- verification

/// How many rows of one kind of problem are listed by name.
const LISTED: i64 = 5;

/// Checks that hold in every committed state of a store and break in a copy
/// that is not one transactional snapshot. Returns one line per problem.
///
/// The lines are exact: where only the first few rows are named, a line
/// with the full number follows. Two results are equal only when the two
/// databases break the rules in the same way.
pub(crate) fn snapshot_problems(c: &Conn) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let version = c.schema_version()?;
    if !(1..=SCHEMA_VERSION).contains(&version) {
        out.push(format!(
            "schema version {version}, expected 1 to {SCHEMA_VERSION}"
        ));
        return Ok(out);
    }
    let epoch = meta_get(c, META_DB_EPOCH)?;
    for key in [META_MACHINE_ID, META_DB_EPOCH] {
        match meta_get(c, key)? {
            Some(v) if ids::machine_id(&v).is_ok() => {}
            other => out.push(format!("meta.{key} is {other:?}")),
        }
    }

    // The event log has no hole: rows are only ever removed from the oldest
    // end (data.md R1a).
    let count = event_count(c)?;
    let min = event_min_seq(c)?;
    let max = event_max_seq(c)?;
    if count > 0 && count != max - min + 1 {
        out.push(format!(
            "events: {count} rows between seq {min} and {max}, expected {}",
            max - min + 1
        ));
    }
    let backwards = c.query_i64(
        "SELECT count(*) FROM events a JOIN events b ON b.seq = a.seq + 1 WHERE b.ts < a.ts",
        &[],
    )?;
    if backwards > 0 {
        out.push(format!(
            "events: time goes backwards at {backwards} place(s)"
        ));
    }

    // Every command has its events (data.md R1). A command older than the
    // oldest event kept may have lost its events to pruning; with an
    // unpruned log every command is checked.
    let floor = if min <= 1 {
        i64::MIN
    } else {
        event_ts(c, min)?.unwrap_or(i64::MIN)
    };
    let orphans = c.query(
        "SELECT id FROM commands
         WHERE created_at > ?1
           AND id NOT IN (SELECT cause FROM events WHERE cause IS NOT NULL)
         ORDER BY created_at, id
         LIMIT 5",
        p![floor],
    )?;
    let listed = orphans.len() as i64;
    for mut r in orphans {
        out.push(format!("command {} has no event", r.text(0)?));
    }
    if listed == LISTED {
        // The exact number, so that two lists of problems are equal only
        // when the problems are (a backup is compared with its source).
        let all = c.query_i64(
            "SELECT count(*) FROM commands
             WHERE created_at > ?1
               AND id NOT IN (SELECT cause FROM events WHERE cause IS NOT NULL)",
            p![floor],
        )?;
        if all > listed {
            out.push(format!("{all} commands have no event"));
        }
    }
    // The same for items and sessions: each is created with an event that
    // names it (item.created, session.started).
    for (what, table, column) in [
        ("item", "items", "item_id"),
        ("session", "sessions", "session_id"),
    ] {
        let from = format!(
            "FROM {table} WHERE created_at > ?1
               AND id NOT IN (SELECT {column} FROM events WHERE {column} IS NOT NULL)"
        );
        let rows = c.query(&format!("SELECT id {from} ORDER BY id LIMIT 5"), p![floor])?;
        let listed = rows.len() as i64;
        for mut r in rows {
            out.push(format!("{what} {} has no event", r.text(0)?));
        }
        if listed == LISTED {
            let all = c.query_i64(&format!("SELECT count(*) {from}"), p![floor])?;
            if all > listed {
                out.push(format!("{all} {what}s have no event"));
            }
        }
    }
    // And no event of a command's life is there without its command.
    let widows = c.query(
        "SELECT seq, cause FROM events
         WHERE kind IN ('cmd.decided', 'cmd.approved', 'cmd.started', 'cmd.finished')
           AND (cause IS NULL OR cause NOT IN (SELECT id FROM commands))
         ORDER BY seq
         LIMIT 5",
        &[],
    )?;
    let listed = widows.len() as i64;
    for mut r in widows {
        let seq = r.i64(0)?;
        let cause = r.opt_text(1)?.unwrap_or_default();
        out.push(format!(
            "event {seq} belongs to command {cause:?}, which is not stored"
        ));
    }
    if listed == LISTED {
        let all = c.query_i64(
            "SELECT count(*) FROM events
             WHERE kind IN ('cmd.decided', 'cmd.approved', 'cmd.started', 'cmd.finished')
               AND (cause IS NULL OR cause NOT IN (SELECT id FROM commands))",
            &[],
        )?;
        if all > listed {
            out.push(format!(
                "{all} events belong to commands that are not stored"
            ));
        }
    }

    // Rows that name the event that caused them never point past the head.
    for (what, sql) in [
        (
            "incidents.opened_seq",
            "SELECT count(*) FROM incidents WHERE opened_seq > ?1",
        ),
        (
            "incidents.closed_seq",
            "SELECT count(*) FROM incidents WHERE closed_seq > ?1",
        ),
        (
            "grants.cause_seq",
            "SELECT count(*) FROM grants WHERE cause_seq > ?1",
        ),
        (
            "policy_state.cause_seq",
            "SELECT count(*) FROM policy_state WHERE cause_seq > ?1",
        ),
        (
            "lit_holds.cause_seq",
            "SELECT count(*) FROM lit_holds WHERE cause_seq > ?1",
        ),
    ] {
        let n = c.query_i64(sql, p![max])?;
        if n > 0 {
            out.push(format!("{what} points past the newest event in {n} row(s)"));
        }
    }
    if let Some(epoch) = epoch {
        let n = c.query_i64(
            "SELECT count(*) FROM consumers WHERE epoch = ?1 AND seq > ?2",
            p![epoch, max],
        )?;
        if n > 0 {
            out.push(format!("{n} saved cursor(s) point past the newest event"));
        }
    }
    Ok(out)
}

/// Counts for reports and for tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub events: i64,
    pub commands: i64,
    pub items: i64,
    pub sessions: i64,
}

pub(crate) fn counts(c: &Conn) -> Result<Counts> {
    Ok(Counts {
        events: event_count(c)?,
        commands: c.query_i64("SELECT count(*) FROM commands", &[])?,
        items: c.query_i64("SELECT count(*) FROM items", &[])?,
        sessions: c.query_i64("SELECT count(*) FROM sessions", &[])?,
    })
}

/// How many events name `cause`. For tests of the transaction rule.
pub(crate) fn events_caused_by(c: &Conn, cause: &str) -> Result<i64> {
    c.query_i64("SELECT count(*) FROM events WHERE cause = ?1", p![cause])
}

// ------------------------------------------------------------- the board's session strip

/// The first seq whose event is at or after `ts`, or one past the newest when none is.
/// `seq` is the rowid and `ts` grows with it, so a binary search over the primary key finds it
/// in O(log n) reads, with no index on `ts` (a clock that stepped back by a moment only moves
/// the bound by the events of that moment).
pub(crate) fn event_seq_at(c: &Conn, ts: Ms) -> Result<i64> {
    let (mut lo, mut hi) = (event_min_seq(c)?, event_max_seq(c)? + 1);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let first = match c.query_one(
            "SELECT seq, ts FROM events WHERE seq >= ?1 ORDER BY seq LIMIT 1",
            p![mid],
        )? {
            Some(mut r) => Some((r.i64(0)?, r.i64(1)?)),
            None => None,
        };
        match first {
            Some((seq, at)) if at < ts => lo = seq + 1,
            _ => hi = mid,
        }
    }
    Ok(lo)
}

fn status_is_working(payload: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(payload)
        .is_ok_and(|v| v.get("status").and_then(|s| s.as_str()) == Some("working"))
}

/// A session's `session.status` events from seq `from` on, oldest first: when, and whether
/// it is `working`. Uses `events_by_session` (session, seq).
pub(crate) fn session_turns_from(c: &Conn, id: &str, from: i64) -> Result<Vec<(Ms, bool)>> {
    let mut out = Vec::new();
    for mut r in c.query(
        "SELECT ts, payload FROM events
         WHERE session_id = ?1 AND seq >= ?2 AND kind = 'session.status'
         ORDER BY seq",
        p![id, from],
    )? {
        out.push((r.i64(0)?, status_is_working(&r.text(1)?)));
    }
    Ok(out)
}

/// Whether a session's newest `session.status` event before seq `before` says `working`.
/// Uses `events_by_session`, newest first.
pub(crate) fn session_working_before(c: &Conn, id: &str, before: i64) -> Result<bool> {
    Ok(
        match c.query_one(
            "SELECT payload FROM events
         WHERE session_id = ?1 AND seq < ?2 AND kind = 'session.status'
         ORDER BY seq DESC
         LIMIT 1",
            p![id, before],
        )? {
            Some(mut r) => status_is_working(&r.text(0)?),
            None => false,
        },
    )
}

/// One command that types into or posts to a session: kind, actor kind, status, when it ended
/// (else when it was made) and its result.
pub(crate) type Typing = (String, String, String, Ms, Option<String>);

/// The commands that type into or post to one subject session, made at or after `since`.
/// Uses `commands_by_session` (session, kind, created_at).
pub(crate) fn session_typing_since(c: &Conn, id: &str, since: Ms) -> Result<Vec<Typing>> {
    let mut out = Vec::new();
    for mut r in c.query(
        "SELECT kind, actor_kind, status, coalesce(finished_at, created_at), result
         FROM commands
         WHERE session_id = ?1
           AND kind IN ('pane.reply', 'message.post', 'nudge.continue', 'nudge.report',
                        'nudge.ci', 'nudge.conflict', 'nudge.comments', 'session.wake')
           AND created_at >= ?2",
        p![id, since],
    )? {
        out.push((
            r.text(0)?,
            r.text(1)?,
            r.text(2)?,
            r.i64(3)?,
            r.opt_text(4)?,
        ));
    }
    Ok(out)
}
