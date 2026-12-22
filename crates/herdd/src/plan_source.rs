//! Plan sources (profile.md section 2, data.md sections 6 and 10): herdd reads every
//! `[[plans]]` folder of the acknowledged profile into plans and items, again whenever a note
//! changes, and writes each plan's generated status file (`status`).
//!
//! A plan source is herdd's own observation, like herdr's agents: its rows are written
//! directly, as herdd, with no command (data.md R1b), and every event it appends carries
//! `"source": "notes"`. It never writes a note.
//!
//! Rules, each with a test (`plan_source::tests`, `crates/herd/tests/a13_plan_sources.rs`):
//!
//! - **Reading.** Every plan source is polled each `Timings::plan_scan`. A folder whose
//!   listing (file names, sizes, change times) moved is read whole: every note twice,
//!   `Timings::note_settle` (500 ms) apart, and a note is used only when both reads give the
//!   same bytes (data.md section 10). A note that changed between the reads, or could not be
//!   read, is not used this time and the folder is read again on the next poll; its items
//!   are left as they are. A folder whose hub is unstable waits whole.
//! - **What is skipped.** Files matching the source's `skip` patterns (ignoring case: sync
//!   conflict copies), files starting with a dot, the status file, any file that starts with
//!   herd's generated header, the hub as an item, and v1's own non-notes.
//! - **Plans.** A folder is a plan when its hub names a planner, or one of its notes names an
//!   item. Its plan is the one whose `source_ref` is the folder; else the plan with the id
//!   the import gives it (hub `slug`, else v1's slug of the folder name), which the folder
//!   adopts when that plan has no source (made by `herd plan --create` or `herd item add`) or
//!   when its source folder is gone (a renamed folder). A plan whose source is another folder
//!   that exists is a conflict: one notice, nothing written.
//! - **Two kinds of notes.** A note with a `prs:` block maps as data.md section 10 says: a
//!   new entry becomes an item in its state, with its worker as a `lost` session
//!   and its `## Worker report` sections as reports; nothing that exists is overwritten. A
//!   new-style note names one item by `id` in its frontmatter and has static fields only
//!   (`title`, `repo`, `depends_on`, and `kind` and `ticket`); its item is created `todo`. For
//!   every item a note names, herd keeps `title`, `repo` and `depends_on` in step with the
//!   note (and `ticket` for a new-style note); it never touches state, verdicts, sessions or
//!   reports that herd itself recorded. One key named by two notes is read from neither.
//! - **Coexistence.** An item made by `herd item add` or a `plan.import` is the same row:
//!   matched by plan and key. A note adopts an item that has no note, or whose note is gone;
//!   an item whose note lies outside the folder and exists is left to that note.
//! - **depends_on.** A list of item keys (`[3a, 3b]`, `- 3a` lines, or `3a, 3b`) becomes
//!   edges, marked as the note's (`item_deps.note = 'note'`); herd removes only edges it
//!   made. A key no item has yet waits in `extra.depends_on_pending`, and one herd refused
//!   an edge for (a cycle) is kept in `extra.depends_on_refused`. Anything else is free
//!   text, kept in `extra.depends_on_text` (data.md, Known limits, item 5).
//! - **Lanes.** A note is text anyone can write, an agent too. When its `repo` moves an item
//!   that exists into a lane of the acknowledged `policy.toml`, the item is forced Lit
//!   ([`crate::lanes::MoveGuard`]): a note never puts an item under a lane's switch.
//! - **A note that goes away** (removed, or no longer naming the item) never deletes the
//!   item. Seen on two polls in a row, it sets `extra.note_lost` and raises one notice; the
//!   note coming back clears it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use herd_profile::files::PlanSourceCfg;
use herd_protocol::kinds::{ImportItem, ImportPlan, PlanImport};
use herd_protocol::{Role, SourceKind};
use herd_store::model::{Item, ItemFilter, ItemPatch, NewItem, Origin, PlanPatch, Subject};
use herd_store::Tx;
use serde_json::{json, Map, Value};

use crate::notes::{self, Deps, NoteItem, Opts};
use crate::state::Shared;
use crate::status;
use crate::submit::RecErr;

/// `item_deps.note` of an edge a note made: herd removes only these when the note changes.
pub(crate) const NOTE_EDGE: &str = "note";

// ----------------------------------------------------------------------- mapping

/// One plan folder as the plan source maps it (pure).
#[derive(Clone, Debug, Default)]
pub(crate) struct Mapped {
    /// The plan id the import gives the folder.
    pub(crate) plan_id: String,
    /// The folder's name.
    pub(crate) title: String,
    /// The folder is a plan: its hub names a planner, or a note names an item.
    pub(crate) tracked: bool,
    /// The notes with a `prs:` block, mapped as data.md section 10 says.
    pub(crate) v1: notes::Parsed,
    /// The new-style item notes.
    pub(crate) items: Vec<NoteItem>,
    /// `depends_on` of every note that names an item, by file name.
    pub(crate) deps: BTreeMap<String, Deps>,
    /// Every key a note names, with its note's file name.
    pub(crate) claims: BTreeMap<String, String>,
    /// What could not be mapped.
    pub(crate) unmapped: Vec<String>,
    /// Why the folder is not read this time (its hub could not be read).
    pub(crate) error: Option<String>,
}

fn file_of(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Maps one folder: `notes` are the notes read (by file name), `refused` the ones that were
/// not, with why. The hub and the status file are among neither as items.
pub(crate) fn map_folder(
    dir: &Path,
    notes_read: &BTreeMap<String, String>,
    refused: &[(String, String)],
    opts: &Opts,
) -> Mapped {
    let mut v1 = notes::parse_plan(dir, notes_read, refused, opts);
    let title = v1.name.clone();
    if let Some(e) = v1.error.take() {
        return Mapped {
            title,
            error: Some(e),
            ..Mapped::default()
        };
    }
    let plan_id = v1.plan.as_ref().map(|p| p.id.clone()).unwrap_or_default();
    let hub = notes::hub_name(opts, &title);
    let mut unmapped = std::mem::take(&mut v1.unmapped);
    let mut items: Vec<NoteItem> = Vec::new();
    let mut deps = BTreeMap::new();
    for (file, text) in notes_read {
        if *file == hub || notes::V1_NOT_NOTES.contains(&file.as_str()) {
            continue;
        }
        let Some(fm) = notes::split_fm(text).0 else {
            continue;
        };
        if notes::parse_prs(fm).is_some() {
            deps.insert(file.clone(), notes::depends_on(fm));
        }
        if let Some(ni) = notes::note_item(file, text, opts, &mut unmapped) {
            deps.insert(file.clone(), ni.deps.clone());
            items.push(ni);
        }
    }
    // One key, one note: a key two notes name is read from neither (as the import does for
    // two entries).
    let mut by_key: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for i in &v1.items {
        let note = i.note_path.as_deref().map(file_of).unwrap_or_default();
        by_key.entry(i.key.clone()).or_default().push(note);
    }
    for ni in &items {
        by_key
            .entry(ni.key.clone())
            .or_default()
            .push(ni.note.clone());
    }
    let dup: BTreeSet<String> = by_key
        .iter()
        .filter(|(_, notes)| notes.len() > 1)
        .map(|(k, _)| k.clone())
        .collect();
    for k in &dup {
        unmapped.push(format!(
            "key {k} is named by more than one note ({}); herd reads it from none of them",
            by_key[k].join(", ")
        ));
    }
    v1.items.retain(|i| !dup.contains(&i.key));
    v1.sessions
        .retain(|s| s.item.as_ref().is_none_or(|k| !dup.contains(k)));
    v1.reports.retain(|r| !dup.contains(&r.item));
    items.retain(|i| !dup.contains(&i.key));
    let mut claims = BTreeMap::new();
    for i in &v1.items {
        claims.insert(
            i.key.clone(),
            i.note_path.as_deref().map(file_of).unwrap_or_default(),
        );
    }
    for ni in &items {
        claims.insert(ni.key.clone(), ni.note.clone());
    }
    let tracked = v1.tracked || !items.is_empty();
    Mapped {
        plan_id,
        title,
        tracked,
        v1,
        items,
        deps,
        claims,
        unmapped,
        error: None,
    }
}

// ----------------------------------------------------------------------- applying

/// What one apply needs besides the mapping.
#[derive(Clone, Debug, Default)]
pub(crate) struct ApplyInput {
    /// The folder's absolute path, as stored in `source_ref` and under every `note_path`.
    pub(crate) folder: String,
    /// The mapping.
    pub(crate) mapped: Mapped,
    /// Every `.md` file in the folder now (read, skipped or refused).
    pub(crate) files: BTreeSet<String>,
    /// Files in the folder that were not read this time (changing, unreadable).
    pub(crate) unread: BTreeSet<String>,
    /// Whether paths outside the folder exist: plan sources and notes the plan's rows name.
    /// A path not listed counts as existing.
    pub(crate) exists: HashMap<String, bool>,
    /// Keys the last apply found without their note: lost now if still so.
    pub(crate) unconfirmed: BTreeSet<String>,
    /// The folder is gone: nothing is created, every note of it is missing.
    pub(crate) gone: bool,
    /// The lanes a note's `repo` may move an item between. A note is text anyone can write,
    /// so an item it moves into a lane stays Lit until the owner clears that.
    pub(crate) lanes: crate::lanes::MoveGuard,
}

/// What one apply did.
#[derive(Clone, Debug, Default)]
pub(crate) struct Applied {
    /// The plan the folder is read into, if it is one.
    pub(crate) plan: Option<String>,
    /// The plan was created now.
    pub(crate) plan_created: bool,
    /// Items created.
    pub(crate) created: Vec<String>,
    /// Items whose static fields, note or edges changed.
    pub(crate) changed: Vec<String>,
    /// Items whose note went away, confirmed now: key, note file, reason.
    pub(crate) lost: Vec<(String, String, String)>,
    /// Keys without their note, to be confirmed on the next poll.
    pub(crate) unconfirmed: BTreeSet<String>,
    /// Some `depends_on` names a key no item has yet.
    pub(crate) pending: bool,
    /// What could not be mapped or applied, for the status file.
    pub(crate) unmapped: Vec<String>,
    /// Why nothing was written (a plan of another folder).
    pub(crate) conflict: Option<String>,
}

/// The fields a note gives an item.
struct Want<'a> {
    note: String,
    note_path: String,
    title: &'a str,
    repo: Option<&'a str>,
    ticket: Option<&'a str>,
    /// New-style notes only: `extra.repo_text` follows the note.
    repo_text: Option<Option<&'a str>>,
    deps: Deps,
}

fn extra_of(item: &Item) -> Map<String, Value> {
    match item.extra.to_value() {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn plan_import(plan_id: &str, m: &Mapped, folder: &str) -> PlanImport {
    PlanImport {
        plan: ImportPlan {
            id: plan_id.to_string(),
            title: m.title.clone(),
            source_kind: SourceKind::MarkdownDir,
            source_ref: notes::abs_path_ok(folder).then(|| folder.to_string()),
        },
        items: Vec::new(),
        sessions: Vec::new(),
        reports: Vec::new(),
        unmapped: Vec::new(),
        overwrite: false,
    }
}

/// Keeps an item that exists in step with its note. Returns whether the row changed.
fn sync(
    tx: &mut Tx<'_>,
    inp: &ApplyInput,
    row: &Item,
    want: &Want<'_>,
    unmapped: &mut Vec<String>,
) -> herd_store::Result<bool> {
    let mut patch = ItemPatch::default();
    match row.note_path.as_deref() {
        Some(p) if p == want.note_path => {}
        None => patch.note_path = Some(Some(want.note_path.clone())),
        Some(other) => {
            let parent = Path::new(other).parent().and_then(Path::to_str);
            let other_there = if parent == Some(inp.folder.as_str()) {
                // In this folder: a note read now does not name the key (one key, one note);
                // a note not read this time may, so the item waits for the next read.
                if inp.unread.contains(&file_of(other)) {
                    return Ok(false);
                }
                false
            } else {
                inp.exists.get(other).copied().unwrap_or(true)
            };
            if other_there {
                unmapped.push(format!(
                    "{}: herd reads it from {other}, which exists; {} is not read for it",
                    row.id, want.note
                ));
                return Ok(false);
            }
            patch.note_path = Some(Some(want.note_path.clone()));
        }
    }
    if row.title != want.title {
        patch.title = Some(want.title.to_string());
    }
    if let Some(r) = want.repo {
        if row.repo.as_deref() != Some(r) {
            patch.repo = Some(Some(r.to_string()));
        }
    }
    if let Some(t) = want.ticket {
        if row.ticket.as_deref() != Some(t) {
            patch.ticket = Some(Some(t.to_string()));
        }
    }
    let extra = extra_of(row);
    let mut put = |k: &str, v: Option<&str>| {
        let now = extra.get(k).and_then(Value::as_str);
        if now != v {
            patch
                .extra
                .insert(k.to_string(), v.map(|s| json!(s)).unwrap_or(Value::Null));
        }
    };
    if let Some(rt) = want.repo_text {
        put("repo_text", rt);
    }
    match &want.deps {
        Deps::Text(t) => put("depends_on_text", Some(t)),
        _ => put("depends_on_text", None),
    }
    put("note_lost", None);
    let after = tx.set_item(&row.id, patch)?;
    // The hold is made in herdd's name: no caller wrote the note's change.
    inp.lanes
        .keep_lit(tx, &Origin::herdd().actor, row, &after)?;
    Ok(after != *row)
}

/// The note's `depends_on` as edges of `id`: adds the missing ones, removes the edges the
/// note made that it no longer names, keeps the keys no item has yet in
/// `extra.depends_on_pending`, and the keys herd refused to make an edge for (the edge would
/// close a cycle) in `extra.depends_on_refused`. The item is not dispatched while it has
/// either: its note names a dependency herd cannot see done. Returns (changed, pending).
fn edges(
    tx: &mut Tx<'_>,
    plan_id: &str,
    id: &str,
    deps: &Deps,
    unmapped: &mut Vec<String>,
) -> herd_store::Result<(bool, bool)> {
    let wanted: Vec<String> = match deps {
        Deps::Keys(ks) => ks
            .iter()
            .map(|k| {
                if k.contains('/') {
                    k.clone()
                } else {
                    format!("{plan_id}/{k}")
                }
            })
            .collect(),
        _ => Vec::new(),
    };
    let current = tx.deps(id)?;
    let mut changed = false;
    let mut pending: Vec<String> = Vec::new();
    let mut refused: Vec<String> = Vec::new();
    let short = |d: &str| {
        d.strip_prefix(&format!("{plan_id}/"))
            .unwrap_or(d)
            .to_string()
    };
    for d in &wanted {
        if current.iter().any(|c| &c.depends_on == d) {
            continue;
        }
        if tx.item(d)?.is_none() {
            pending.push(short(d));
            continue;
        }
        match tx.add_dep(id, d, Some(NOTE_EDGE)) {
            Ok(added) => changed |= added,
            Err(herd_store::Error::Invalid { value, .. }) => {
                unmapped.push(format!("{id}: depends_on {d} is not kept: {value}"));
                refused.push(short(d));
            }
            Err(e) => return Err(e),
        }
    }
    for c in &current {
        if c.note.as_deref() == Some(NOTE_EDGE) && !wanted.contains(&c.depends_on) {
            changed |= tx.remove_dep(id, &c.depends_on)?;
        }
    }
    let Some(row) = tx.item(id)? else {
        return Ok((changed, !pending.is_empty()));
    };
    let extra = extra_of(&row);
    let mut patch = ItemPatch::default();
    for (key, keys) in [
        ("depends_on_pending", &pending),
        ("depends_on_refused", &refused),
    ] {
        let want = (!keys.is_empty()).then(|| json!(keys));
        if extra.get(key).cloned() != want {
            patch.extra.insert(key.into(), want.unwrap_or(Value::Null));
        }
    }
    if !patch.extra.is_empty() {
        tx.set_item(id, patch)?;
        changed = true;
    }
    Ok((changed, !pending.is_empty()))
}

/// Reads one folder into the store, in the caller's transaction.
pub(crate) fn apply(tx: &mut Tx<'_>, inp: &ApplyInput) -> Result<Applied, RecErr> {
    tx.annotate("source", "notes");
    let m = &inp.mapped;
    let mut out = Applied {
        unmapped: m.unmapped.clone(),
        ..Applied::default()
    };
    // 1. The plan.
    let mut plan = tx
        .plans()?
        .into_iter()
        .find(|p| p.source_ref.as_deref() == Some(inp.folder.as_str()));
    if plan.is_none() && !inp.gone && !m.plan_id.is_empty() {
        if let Some(p) = tx.plan(&m.plan_id)? {
            let event = || {
                herd_store::model::EventDraft::new(herd_protocol::EventKind::PlanImported).field(
                    "import",
                    json!({"plan": p.id, "source_ref": inp.folder, "adopted": true}),
                )
            };
            let mut patch = PlanPatch {
                source_kind: Some(SourceKind::MarkdownDir),
                source_ref: Some(Some(inp.folder.clone())),
                ..PlanPatch::default()
            };
            match p.source_ref.as_deref() {
                None => {
                    if p.title.is_empty() {
                        patch.title = Some(m.title.clone());
                    }
                }
                Some(r) if !inp.exists.get(r).copied().unwrap_or(true) => {
                    patch.title = Some(m.title.clone());
                }
                Some(r) => {
                    out.conflict = Some(format!(
                        "the plan folder {} gives plan id {}, which plan source {r} holds; herd does not read the folder",
                        inp.folder, p.id
                    ));
                    return Ok(out);
                }
            }
            plan = Some(tx.update_plan(&p.id, patch, event())?);
        }
    }
    if plan.is_none() && (inp.gone || !m.tracked || m.plan_id.is_empty()) {
        return Ok(out);
    }
    let plan_id = plan
        .as_ref()
        .map(|p| p.id.clone())
        .unwrap_or_else(|| m.plan_id.clone());
    out.plan = Some(plan_id.clone());
    let rows: BTreeMap<String, Item> = if plan.is_some() {
        tx.items(&ItemFilter {
            plan: Some(plan_id.clone()),
            states: Vec::new(),
        })?
        .into_iter()
        .map(|i| (i.key.clone(), i))
        .collect()
    } else {
        BTreeMap::new()
    };
    // 2. `prs:` entries: imported, never overwriting.
    if !inp.gone {
        let mut p = plan_import(&plan_id, m, &inp.folder);
        let note_of = |i: &ImportItem| i.note_path.as_deref().map(file_of).unwrap_or_default();
        p.items =
            m.v1.items
                .iter()
                .filter(|i| !rows.contains_key(&i.key))
                .cloned()
                .map(|mut i| {
                    // A structured depends_on becomes edges below, not text.
                    if !matches!(m.deps.get(&note_of(&i)), Some(Deps::Text(_))) {
                        i.extra.remove("depends_on_text");
                    }
                    i
                })
                .collect();
        let new_keys: BTreeSet<&str> = p.items.iter().map(|i| i.key.as_str()).collect();
        p.sessions = m
            .v1
            .sessions
            .iter()
            .filter(|s| {
                s.role == Role::Planner || s.item.as_deref().is_some_and(|k| new_keys.contains(k))
            })
            .cloned()
            .collect();
        p.reports = m.v1.reports.clone();
        if plan.is_none() {
            p.unmapped = m.unmapped.clone();
        }
        if crate::import::import_new(tx, &p)?.is_some() {
            out.plan_created = plan.is_none();
            out.created.extend(p.items.iter().map(|i| i.key.clone()));
        }
    }
    // 3. New-style notes: create what does not exist.
    for ni in &m.items {
        if rows.contains_key(&ni.key) {
            continue;
        }
        let mut new = NewItem::new(plan_id.clone(), ni.key.clone(), ni.done_rule);
        new.title = ni.title.clone();
        new.repo = ni.repo.clone();
        new.ticket = ni.ticket.clone();
        new.note_path =
            Some(format!("{}/{}", inp.folder, ni.note)).filter(|p| notes::abs_path_ok(p));
        if let Some(t) = &ni.repo_text {
            new.extra.insert("repo_text".into(), json!(t));
        }
        if let Deps::Text(t) = &ni.deps {
            new.extra.insert("depends_on_text".into(), json!(t));
        }
        tx.create_item(new)?;
        out.created.push(ni.key.clone());
    }
    // 4. Items that existed: their static fields follow the note.
    let mut wants: Vec<(String, Want<'_>)> = Vec::new();
    for i in &m.v1.items {
        let note = i.note_path.as_deref().map(file_of).unwrap_or_default();
        wants.push((
            i.key.clone(),
            Want {
                note_path: format!("{}/{note}", inp.folder),
                deps: m.deps.get(&note).cloned().unwrap_or(Deps::Absent),
                note,
                title: &i.title,
                repo: i.repo.as_deref(),
                ticket: None,
                repo_text: None,
            },
        ));
    }
    for ni in &m.items {
        wants.push((
            ni.key.clone(),
            Want {
                note: ni.note.clone(),
                note_path: format!("{}/{}", inp.folder, ni.note),
                title: &ni.title,
                repo: ni.repo.as_deref(),
                ticket: ni.ticket.as_deref(),
                repo_text: Some(ni.repo_text.as_deref()),
                deps: ni.deps.clone(),
            },
        ));
    }
    for (key, want) in &wants {
        if let Some(row) = rows.get(key) {
            if sync(tx, inp, row, want, &mut out.unmapped)? {
                out.changed.push(key.clone());
            }
        }
    }
    // 5. depends_on, now that every item exists.
    for (key, want) in &wants {
        let id = format!("{plan_id}/{key}");
        let Some(row) = tx.item(&id)? else {
            continue;
        };
        if row.note_path.as_deref() != Some(want.note_path.as_str()) {
            continue;
        }
        let (changed, pending) = edges(tx, &plan_id, &id, &want.deps, &mut out.unmapped)?;
        if changed && !out.changed.contains(key) && !out.created.contains(key) {
            out.changed.push(key.clone());
        }
        out.pending |= pending;
    }
    // 6. Notes that went away: never a delete; `extra.note_lost` once confirmed.
    let items = tx.items(&ItemFilter {
        plan: Some(plan_id.clone()),
        states: Vec::new(),
    })?;
    for item in items {
        let Some(np) = item.note_path.clone() else {
            continue;
        };
        if m.claims
            .get(&item.key)
            .is_some_and(|n| np == format!("{}/{n}", inp.folder))
        {
            continue;
        }
        let name = file_of(&np);
        let in_folder = Path::new(&np).parent().and_then(Path::to_str) == Some(inp.folder.as_str());
        let reason = if in_folder {
            if inp.gone || !inp.files.contains(&name) {
                "removed"
            } else if inp.unread.contains(&name) {
                continue;
            } else {
                "no longer names it"
            }
        } else if inp.exists.get(&np) == Some(&false) {
            "removed"
        } else {
            continue;
        };
        let lost = extra_of(&item);
        if lost.get("note_lost").and_then(Value::as_str) == Some(reason) {
            continue;
        }
        if !inp.unconfirmed.contains(&item.key) {
            out.unconfirmed.insert(item.key.clone());
            continue;
        }
        let mut patch = ItemPatch::default();
        patch.extra.insert("note_lost".into(), json!(reason));
        tx.set_item(&item.id, patch)?;
        out.lost.push((item.key.clone(), name, reason.to_string()));
    }
    Ok(out)
}

// ------------------------------------------------------------------------ reading

/// One file of a plan folder: name, size, change time in nanoseconds.
type Stat = (String, u64, i128);

/// One plan folder as listed.
#[derive(Clone, Debug)]
struct Listed {
    dir: PathBuf,
    /// Every `.md` file, with its stat.
    stats: Vec<Stat>,
    /// The `.md` files to read.
    keep: Vec<String>,
}

/// A plan source as listed: its folders, resolved.
struct Listing {
    root: PathBuf,
    folders: Vec<Listed>,
}

/// The status file's name when it lies in the plan folder itself (`_status.md`).
fn status_name(status_file: &str, folder: &str) -> Option<String> {
    let name = status_file.replace("{plan}", folder);
    (!name.is_empty() && !name.contains('/')).then_some(name)
}

/// Lists a plan source: every folder under it, and in each the `.md` files with their stat,
/// minus what is never read (dot files, skip patterns, the status file).
fn list_source(src: &PlanSourceCfg) -> std::io::Result<Listing> {
    let root = std::fs::canonicalize(&src.path)?;
    let mut folders = Vec::new();
    for e in std::fs::read_dir(&root)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !e.file_type()?.is_dir() {
            continue;
        }
        let dir = root.join(&name);
        let skip_status = status_name(&src.status_file, &name);
        let mut stats = Vec::new();
        let mut keep = Vec::new();
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for f in rd.flatten() {
            let fname = f.file_name().to_string_lossy().into_owned();
            if fname.starts_with('.') || !fname.ends_with(".md") {
                continue;
            }
            let Ok(md) = f.metadata() else {
                continue;
            };
            if !md.is_file() {
                continue;
            }
            let mtime = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as i128)
                .unwrap_or(0);
            stats.push((fname.clone(), md.len(), mtime));
            let skipped = src.skip.iter().any(|p| notes::glob_match(p, &fname))
                || skip_status.as_deref() == Some(fname.as_str());
            if !skipped {
                keep.push(fname);
            }
        }
        stats.sort();
        keep.sort();
        folders.push(Listed { dir, stats, keep });
    }
    folders.sort_by(|a, b| a.dir.cmp(&b.dir));
    Ok(Listing { root, folders })
}

/// The notes of one folder as read.
#[derive(Clone, Debug, Default)]
struct FolderRead {
    notes: BTreeMap<String, String>,
    refused: Vec<(String, String)>,
    files: BTreeSet<String>,
}

/// What the scanner keeps per plan folder between polls.
#[derive(Default)]
struct FolderState {
    /// The listing of the last read that used every note.
    seen: Option<Vec<Stat>>,
    /// The last read.
    read: Option<Arc<FolderRead>>,
    /// Keys found without their note by the last apply.
    unconfirmed: BTreeSet<String>,
    /// Apply again from the last read on the next poll (a loss to confirm), or when the store
    /// moved (a `depends_on` that waits for a key).
    again: bool,
    pending_at: Option<String>,
}

/// The scanner's memory: per folder, and what the status files need.
#[derive(Default)]
pub(crate) struct Scanner {
    config: Option<(Vec<PlanSourceCfg>, Option<String>)>,
    folders: HashMap<PathBuf, FolderState>,
    /// What could not be mapped, by plan id (shown in its status file).
    pub(crate) unmapped: BTreeMap<String, Vec<String>>,
    pub(crate) status: status::Written,
}

fn opts_for(src: &PlanSourceCfg, default_owner: &Option<String>) -> Opts {
    Opts {
        default_owner: default_owner.clone(),
        skip: src.skip.clone(),
        hub: src.hub.clone(),
    }
}

/// The paths outside `folder` that an apply needs to know about: the source of the plan the
/// folder would take, and the notes of its items.
async fn outside_paths(shared: &Shared, folder: &str, plan_id: &str) -> HashMap<String, bool> {
    let folder_s = folder.to_string();
    let plan_s = plan_id.to_string();
    let paths: Vec<String> = shared
        .store
        .read(move |v| {
            let mut out = Vec::new();
            let mut plans: Vec<String> = Vec::new();
            for p in v.plans()? {
                if p.source_ref.as_deref() == Some(folder_s.as_str()) || p.id == plan_s {
                    if let Some(r) = &p.source_ref {
                        if *r != folder_s {
                            out.push(r.clone());
                        }
                    }
                    plans.push(p.id);
                }
            }
            for id in plans {
                for i in v.items(&ItemFilter {
                    plan: Some(id),
                    states: Vec::new(),
                })? {
                    if let Some(np) = i.note_path {
                        if Path::new(&np).parent().and_then(Path::to_str) != Some(folder_s.as_str())
                        {
                            out.push(np);
                        }
                    }
                }
            }
            Ok::<_, herd_store::Error>(out)
        })
        .await
        .unwrap_or_default();
    if paths.is_empty() {
        return HashMap::new();
    }
    tokio::task::spawn_blocking(move || {
        paths
            .into_iter()
            .map(|p| {
                let e = std::fs::symlink_metadata(&p).is_ok();
                (p, e)
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// One apply of a folder, with its notice and the scanner's memory updated.
async fn apply_folder(
    shared: &Arc<Shared>,
    sc: &mut Scanner,
    dir: &Path,
    read: &FolderRead,
    opts: &Opts,
    gone: bool,
) {
    let Some(folder) = dir.to_str().map(str::to_string) else {
        return;
    };
    let mapped = if gone {
        Mapped::default()
    } else {
        map_folder(dir, &read.notes, &read.refused, opts)
    };
    if mapped.error.is_some() {
        // The hub could not be read: the folder waits whole (retried on the next poll).
        return;
    }
    let state = sc.folders.entry(dir.to_path_buf()).or_default();
    let unread: BTreeSet<String> = read.refused.iter().map(|(f, _)| f.clone()).collect();
    let exists = outside_paths(shared, &folder, &mapped.plan_id).await;
    let inp = ApplyInput {
        folder: folder.clone(),
        mapped,
        files: read.files.clone(),
        unread,
        exists,
        unconfirmed: state.unconfirmed.clone(),
        gone,
        lanes: crate::lanes::MoveGuard::of(&shared.profile()),
    };
    let res = shared
        .store
        .write(Origin::herdd(), move |tx| apply(tx, &inp))
        .await;
    let state = sc.folders.entry(dir.to_path_buf()).or_default();
    let applied = match res {
        Ok(a) => a,
        Err(e) => {
            let why = match e {
                RecErr::Store(e) => e.to_string(),
                RecErr::Body(b) => b.message,
                RecErr::DryRun(_) => "dry run".into(),
            };
            shared
                .notice_once(
                    &format!("plan-source-error:{folder}:{why}"),
                    "plan_source",
                    format!("herd could not read the plan folder {folder}: {why}"),
                )
                .await;
            state.again = true;
            return;
        }
    };
    state.unconfirmed = applied.unconfirmed.clone();
    state.again = !applied.unconfirmed.is_empty();
    state.pending_at = applied.pending.then(|| shared.store.head().to_string());
    if let Some(c) = &applied.conflict {
        shared
            .notice_once(
                &format!("plan-source-conflict:{folder}"),
                "plan_source",
                c.clone(),
            )
            .await;
    }
    if let Some(plan) = &applied.plan {
        let lines = applied.unmapped.clone();
        let old = sc.unmapped.insert(plan.clone(), lines.clone());
        if old.as_ref() != Some(&lines) {
            sc.status.dirty = true;
        }
        if !applied.lost.is_empty() {
            let parts: Vec<String> = applied
                .lost
                .iter()
                .map(|(k, note, why)| format!("{plan}/{k} ({note:?} {why})"))
                .collect();
            let close = match applied.lost.as_slice() {
                [(k, _, _)] => {
                    format!("if it is abandoned, close it with herd item close {plan}/{k}")
                }
                _ => format!("close an abandoned one with herd item close {plan}/KEY"),
            };
            let text = format!(
                "plan {plan}: the note of {} went away. herd keeps the item{} (it never deletes an item because its note went away); {close}",
                parts.join(", "),
                if parts.len() == 1 { "" } else { "s" }
            );
            shared
                .notice(Subject::plan(plan.as_str()), "note_lost", text)
                .await;
        }
    }
}

/// One poll of one plan source.
async fn scan_source(
    shared: &Arc<Shared>,
    sc: &mut Scanner,
    src: &PlanSourceCfg,
    default_owner: &Option<String>,
) {
    let opts = opts_for(src, default_owner);
    let src2 = src.clone();
    let listing = tokio::task::spawn_blocking(move || list_source(&src2)).await;
    let listing = match listing {
        Ok(Ok(l)) => l,
        Ok(Err(e)) => {
            shared
                .notice_once(
                    &format!("plan-source-unreadable:{}", src.path),
                    "plan_source",
                    format!("herd cannot read the plan source {}: {e}", src.path),
                )
                .await;
            return;
        }
        Err(_) => return,
    };
    // Folders whose listing moved are read again; one pause for all of them.
    let changed: Vec<&Listed> = listing
        .folders
        .iter()
        .filter(|f| sc.folders.get(&f.dir).and_then(|s| s.seen.as_ref()) != Some(&f.stats))
        .collect();
    let paths: Vec<PathBuf> = changed
        .iter()
        .flat_map(|f| f.keep.iter().map(|n| f.dir.join(n)))
        .collect();
    let settle = shared.timings.note_settle;
    let got = if paths.is_empty() {
        notes::Read::default()
    } else {
        tokio::task::spawn_blocking(move || {
            notes::read_stable(&paths, &|p| std::fs::read(p), &|| {
                std::thread::sleep(settle)
            })
        })
        .await
        .unwrap_or_default()
    };
    for f in &changed {
        let mut read = FolderRead {
            files: f.stats.iter().map(|s| s.0.clone()).collect(),
            ..FolderRead::default()
        };
        for n in &f.keep {
            let p = f.dir.join(n);
            if let Some(text) = got.notes.get(&p) {
                // A file herd generated (a copy of a status file) is never a note.
                if !text.starts_with(status::HEADER_PREFIX) {
                    read.notes.insert(n.clone(), text.clone());
                }
            } else if let Some((_, why)) = got.refused.iter().find(|(q, _)| *q == p) {
                read.refused.push((n.clone(), why.clone()));
            }
        }
        let read = Arc::new(read);
        apply_folder(shared, sc, &f.dir, &read, &opts, false).await;
        let st = sc.folders.entry(f.dir.clone()).or_default();
        st.read = Some(read.clone());
        // Retried on the next poll unless every note was used.
        st.seen = read.refused.is_empty().then(|| f.stats.clone());
        sc.status.dirty = true;
    }
    // Folders read before that need another apply (a loss to confirm, a key to wait for).
    let head = shared.store.head().to_string();
    let again: Vec<(PathBuf, Arc<FolderRead>)> = listing
        .folders
        .iter()
        .filter(|f| !changed.iter().any(|c| c.dir == f.dir))
        .filter_map(|f| {
            let st = sc.folders.get(&f.dir)?;
            let due = st.again || st.pending_at.as_ref().is_some_and(|h| *h != head);
            due.then(|| st.read.clone().map(|r| (f.dir.clone(), r)))
                .flatten()
        })
        .collect();
    for (dir, read) in again {
        apply_folder(shared, sc, &dir, &read, &opts, false).await;
    }
    // Plan folders that are gone: their items stay, their notes count as removed.
    let root = listing.root.clone();
    let listed: BTreeSet<PathBuf> = listing.folders.iter().map(|f| f.dir.clone()).collect();
    let gone: Vec<PathBuf> = shared
        .store
        .read(move |v| {
            Ok::<_, herd_store::Error>(
                v.plans()?
                    .into_iter()
                    .filter(|p| p.source_kind == SourceKind::MarkdownDir.as_str())
                    .filter_map(|p| p.source_ref.map(PathBuf::from))
                    .filter(|r| r.parent() == Some(root.as_path()) && !listed.contains(r))
                    .collect(),
            )
        })
        .await
        .unwrap_or_default();
    for dir in gone {
        // A gone folder is applied until its losses are confirmed, then left alone.
        if sc
            .folders
            .get(&dir)
            .is_some_and(|s| s.seen.as_ref().is_some_and(Vec::is_empty) && !s.again)
        {
            continue;
        }
        let exists = {
            let d = dir.clone();
            tokio::task::spawn_blocking(move || d.exists())
                .await
                .unwrap_or(true)
        };
        if exists {
            continue;
        }
        apply_folder(shared, sc, &dir, &FolderRead::default(), &opts, true).await;
        let st = sc.folders.entry(dir).or_default();
        st.seen = Some(Vec::new());
        st.read = None;
        sc.status.dirty = true;
    }
}

/// One poll of every plan source, then the status files.
pub(crate) async fn tick(shared: &Arc<Shared>, sc: &mut Scanner) {
    let profile = shared.profile();
    // No acknowledged profile: compiled defaults, no plan source (I13).
    if !profile.acked {
        return;
    }
    let Some(pt) = profile.profile.as_ref() else {
        return;
    };
    let default_owner = Some(pt.forge.default_owner.clone()).filter(|o| !o.is_empty());
    let config = (pt.plans.clone(), default_owner.clone());
    if sc.config.as_ref() != Some(&config) {
        *sc = Scanner {
            config: Some(config),
            ..Scanner::default()
        };
        sc.status.dirty = true;
    }
    for src in &pt.plans {
        if src.kind != "markdown_dir" {
            continue;
        }
        scan_source(shared, sc, src, &default_owner).await;
    }
    status::pass(shared, sc, pt, &profile.name).await;
}

/// Polls the plan sources every `Timings::plan_scan` while herdd runs.
pub(crate) async fn run(shared: Arc<Shared>) {
    let mut sc = Scanner::default();
    loop {
        tokio::time::sleep(shared.timings.plan_scan).await;
        if shared.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        tick(&shared, &mut sc).await;
    }
}

#[cfg(test)]
mod tests;
