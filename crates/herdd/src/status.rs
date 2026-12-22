//! The generated status file of a plan (profile.md sections 1 and 2, P7; data.md section 6:
//! "any change to a plan's items: the plan's status file is rewritten, a projection, not a
//! command"). herd's view of the plan, in Markdown the owner reads in the notes app: its
//! items with their states, workers, verdicts and dependencies, what herd could not map from
//! the notes, and every report filed for its items (`herd report` stores a report in the
//! database and renders it here; the note is never touched, cli.md section 3).
//!
//! Written only:
//! - for a plan whose source folder lies in a `[[plans]]` source, to `status_file` inside the
//!   plan folder (`{plan}` is the folder's name), or under `state/generated/plans/` when
//!   `status_file` is empty;
//! - under a `paths.write_roots` entry or `state/generated/` (resolved, so a symbolic link
//!   cannot lead out), refused otherwise with one notice;
//! - to a file that does not exist or starts with herd's generated header for this machine
//!   and profile, never another file, never a symbolic link;
//! - by a temporary file in the same folder, renamed over the target, and only when the text
//!   changed; each write appends `file.written`.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use herd_profile::files::ProfileToml;
use herd_protocol::{format_ms, EventKind, ItemState, Ms, SourceKind};
use herd_store::model::{
    EventDraft, Item, ItemFilter, Origin, Plan, Report, Session, SessionFilter, Subject,
};
use herd_store::View;
use serde_json::Value;

use crate::plan_source::Scanner;
use crate::state::Shared;

/// How every status file herd writes starts; a file starting so is never read as a note.
pub(crate) const HEADER_PREFIX: &str = "<!-- herd generated file";

/// The first line of a status file: it names the machine and the profile, so another
/// machine's file is never overwritten (P7).
pub(crate) fn header(machine: &str, profile: &str) -> String {
    let profile = profile.replace("--", "- -");
    format!(
        "{HEADER_PREFIX} (machine {machine}, profile {profile}): herd rewrites it whenever the plan changes. Edit the plan's notes, not this file. -->"
    )
}

/// What the status pass remembers.
#[derive(Default)]
pub(crate) struct Written {
    /// Render again on the next pass, whatever the store did.
    pub(crate) dirty: bool,
    /// The store head of the last pass.
    head: Option<String>,
    /// The text last written (or found in place) per file.
    texts: HashMap<PathBuf, String>,
}

// ------------------------------------------------------------------------ reading

/// One item as its status file shows it.
#[derive(Clone, Debug)]
pub(crate) struct ItemStatus {
    pub(crate) item: Item,
    /// Its edges: the item it waits for and that item's state.
    pub(crate) deps: Vec<(String, Option<ItemState>)>,
    /// Its latest worker session.
    pub(crate) worker: Option<Session>,
    /// Its reports, oldest first, with the name of the session that filed each.
    pub(crate) reports: Vec<(Report, Option<String>)>,
}

/// Everything one status file shows, read in one snapshot.
#[derive(Clone, Debug)]
pub(crate) struct PlanStatus {
    pub(crate) plan: Plan,
    pub(crate) planner: Option<Session>,
    pub(crate) items: Vec<ItemStatus>,
}

/// Reads one plan's status.
pub(crate) fn collect(v: &View<'_>, plan: Plan) -> herd_store::Result<PlanStatus> {
    let items = v.items(&ItemFilter {
        plan: Some(plan.id.clone()),
        states: Vec::new(),
    })?;
    let sessions = v.sessions(&SessionFilter {
        plan: Some(plan.id.clone()),
        ..SessionFilter::default()
    })?;
    let mut names: HashMap<String, String> = sessions
        .iter()
        .map(|s| (s.id.clone(), s.name.clone().unwrap_or_else(|| s.id.clone())))
        .collect();
    let planner = match &plan.planner_session_id {
        Some(id) => v.session(id)?,
        None => None,
    };
    let mut out = Vec::new();
    for item in items {
        let mut deps = Vec::new();
        for d in v.deps(&item.id)? {
            let state = v.item(&d.depends_on)?.map(|i| i.state);
            deps.push((d.depends_on, state));
        }
        let worker = sessions
            .iter()
            .filter(|s| {
                s.item_id.as_deref() == Some(item.id.as_str())
                    && s.role.as_deref() == Some("worker")
            })
            .max_by_key(|s| s.created_at)
            .cloned();
        let mut reports = Vec::new();
        for r in v.reports(&item.id)? {
            let name = match &r.session_id {
                Some(sid) => match names.get(sid) {
                    Some(n) => Some(n.clone()),
                    None => {
                        let n = v
                            .session(sid)?
                            .map(|s| s.name.unwrap_or(s.id))
                            .unwrap_or_else(|| sid.clone());
                        names.insert(sid.clone(), n.clone());
                        Some(n)
                    }
                },
                None => None,
            };
            reports.push((r, name));
        }
        reports.sort_by_key(|(r, _)| (r.created_at, r.id));
        out.push(ItemStatus {
            item,
            deps,
            worker,
            reports,
        });
    }
    out.sort_by_key(|a| natural(&a.item.key));
    Ok(PlanStatus {
        plan,
        planner,
        items: out,
    })
}

/// A sort key that puts `2` before `10` and `2a` after `2`.
fn natural(key: &str) -> (u64, String) {
    let digits: String = key.chars().take_while(char::is_ascii_digit).collect();
    let n = digits.parse().unwrap_or(u64::MAX);
    (n, key[digits.len()..].to_ascii_lowercase())
}

// ---------------------------------------------------------------------- rendering

fn when(ms: Ms) -> String {
    let s = format_ms(ms);
    format!("{} {} UTC", &s[..10], &s[11..16])
}

/// One table cell: no pipe, no line break.
fn cell(s: &str) -> String {
    s.replace(['\n', '\r'], " ")
        .replace('|', "\\|")
        .trim()
        .to_string()
}

fn session_line(s: &Session) -> String {
    let name = s.name.clone().unwrap_or_else(|| s.id.clone());
    let mut t = format!("{name}, {}", s.state);
    if s.status == herd_protocol::SessionStatus::Blocked {
        t.push_str(", blocked");
        if let Some(k) = s.blocked_kind {
            t.push_str(&format!(" ({k})"));
        }
    }
    t
}

fn extra_str(item: &Item, key: &str) -> Option<String> {
    match item.extra.to_value() {
        Value::Object(m) => m.get(key).and_then(Value::as_str).map(str::to_string),
        _ => None,
    }
}

fn extra_list(item: &Item, key: &str) -> Vec<String> {
    match item.extra.to_value() {
        Value::Object(m) => m
            .get(key)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// The time of the newest change the file shows.
fn as_of(s: &PlanStatus) -> Ms {
    let mut t = s.plan.updated_at;
    let mut see = |m: Option<Ms>| {
        if let Some(m) = m {
            t = t.max(m);
        }
    };
    if let Some(p) = &s.planner {
        see(Some(p.created_at));
        see(p.ended_at);
        see(p.bound_at);
    }
    for i in &s.items {
        see(Some(i.item.updated_at));
        if let Some(w) = &i.worker {
            see(Some(w.created_at));
            see(w.ended_at);
            see(w.bound_at);
            if w.status == herd_protocol::SessionStatus::Blocked {
                see(w.status_at);
            }
        }
        for (r, _) in &i.reports {
            see(Some(r.created_at));
        }
    }
    t
}

/// The status file's text. Deterministic: the same rows give the same text, so herd writes
/// only when something it shows changed.
pub(crate) fn render(s: &PlanStatus, header: &str, unmapped: &[String]) -> String {
    let mut o = String::new();
    o.push_str(header);
    o.push_str("\n\n");
    o.push_str(&format!("# {}: status\n\n", s.plan.title.trim()));
    let mut counts: Vec<String> = Vec::new();
    for st in [
        ItemState::Todo,
        ItemState::Running,
        ItemState::Draft,
        ItemState::Blocked,
        ItemState::Ready,
        ItemState::Done,
        ItemState::Closed,
    ] {
        let n = s.items.iter().filter(|i| i.item.state == st).count();
        if n > 0 {
            counts.push(format!("{n} {st}"));
        }
    }
    let n = s.items.len();
    o.push_str(&format!(
        "Plan `{}`, {n} item{}{}{}. As of {}.\n",
        s.plan.id,
        if n == 1 { "" } else { "s" },
        if counts.is_empty() { "" } else { ": " },
        counts.join(", "),
        when(as_of(s))
    ));
    if let Some(p) = &s.planner {
        o.push_str(&format!("\nPlanner: {}.\n", session_line(p)));
    }
    if !s.items.is_empty() {
        o.push_str("\n| Item | Title | State | Repo | PR | Worker | Verdict |\n");
        o.push_str("| --- | --- | --- | --- | --- | --- | --- |\n");
        for i in &s.items {
            let it = &i.item;
            let key = match (&it.note_path, extra_str(it, "note_lost")) {
                (Some(np), None) => {
                    let stem = Path::new(np)
                        .file_stem()
                        .map(|x| x.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    format!("[[{}\\|{}]]", cell(&stem), cell(&it.key))
                }
                _ => cell(&it.key),
            };
            let state = match it.blocked_from {
                Some(f) if it.state == ItemState::Blocked => format!("blocked (from {f})"),
                _ => it.state.to_string(),
            };
            let pr = it.pr_number.map(|n| format!("#{n}")).unwrap_or_default();
            let worker = i.worker.as_ref().map(session_line).unwrap_or_default();
            let verdict = match (&it.verdict, &it.verdict_sha) {
                (Some(v), Some(sha)) => format!("{v} at {}", &sha[..sha.len().min(7)]),
                (Some(v), None) => v.to_string(),
                _ => extra_str(it, "v1_review")
                    .map(|r| {
                        // The review's first word: `MERGE`, `FIX`, `n/a`.
                        let word: String = r
                            .split(|c: char| {
                                c.is_whitespace() || matches!(c, ':' | ';' | ',' | '(')
                            })
                            .find(|w| !w.is_empty())
                            .unwrap_or("")
                            .chars()
                            .take(12)
                            .collect();
                        format!("note: {word}")
                    })
                    .unwrap_or_default(),
            };
            o.push_str(&format!(
                "| {key} | {} | {state} | {} | {pr} | {} | {} |\n",
                cell(&it.title),
                cell(it.repo.as_deref().unwrap_or("")),
                cell(&worker),
                cell(&verdict)
            ));
        }
    }
    // Dependencies: edges, keys that wait for an item, and text herd does not read.
    let mut deps: Vec<String> = Vec::new();
    for i in &s.items {
        let it = &i.item;
        if !i.deps.is_empty() {
            let list: Vec<String> = i
                .deps
                .iter()
                .map(|(d, st)| {
                    let short = d
                        .strip_prefix(&format!("{}/", s.plan.id))
                        .unwrap_or(d)
                        .to_string();
                    match st {
                        Some(st) => format!("{short} ({st})"),
                        None => short,
                    }
                })
                .collect();
            deps.push(format!("- {} after {}", it.key, list.join(", ")));
        }
        let pending = extra_list(it, "depends_on_pending");
        if !pending.is_empty() {
            deps.push(format!(
                "- {} waits for {}: no item has that key yet",
                it.key,
                pending.join(", ")
            ));
        }
        let refused = extra_list(it, "depends_on_refused");
        if !refused.is_empty() {
            deps.push(format!(
                "- {} names {} in its note, which herd did not keep (it would close a cycle); \
                 herd never starts this item by itself",
                it.key,
                refused.join(", ")
            ));
        }
        if let Some(t) = extra_str(it, "depends_on_text") {
            if !t.trim().eq_ignore_ascii_case("none") && !t.trim().is_empty() {
                deps.push(format!(
                    "- {}: \"{}\" (as written; herd does not read it, and never starts this \
                     item by itself)",
                    it.key,
                    t.replace('\n', " ")
                ));
            }
        }
    }
    if !deps.is_empty() {
        o.push_str("\n## Depends on\n\n");
        for d in deps {
            o.push_str(&d);
            o.push('\n');
        }
    }
    // What needs a look: notes that went away, and what could not be mapped.
    let mut look: Vec<String> = Vec::new();
    for i in &s.items {
        if let Some(why) = extra_str(&i.item, "note_lost") {
            let note = i
                .item
                .note_path
                .as_deref()
                .and_then(|p| Path::new(p).file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            look.push(format!(
                "- {}: its note {note:?} {why}. herd keeps the item.",
                i.item.key
            ));
        }
    }
    for u in unmapped {
        look.push(format!("- {}", u.replace('\n', " ")));
    }
    if !look.is_empty() {
        o.push_str("\n## Needs a look\n\n");
        for l in look {
            o.push_str(&l);
            o.push('\n');
        }
    }
    let reports: usize = s.items.iter().map(|i| i.reports.len()).sum();
    if reports > 0 {
        o.push_str("\n## Reports\n");
        for i in &s.items {
            for (r, by) in &i.reports {
                let by = by.as_deref().map(|b| format!(", {b}")).unwrap_or_default();
                o.push_str(&format!(
                    "\n### {}: {}, {}{by}\n\n",
                    i.item.key,
                    i.item.title.trim(),
                    when(r.created_at)
                ));
                for line in r.body.trim_end().lines() {
                    if line.is_empty() {
                        o.push_str(">\n");
                    } else {
                        o.push_str("> ");
                        o.push_str(line);
                        o.push('\n');
                    }
                }
            }
        }
    }
    o
}

// ------------------------------------------------------------------------ writing

/// Where a plan's status file goes: `status_file` inside the plan folder (`{plan}` is the
/// folder's name), or `<generated>/<plan id>.md` when it is empty. A path that leaves the
/// plan folder is refused.
pub(crate) fn target(
    status_file: &str,
    folder: &Path,
    plan_id: &str,
    generated: &Path,
) -> Result<PathBuf, String> {
    if status_file.is_empty() {
        return Ok(generated.join(format!("{plan_id}.md")));
    }
    let name = folder
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let rel = PathBuf::from(status_file.replace("{plan}", &name));
    if rel.is_absolute() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(format!(
            "status_file {status_file:?} is not a path inside the plan folder"
        ));
    }
    Ok(folder.join(rel))
}

/// What [`put`] did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Put {
    /// The file was written.
    Wrote,
    /// The file already holds this text.
    Same,
    /// The folder is not there (a plan folder that went away): nothing to do.
    NoFolder,
}

/// Writes `text` to `path` (P7): the resolved folder must lie under one of `roots` (each
/// resolved), and the file must not exist or start with `header`. By a temporary file named
/// `tmp` in the same folder, renamed over the target. Err says why nothing was written.
pub(crate) fn put(
    path: &Path,
    text: &str,
    roots: &[PathBuf],
    header: &str,
    tmp: &str,
) -> Result<Put, String> {
    let parent = path.parent().ok_or("it has no folder")?;
    let name = path.file_name().ok_or("it has no file name")?;
    let dir = match std::fs::canonicalize(parent) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Put::NoFolder),
        Err(e) => return Err(format!("its folder cannot be resolved: {e}")),
    };
    if !roots.iter().any(|r| dir.starts_with(r)) {
        return Err(format!(
            "{} is not under a write root (paths.write_roots, or state/generated/ of the herd home)",
            dir.display()
        ));
    }
    let target = dir.join(name);
    match std::fs::symlink_metadata(&target) {
        Ok(md) if md.file_type().is_symlink() => {
            return Err("it is a symbolic link; herd never writes through one".into())
        }
        Ok(md) if !md.is_file() => return Err("it is not a file".into()),
        Ok(_) => {
            let current = std::fs::read(&target).map_err(|e| format!("it cannot be read: {e}"))?;
            let current = String::from_utf8_lossy(&current);
            let first = current.lines().next().unwrap_or("");
            if first != header {
                return Err(if first.starts_with(HEADER_PREFIX) {
                    format!("another herd wrote it ({first}); herd never overwrites another machine's or profile's file")
                } else {
                    "it exists and herd did not write it (its first line is not herd's header)"
                        .into()
                });
            }
            if current == text {
                return Ok(Put::Same);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("it cannot be checked: {e}")),
    }
    write_atomic(&target, text.as_bytes(), &dir.join(tmp))
        .map_err(|e| format!("writing it failed: {e}"))?;
    Ok(Put::Wrote)
}

/// Writes `bytes` to a new file at `tmp` (never an existing one, never through a link),
/// flushes it, and renames it over `path`. On any failure `path` is left as it was and the
/// temporary file is removed.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8], tmp: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(tmp)?;
    let done = f
        .write_all(bytes)
        .and_then(|()| f.sync_all())
        .and_then(|()| std::fs::rename(tmp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    done
}

// --------------------------------------------------------------------- the pass

/// Rewrites the status file of every plan read from a plan source, when the store moved or a
/// plan source read something since the last pass.
pub(crate) async fn pass(shared: &Arc<Shared>, sc: &mut Scanner, pt: &ProfileToml, profile: &str) {
    let head = shared.store.head().to_string();
    if !sc.status.dirty && sc.status.head.as_deref() == Some(head.as_str()) {
        return;
    }
    sc.status.dirty = false;
    sc.status.head = Some(head);
    let generated = shared.home.generated_dir().join("plans");
    let sources: Vec<(String, String)> = pt
        .plans
        .iter()
        .filter(|s| s.kind == "markdown_dir")
        .map(|s| (s.path.clone(), s.status_file.clone()))
        .collect();
    let write_roots = pt.paths.write_roots.clone();
    let gen2 = generated.clone();
    let need_generated = sources.iter().any(|(_, f)| f.is_empty());
    let (sources, roots) = tokio::task::spawn_blocking(move || {
        let sources: Vec<(PathBuf, String)> = sources
            .into_iter()
            .filter_map(|(p, f)| std::fs::canonicalize(p).ok().map(|c| (c, f)))
            .collect();
        if need_generated {
            let _ = std::fs::create_dir_all(&gen2);
        }
        let mut roots: Vec<PathBuf> = write_roots
            .iter()
            .filter_map(|r| std::fs::canonicalize(r).ok())
            .collect();
        if let Ok(g) = std::fs::canonicalize(&gen2) {
            roots.push(g);
        }
        (sources, roots)
    })
    .await
    .unwrap_or_default();
    if sources.is_empty() {
        return;
    }
    let srcs = sources.clone();
    let views: Vec<(PlanStatus, String, PathBuf)> = shared
        .store
        .read(move |v| {
            let mut out = Vec::new();
            for p in v.plans()? {
                if p.source_kind != SourceKind::MarkdownDir.as_str() {
                    continue;
                }
                let Some(folder) = p.source_ref.clone().map(PathBuf::from) else {
                    continue;
                };
                let Some((_, file)) = srcs
                    .iter()
                    .find(|(root, _)| folder.parent() == Some(root.as_path()))
                else {
                    continue;
                };
                let file = file.clone();
                out.push((collect(v, p)?, file, folder));
            }
            Ok::<_, herd_store::Error>(out)
        })
        .await
        .unwrap_or_default();
    let hdr = header(&shared.machine, profile);
    for (st, file, folder) in views {
        let id = st.plan.id.clone();
        let target = match target(&file, &folder, &id, &generated) {
            Ok(t) => t,
            Err(why) => {
                shared
                    .notice_once(
                        &format!("status-target:{id}:{why}"),
                        "status_file",
                        format!("herd did not write the status file of plan {id}: {why}"),
                    )
                    .await;
                continue;
            }
        };
        let text = render(
            &st,
            &hdr,
            sc.unmapped.get(&id).map(Vec::as_slice).unwrap_or(&[]),
        );
        if sc.status.texts.get(&target) == Some(&text) {
            continue;
        }
        let tmp = format!(
            ".{}.herd-{}.tmp",
            target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            shared.random_hex(6)
        );
        let (t2, x2, r2, h2) = (target.clone(), text.clone(), roots.clone(), hdr.clone());
        let res = tokio::task::spawn_blocking(move || put(&t2, &x2, &r2, &h2, &tmp))
            .await
            .unwrap_or_else(|e| Err(format!("the write did not finish: {e}")));
        match res {
            Ok(Put::Wrote) => {
                let path = target.to_string_lossy().into_owned();
                let plan = id.clone();
                let _ = shared
                    .store
                    .write(Origin::herdd(), move |tx| {
                        tx.append_event(
                            EventDraft::new(EventKind::FileWritten)
                                .subject(Subject::plan(plan.as_str()))
                                .field("path", path),
                        )
                        .map(drop)
                    })
                    .await;
                sc.status.texts.insert(target, text);
            }
            Ok(Put::Same) => {
                sc.status.texts.insert(target, text);
            }
            Ok(Put::NoFolder) => {}
            Err(why) => {
                shared
                    .notice_once(
                        &format!("status-refused:{}:{why}", target.display()),
                        "status_file",
                        format!(
                            "herd did not write the status file of plan {id}, {}: {why}",
                            target.display()
                        ),
                    )
                    .await;
            }
        }
    }
}
