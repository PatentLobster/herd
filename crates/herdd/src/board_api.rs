//! The board's read methods (api 0 additions): `sessions.list`,
//! `cmd.list`, `layout.get`, `ack.diff` and `pane.peek`. None of them changes state.
//!
//! Two of them touch herdr, and both keep the a8 rule (herd never reads a pane it did not
//! start): `layout.get` serves the geometry of the `session.snapshot` the observer reads
//! anyway, and `pane.peek` reads only the pane of a live session herd started and bound in
//! this herdr lifetime; any other pane answers `text: null` without asking herdr.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use herd_profile::{ack, diff};
use herd_protocol::kinds::{Ack, AckFile};
use herd_protocol::types::*;
use herd_protocol::{
    format_ms, CommandKind, CommandStatus, ErrorBody, ErrorCode, GuardMode, Ms, Role, SessionState,
};
use herd_store::model::{CommandFilter, SessionFilter, SessionMarks};
use serde_json::Value;

use crate::dispatch::herdr_text;
use crate::state::{lock, Shared};
use crate::wire::{self, store_error, to_value};
use crate::HerdrView;

/// `cmd.list`'s default and largest `limit`.
const CMD_LIST_DEFAULT: usize = 50;
const CMD_LIST_MAX: usize = 200;
/// `pane.peek`'s limits and cache life.
const PEEK_PANES_MAX: usize = 24;
const PEEK_LINES_MAX: u32 = 12;
/// One pane read alone, as the board's live view of a session reads it: up to a screen.
const PEEK_WATCH_LINES_MAX: u32 = 200;
const PEEK_CACHE_MS: i64 = 2_000;
/// The largest profile file `ack.diff` reads.
const ACK_READ_MAX: u64 = 8 * 1024 * 1024;

/// The pane id → "workspace › tab" labels of herdr's layout, when connected.
fn wheres(shared: &Shared) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Some(l) = connected_layout(shared) {
        for ws in &l.workspaces {
            let wl = if ws.label.is_empty() {
                &ws.id
            } else {
                &ws.label
            };
            for t in &ws.tabs {
                let tl = if t.label.is_empty() { &t.id } else { &t.label };
                for p in &t.panes {
                    out.insert(p.pane.clone(), format!("{wl} › {tl}"));
                }
            }
        }
    }
    out
}

fn connected_layout(shared: &Shared) -> Option<crate::HerdrLayout> {
    match shared.herdr_view() {
        HerdrView::Connected { .. } => shared.observer().and_then(|o| o.layout()),
        _ => None,
    }
}

/// The judge's answer a `session.judged` event holds, for the session panel.
fn judged_of(e: &herd_store::model::Event) -> WireJudged {
    let p = e.payload.to_value();
    WireJudged {
        verdict: p["verdict"].as_str().map(str::to_string),
        reason: p["reason"].as_str().unwrap_or_default().to_string(),
        error: p["error"].as_str().map(str::to_string),
        at: format_ms(e.ts),
    }
}

/// `sessions.list`, default `starting` and `live`.
pub(crate) async fn sessions_list(
    shared: &Shared,
    p: SessionsListParams,
) -> Result<Value, ErrorBody> {
    let mut states = Vec::new();
    for s in &p.states {
        states.push(SessionState::parse(s).map_err(ErrorBody::from)?);
    }
    if states.is_empty() {
        states = vec![SessionState::Starting, SessionState::Live];
    }
    let filter = SessionFilter {
        plan: p.plan.clone(),
        item: None,
        states,
    };
    let rows = shared
        .store
        .read(move |v| {
            let mut out = Vec::new();
            for s in v.sessions(&filter)? {
                // A managed row whose binding herd did not make names an agent of someone
                // else's (data.md section 5): the board says so.
                let restored =
                    s.role.is_some() && s.terminal_id.is_some() && !v.bound_by_herd(&s.id)?;
                let news = s.role.is_some()
                    && s.state == SessionState::Live
                    && v.first_news(&s.id)?.is_some();
                let turn = v.last_turn_at(&s.id)?;
                let judged = v.last_judged(&s.id)?.map(|e| judged_of(&e));
                // The session's guard, with what herd parked while it is held. One that
                // cannot be read shows as held, as the act check reads it.
                let guard = match v.guard(&s.id) {
                    Ok(Some(g)) if g.mode == GuardMode::Held => {
                        let n = v.parked(&s.id, g.since)?.len();
                        Some(g.wire(Some(u32::try_from(n).unwrap_or(u32::MAX))))
                    }
                    Ok(Some(g)) => Some(g.wire(None)),
                    Ok(None) => None,
                    Err(_) => Some(WireGuard {
                        mode: GuardMode::Held.as_str().to_string(),
                        ..WireGuard::default()
                    }),
                };
                out.push((s, restored, news, turn, guard, judged));
            }
            Ok::<_, herd_store::Error>(out)
        })
        .await
        .map_err(store_error)?;
    let wheres = wheres(shared);
    let profile = shared.profile();
    // The act check's answers the board's buttons follow: Open pane for every
    // row (the owner may focus a pane herd did not start), and the reasons a Reply, a
    // Wake or a Restart would be refused that the row does not show.
    let offers = match shared.executor() {
        Some(exec) => {
            exec.offers(rows.iter().map(|(s, ..)| s.clone()).collect())
                .await
        }
        None => Default::default(),
    };
    let sessions = rows
        .iter()
        .map(|(s, restored, news, turn, guard, judged)| {
            let resume = s.harness_session_id.as_ref().and_then(|hs| {
                let m = profile.manifests.get(&s.harness)?;
                m.resume_line(&herd_profile::harness::Vars {
                    harness_session: Some(hs.clone()),
                    harness_session_path: s.harness_session_path.clone(),
                    name: s.name.clone(),
                    herd_session: Some(s.id.clone()),
                    model: s.model.clone(),
                    ..Default::default()
                })
            });
            let where_ = s.pane_id.as_ref().and_then(|p| wheres.get(p).cloned());
            let mut w = wire::session_full(s, *restored, *news, where_, resume);
            w.last_turn_at = turn.map(format_ms);
            w.guard = guard.clone();
            w.judged = judged.clone();
            if let Some(o) = offers.get(&s.id) {
                w.focusable = Some(o.focusable);
                w.unavailable = o.unavailable.clone();
                w.delivery = o.delivery.clone();
                if let Some(why) = &o.focus_refused {
                    w.unavailable.insert("pane.focus".into(), why.clone());
                }
            }
            // A live agent herd did not start: what `session.adopt` may make it, and
            // `no_name` while herdr lists it without a name (herd types only into agents
            // it finds by name).
            if let (None, SessionState::Live, Some(pane), Some(terminal)) =
                (&s.role, s.state, &s.pane_id, &s.terminal_id)
            {
                let roles = [Role::Planner, Role::Worker, Role::Desk];
                let m = profile.manifests.get(&s.harness);
                w.adopt_roles = Some(
                    roles
                        .iter()
                        .filter(|r| m.is_some_and(|m| m.roles.contains(r)))
                        .map(|r| r.as_str().to_string())
                        .collect(),
                );
                let agent = shared.observer().and_then(|o| o.pane_agent(pane, terminal));
                let name = match agent {
                    Some(a) => a.name,
                    None => s.name.clone(),
                };
                if name.is_none() {
                    w.unavailable
                        .insert(CommandKind::SessionAdopt.as_str().into(), "no_name".into());
                }
            }
            w
        })
        .collect();
    Ok(to_value(&SessionsListResult { sessions }))
}

fn kind_matches(patterns: &[String], kind: &str) -> bool {
    patterns.is_empty()
        || patterns.iter().any(|p| match p.strip_suffix(".*") {
            Some(prefix) => kind.starts_with(prefix) && kind[prefix.len()..].starts_with('.'),
            None => p == kind,
        })
}

/// `cmd.list`, newest first.
pub(crate) async fn cmd_list(shared: &Shared, p: CmdListParams) -> Result<Value, ErrorBody> {
    let limit = match p.limit {
        None => CMD_LIST_DEFAULT,
        Some(n) if (1..=CMD_LIST_MAX).contains(&n) => n,
        Some(_) => {
            return Err(ErrorBody::bad_param(
                "limit",
                format!("limit is 1 to {CMD_LIST_MAX}"),
            ))
        }
    };
    let mut statuses = Vec::new();
    for s in &p.statuses {
        statuses.push(CommandStatus::parse(s).map_err(ErrorBody::from)?);
    }
    for k in &p.kinds {
        let exact = k.strip_suffix(".*").is_none();
        if exact && CommandKind::parse(k).is_err() {
            return Err(ErrorBody::bad_param(
                "kinds",
                format!("unknown kind {k}: give a kind or a prefix ending in .*"),
            ));
        }
    }
    let filter = CommandFilter {
        item: p.item.clone(),
        statuses,
        ..CommandFilter::default()
    };
    let mut rows = shared
        .store
        .read(move |v| v.commands(&filter))
        .await
        .map_err(store_error)?;
    rows.retain(|c| {
        p.session
            .as_ref()
            .is_none_or(|s| c.session_id.as_deref() == Some(s.as_str()))
            && kind_matches(&p.kinds, &c.kind)
    });
    rows.sort_by(|a, b| (b.created_at, &b.id).cmp(&(a.created_at, &a.id)));
    let more = rows.len() > limit;
    rows.truncate(limit);
    Ok(to_value(&CmdListResult {
        commands: rows.iter().map(wire::command).collect(),
        more,
    }))
}

/// `layout.get`. Each pane is joined to the live (or starting) session row bound to it.
pub(crate) async fn layout_get(shared: &Shared) -> Result<Value, ErrorBody> {
    let herdr = herdr_text(shared.herdr_view()).to_string();
    let Some(mut l) = connected_layout(shared) else {
        return Ok(to_value(&LayoutResult {
            herdr,
            at: None,
            workspaces: Vec::new(),
        }));
    };
    // The owner can split, open or close panes without a lifecycle event: an old snapshot
    // is read again (`session.snapshot`, a listing call), waiting at most a second for it.
    if shared.now() - l.at > shared.timings.layout_fresh.as_millis() as i64 {
        if let Some(o) = shared.observer() {
            o.resync();
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
            while tokio::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                if let Some(fresh) = connected_layout(shared).filter(|f| f.at > l.at) {
                    l = fresh;
                    break;
                }
            }
        }
    }
    let rows = shared
        .store
        .read(|v| {
            v.sessions(&SessionFilter {
                states: vec![SessionState::Starting, SessionState::Live],
                ..SessionFilter::default()
            })
        })
        .await
        .map_err(store_error)?;
    let mut by_pane: HashMap<&str, &herd_store::model::Session> = HashMap::new();
    for s in &rows {
        let Some(p) = s.pane_id.as_deref() else {
            continue;
        };
        // A live row wins over a starting one; of two, the one bound last.
        let better = match by_pane.get(p) {
            None => true,
            Some(o) => {
                (s.state == SessionState::Live, s.bound_at)
                    > (o.state == SessionState::Live, o.bound_at)
            }
        };
        if better {
            by_pane.insert(p, s);
        }
    }
    for ws in &mut l.workspaces {
        for t in &mut ws.tabs {
            for p in &mut t.panes {
                p.session = by_pane.get(p.pane.as_str()).map(|s| s.id.clone());
            }
        }
    }
    Ok(to_value(&LayoutResult {
        herdr,
        at: Some(format_ms(l.at)),
        workspaces: l.workspaces,
    }))
}

/// `path` stays under `root` once symbolic links are resolved. A path that does not exist is
/// judged by its nearest existing parent.
fn contained(root: &Path, path: &Path) -> bool {
    let Ok(root) = std::fs::canonicalize(root) else {
        // No such directory yet (no acknowledged copy at all): nothing to read there.
        return true;
    };
    let mut p: PathBuf = path.to_path_buf();
    loop {
        if let Ok(c) = std::fs::canonicalize(&p) {
            return c.starts_with(&root);
        }
        if !p.pop() {
            return false;
        }
    }
}

pub(crate) fn read_file(root: &Path, rel: &str) -> Result<Option<Vec<u8>>, String> {
    let path = root.join(rel);
    if !contained(root, &path) {
        return Err(format!("{rel} leads outside {}", root.display()));
    }
    match std::fs::metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{rel}: {e}")),
        Ok(m) if !m.is_file() => return Err(format!("{rel} is not a file")),
        Ok(m) if m.len() > ACK_READ_MAX => return Err(format!("{rel} is larger than 8 MiB")),
        Ok(_) => {}
    }
    std::fs::read(&path)
        .map(Some)
        .map_err(|e| format!("{rel}: {e}"))
}

/// One file of `ack.diff`: its name comes from the stored command only, and it must be a
/// profile file name (relative, no `.` or `..` parts) that stays under `profile/` and
/// `state/acked/`.
fn ack_file(home: &herd_protocol::Home, f: &AckFile) -> AckDiffFile {
    let mut out = AckDiffFile {
        file: f.file.clone(),
        listed_hash: f.content_hash.clone(),
        live_hash: ack::ABSENT.to_string(),
        class: if f.file == "policy.toml" {
            "direction"
        } else {
            "guarded"
        }
        .to_string(),
        ..AckDiffFile::default()
    };
    if !ack::is_profile_file(&f.file) {
        out.error = Some(format!("{} is not a profile file", f.file));
        return out;
    }
    let live = match read_file(&home.profile_dir(), &f.file) {
        Ok(b) => b,
        Err(e) => {
            out.error = Some(e);
            return out;
        }
    };
    let acked = match read_file(&home.acked_dir(), &f.file) {
        Ok(b) => b,
        Err(e) => {
            out.error = Some(e);
            return out;
        }
    };
    out.live_hash = live
        .as_deref()
        .map(ack::content_hash)
        .unwrap_or_else(|| ack::ABSENT.to_string());
    out.acked_hash = acked.as_deref().map(ack::content_hash);
    out.matches = out.live_hash == f.content_hash;
    let live_text = live.as_deref().map(String::from_utf8_lossy);
    let acked_text = acked.as_deref().map(String::from_utf8_lossy);
    out.summary = diff::summary(&f.file, acked_text.as_deref(), live_text.as_deref());
    if f.file == "rules.toml" {
        if let Some(t) = &live_text {
            out.argv = diff::command_rules(t)
                .into_iter()
                .map(|(rule, argv)| RuleArgv { rule, argv })
                .collect();
        }
    }
    let size = |b: &Option<Vec<u8>>| b.as_ref().map_or(0, Vec::len);
    if size(&live) > diff::DIFF_CAP || size(&acked) > diff::DIFF_CAP {
        out.error = Some("the file is larger than 256 KiB: no diff is shown".into());
        return out;
    }
    let old_name = if acked.is_some() {
        format!("acked/{}", f.file)
    } else {
        "/dev/null".to_string()
    };
    let new_name = if live.is_some() {
        format!("profile/{}", f.file)
    } else {
        "/dev/null".to_string()
    };
    let (d, cut) = diff::unified(
        acked_text.as_deref().unwrap_or(""),
        live_text.as_deref().unwrap_or(""),
        &old_name,
        &new_name,
    );
    out.diff = Some(d);
    out.diff_truncated = cut;
    out
}

/// The files a stored ack lists, read without the param checks so that a name the checks
/// would refuse is shown with its error instead of hiding the other files.
pub(crate) fn listed_files(params: &Value) -> Vec<AckFile> {
    if let Ok(a) = serde_json::from_value::<Ack>(params.clone()) {
        if a.files.iter().all(|f| ack::is_profile_file(&f.file)) {
            return a.files;
        }
    }
    let one = |v: &Value| AckFile {
        file: v["file"].as_str().unwrap_or_default().to_string(),
        content_hash: v["content_hash"].as_str().unwrap_or_default().to_string(),
    };
    match params.get("files").and_then(Value::as_array) {
        Some(list) => list.iter().map(one).collect(),
        None if params.get("file").is_some() => vec![one(params)],
        None => Vec::new(),
    }
}

/// `ack.diff {id}`. Any file with `matches: false` means approving installs nothing new
/// for it: herdd withdraws that ack and files a new one.
pub(crate) async fn ack_diff(shared: &Shared, p: AckDiffParams) -> Result<Value, ErrorBody> {
    let id = p.id.clone();
    let c = shared
        .store
        .read(move |v| v.command(&id))
        .await
        .map_err(store_error)?
        .ok_or_else(|| {
            ErrorBody::new(ErrorCode::NotFound, format!("no command {}", p.id))
                .detail("command", p.id.clone())
        })?;
    if c.kind != CommandKind::Ack.as_str() {
        return Err(ErrorBody::bad_param(
            "id",
            format!("command {} is a {}, not an ack", c.id, c.kind),
        ));
    }
    let files = listed_files(&c.params.to_value());
    let home = shared.home.clone();
    let files = tokio::task::spawn_blocking(move || {
        files.iter().map(|f| ack_file(&home, f)).collect::<Vec<_>>()
    })
    .await
    .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))?;
    Ok(to_value(&AckDiffResult {
        id: c.id.clone(),
        status: c.status.as_str().to_string(),
        matches: !files.is_empty() && files.iter().all(|f| f.matches && f.error.is_none()),
        files,
    }))
}

/// Terminal escapes and control characters out (herdr strips SGR already; this also drops
/// cursor moves, OSC titles and stray controls), `\n` and `\t` kept.
pub(crate) fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\u{1b}' => match it.next() {
                Some('[') => {
                    for d in it.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&d) {
                            break;
                        }
                    }
                }
                Some(']') | Some('P') | Some('_') | Some('^') => {
                    while let Some(d) = it.next() {
                        if d == '\u{7}' {
                            break;
                        }
                        if d == '\u{1b}' && it.peek() == Some(&'\\') {
                            it.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// The last `n` lines, trailing blank lines dropped.
pub(crate) fn tail(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().map(str::trim_end).collect();
    let end = lines
        .iter()
        .rposition(|l| !l.is_empty())
        .map_or(0, |i| i + 1);
    lines[end.saturating_sub(n)..end].join("\n")
}

/// `pane.peek`. Only a pane of a live session herd started (it has a role) and bound in
/// this herdr lifetime (`bound_by_herd`, bound since the current connection or to a terminal
/// herdr has listed since, so a herdd restart keeps it) is read; any other pane answers
/// `text: null` and herdr is not asked about it.
pub(crate) async fn pane_peek(shared: &Arc<Shared>, p: PanePeekParams) -> Result<Value, ErrorBody> {
    if p.panes.is_empty() || p.panes.len() > PEEK_PANES_MAX {
        return Err(ErrorBody::bad_param(
            "panes",
            format!("give 1 to {PEEK_PANES_MAX} panes"),
        ));
    }
    // One pane may be read at up to a screen (the board's live view); several at a few lines.
    let max = match p.panes.len() {
        1 => PEEK_WATCH_LINES_MAX,
        _ => PEEK_LINES_MAX,
    };
    let lines = match p.lines {
        None => PEEK_LINES_MAX,
        Some(n) if (1..=max).contains(&n) => n,
        Some(_) => {
            return Err(ErrorBody::bad_param(
                "lines",
                format!(
                    "lines is 1 to {PEEK_LINES_MAX}, or to {PEEK_WATCH_LINES_MAX} for one pane"
                ),
            ))
        }
    };
    let observer = match shared.herdr_view() {
        HerdrView::Connected { .. } => shared.observer().cloned(),
        _ => None,
    };
    let since = observer.as_ref().and_then(|o| o.connected_since());
    let terminals = observer.as_ref().map(|o| o.terminals()).unwrap_or_default();
    let panes = p.panes.clone();
    let owned: Vec<Option<String>> = match since {
        None => vec![None; panes.len()],
        Some(since) => shared
            .store
            .read(move |v| {
                let this_lifetime = |s: &herd_store::model::Session| {
                    s.bound_at.is_some_and(|b| b >= since)
                        || s.terminal_id
                            .as_ref()
                            .is_some_and(|t| terminals.contains(t))
                };
                let mut out = Vec::new();
                for pane in &panes {
                    let s = match v.live_session_by_pane(pane)? {
                        Some(s) if s.role.is_some() && this_lifetime(&s) => s,
                        _ => {
                            out.push(None);
                            continue;
                        }
                    };
                    out.push(v.bound_by_herd(&s.id)?.then_some(s.id));
                }
                Ok::<_, herd_store::Error>(out)
            })
            .await
            .map_err(store_error)?,
    };
    let now = shared.now();
    let mut answers: Vec<PanePeek> = Vec::with_capacity(p.panes.len());
    let mut reads = Vec::new();
    {
        let mut cache = lock(&shared.peeks);
        cache.retain(|_, (at, _)| now - *at < PEEK_CACHE_MS);
        for (i, pane) in p.panes.iter().enumerate() {
            let session = owned[i].clone();
            let mut text = None;
            if let (Some(sid), Some(o)) = (&session, &observer) {
                let key = (pane.clone(), sid.clone(), lines);
                match cache.get(&key) {
                    Some((_, t)) => text = t.clone(),
                    None => reads.push((i, key, o.peek(pane, lines))),
                }
            }
            answers.push(PanePeek {
                pane: pane.clone(),
                session,
                text,
            });
        }
    }
    let handles: Vec<_> = reads
        .into_iter()
        .map(|(i, key, fut)| (i, key, tokio::spawn(fut)))
        .collect();
    for (i, key, h) in handles {
        let text = h
            .await
            .ok()
            .flatten()
            .map(|t| tail(&strip_ansi(&t), lines as usize));
        lock(&shared.peeks).insert(key, (now, text.clone()));
        answers[i].text = text;
    }
    Ok(to_value(&PanePeekResult { panes: answers }))
}

/// Board v2's session strips (`sessions.timeline`): six hours in five-minute buckets.
const TIMELINE_BUCKET_MS: Ms = 300_000;
const TIMELINE_BUCKETS: u32 = 72;
const TIMELINE_SESSIONS_MAX: usize = 200;

/// `sessions.timeline`: each session's last six hours as board v2's strip draws it, in
/// five-minute buckets ending with the one that holds now (so a refresh within a bucket draws
/// the same strip): the owner's replies and messages, the buckets in which it was working,
/// and herd's nudges and wakes that were typed. Read from the store's indexes
/// ([`herd_store::View::session_marks`]), never by paging the event log.
pub(crate) async fn sessions_timeline(
    shared: &Shared,
    p: SessionsTimelineParams,
) -> Result<Value, ErrorBody> {
    if p.sessions.len() > TIMELINE_SESSIONS_MAX {
        return Err(ErrorBody::bad_param(
            "sessions",
            format!("give at most {TIMELINE_SESSIONS_MAX} sessions"),
        ));
    }
    for s in &p.sessions {
        if herd_protocol::ids::session_id(s).is_err() {
            return Err(ErrorBody::bad_param(
                "sessions",
                format!("{s} is not a session id"),
            ));
        }
    }
    let now = shared.now();
    let until = (now.div_euclid(TIMELINE_BUCKET_MS) + 1) * TIMELINE_BUCKET_MS;
    let since = until - TIMELINE_BUCKET_MS * Ms::from(TIMELINE_BUCKETS);
    let wanted = p.sessions.clone();
    let marks = shared
        .store
        .read(move |v| {
            let ids = if wanted.is_empty() {
                let filter = SessionFilter {
                    plan: None,
                    item: None,
                    states: vec![SessionState::Starting, SessionState::Live],
                };
                v.sessions(&filter)?.into_iter().map(|s| s.id).collect()
            } else {
                wanted
            };
            v.session_marks(&ids, since)
        })
        .await
        .map_err(store_error)?;
    let sessions = marks
        .iter()
        .map(|m| strip(m, since, TIMELINE_BUCKET_MS, TIMELINE_BUCKETS, now))
        .collect();
    Ok(to_value(&SessionsTimelineResult {
        since: format_ms(since),
        until: format_ms(until),
        bucket_s: (TIMELINE_BUCKET_MS / 1000) as u32,
        buckets: TIMELINE_BUCKETS,
        sessions,
    }))
}

/// One session's strip: the buckets of `bucket` ms from `since` (`n` of them, 0 the oldest)
/// that hold a mark of each kind. A turn marks every bucket it overlaps; one still running
/// runs to `now`.
fn strip(m: &SessionMarks, since: Ms, bucket: Ms, n: u32, now: Ms) -> TimelineRow {
    let last = Ms::from(n) - 1;
    let idx = |t: Ms| (t - since).div_euclid(bucket).clamp(0, last) as u32;
    let inside = |t: &Ms| *t >= since && *t < since + bucket * Ms::from(n);
    let points = |ts: &[Ms]| {
        let mut v: Vec<u32> = ts.iter().filter(|t| inside(t)).map(|&t| idx(t)).collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let mut agent = std::collections::BTreeSet::new();
    let mut span = |a: Ms, b: Ms| {
        // [a, b): its first and last moment; an empty turn marks the bucket it is in.
        let (a, b) = (a.max(since), b.max(a.max(since) + 1));
        if b <= since || a >= since + bucket * Ms::from(n) {
            return;
        }
        agent.extend(idx(a)..=idx(b - 1));
    };
    let mut from = m.working_at_start.then_some(since);
    for &(t, working) in &m.turns {
        match (from, working) {
            (Some(a), false) => {
                span(a, t);
                from = None;
            }
            (None, true) => from = Some(t),
            _ => {}
        }
    }
    if let Some(a) = from {
        span(a, now.max(a));
    }
    TimelineRow {
        session: m.session.clone(),
        owner: points(&m.owner),
        agent: agent.into_iter().collect(),
        nudge: points(&m.nudges),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strip_marks_the_buckets_of_turns_replies_and_nudges() {
        const B: Ms = 300_000;
        const M: Ms = 60_000;
        let since = 1_000 * B;
        let marks = |start: bool, turns: Vec<(Ms, bool)>| SessionMarks {
            session: "s_x".into(),
            working_at_start: start,
            turns,
            owner: vec![since, since + B - 1, since + B, since + 7 * B + 2 * M],
            nudges: vec![since + 30 * M, since + 30 * M + 1, since - 1],
        };
        // Working from before the strip to 12 minutes in, one minute an hour in, and a turn
        // still running in the last bucket: each turn marks every bucket it overlaps.
        let m = marks(
            true,
            vec![
                (since + 12 * M, false),
                (since + 60 * M, true),
                (since + 61 * M, false),
                (since + 355 * M, true),
            ],
        );
        let r = strip(&m, since, B, 72, since + 357 * M);
        assert_eq!(r.agent, vec![0, 1, 2, 12, 71]);
        assert_eq!(r.owner, vec![0, 1, 7], "one mark per bucket, in order");
        assert_eq!(r.nudge, vec![6], "a nudge before the strip is not on it");
        assert_eq!(r.session, "s_x");
        // A turn that ends on a bucket's edge does not reach the next bucket; an empty one
        // marks its own; a status repeated changes nothing.
        let m = marks(
            false,
            vec![
                (since + 5 * M, true),
                (since + 10 * M, false),
                (since + 20 * M, true),
                (since + 20 * M, false),
                (since + 30 * M, false),
                (since + 40 * M, true),
                (since + 41 * M, true),
                (since + 46 * M, false),
            ],
        );
        assert_eq!(
            strip(&m, since, B, 72, since + 50 * M).agent,
            vec![1, 4, 8, 9]
        );
        // Resting all along: no agent mark; a clock behind the last change marks its bucket.
        assert!(strip(&marks(false, vec![]), since, B, 72, since + 3 * B)
            .agent
            .is_empty());
        let m = marks(false, vec![(since + 71 * B + M, true)]);
        assert_eq!(strip(&m, since, B, 72, since).agent, vec![71]);
    }

    #[test]
    fn escapes_and_controls_are_stripped_and_the_tail_kept() {
        let raw = "\u{1b}[1;32mok\u{1b}[0m\r\n\u{1b}]0;title\u{7}line two\u{8}\n\n  \n";
        assert_eq!(strip_ansi(raw), "ok\nline two\n\n  \n");
        assert_eq!(tail(&strip_ansi(raw), 1), "line two");
        assert_eq!(tail("a\nb\nc\n", 2), "b\nc");
        assert_eq!(tail("", 3), "");
    }

    #[test]
    fn kind_patterns_match_exactly_or_by_prefix() {
        let k = |p: &[&str], kind: &str| {
            kind_matches(&p.iter().map(|s| s.to_string()).collect::<Vec<_>>(), kind)
        };
        assert!(k(&[], "session.close"));
        assert!(k(&["session.*"], "session.close"));
        assert!(!k(&["session.*"], "sessions.x"));
        assert!(k(&["ack"], "ack"));
        assert!(!k(&["ack"], "ack.x"));
    }
}
