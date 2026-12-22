//! The plan notes reader: the frontmatter reader and the mapping of data.md section 10, used
//! by herdd's plan sources (`plan_source`, profile.md section 2), plus the new-style item
//! notes the plan source reads (one item per note, static fields only). Everything here is
//! pure except [`read_stable`], which takes its reader and its pause from the caller, so every
//! rule has a unit test without files or a daemon.
//!
//! The parser's rules: a `prs:` block ends at the first line that is not indented, not a list
//! dash and not blank; values may be quoted with `"` or `'`; `key: value` lines only. What it
//! reads and cannot map is listed in `unmapped`; nothing is dropped silently.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use herd_protocol::kinds::{ImportItem, ImportPlan, ImportReport, ImportSession};
use herd_protocol::{format_ms, ids, parse_ms, ItemState, Role, SourceKind};
use serde_json::{json, Map, Value};

/// The notes v1's reader never reads as ledger notes, besides the hub. The plan source
/// never reads them as item notes either.
pub const V1_NOT_NOTES: &[&str] = &["Context and Decisions.md", "Agent Handoff Template.md"];

/// The skip patterns used when no `[[plans]]` entry of the profile names the folder.
pub const DEFAULT_SKIP: &[&str] = &["*conflict*"];

/// What the profile says about the plans folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opts {
    /// `[forge].default_owner`: the owner of a bare repository name.
    pub default_owner: Option<String>,
    /// The plan source's `skip` patterns (file names, `*` and `?`).
    pub skip: Vec<String>,
    /// The plan source's `hub` pattern, `{plan}.md`.
    pub hub: String,
}

impl Default for Opts {
    fn default() -> Opts {
        Opts {
            default_owner: None,
            skip: DEFAULT_SKIP.iter().map(|s| s.to_string()).collect(),
            hub: "{plan}.md".into(),
        }
    }
}

// ------------------------------------------------------------------- v1's reader

/// v1 `split_fm`: the frontmatter between a first line `---` and the next `\n---`, and the
/// rest of the text. None when the text does not start with `---\n`.
pub fn split_fm(text: &str) -> (Option<&str>, &str) {
    let Some(rest) = text.strip_prefix("---\n") else {
        return (None, text);
    };
    match rest.find("\n---") {
        Some(pos) => {
            let fm = &rest[..pos];
            let mut after = &rest[pos + 4..];
            if let Some(a) = after.strip_prefix('\n') {
                after = a;
            }
            (Some(fm), after)
        }
        None => (None, text),
    }
}

/// v1 `KEY`: `^([A-Za-z_][\w-]*):(.*)$`.
fn key_line(s: &str) -> Option<(&str, &str)> {
    let (k, v) = s.split_once(':')?;
    let mut chars = k.chars();
    let first = chars.next()?;
    let ok = (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '-');
    ok.then_some((k, v))
}

/// v1 `unq`: trims, and drops one pair of matching `"` or `'`; inside, `\"` and `\\` are
/// unescaped.
pub fn unq(v: &str) -> String {
    let v = v.trim();
    let b = v.as_bytes();
    if b.len() >= 2 && b[0] == b[b.len() - 1] && (b[0] == b'"' || b[0] == b'\'') {
        let inner = &v[1..v.len() - 1];
        if inner.contains('\\') {
            return inner.replace("\\\"", "\"").replace("\\\\", "\\");
        }
        return inner.to_string();
    }
    v.to_string()
}

/// v1 `top_scalars`: every `key: value` line of the frontmatter that starts in column one.
pub fn top_scalars(fm: &str) -> BTreeMap<String, String> {
    let mut d = BTreeMap::new();
    for line in fm.lines() {
        if let Some((k, v)) = key_line(line) {
            d.insert(k.to_string(), unq(v));
        }
    }
    d
}

/// One `prs:` entry as v1 reads it: its keys in order (a repeated key keeps the last value).
pub type Entry = Vec<(String, String)>;

/// The value of `key` in an entry.
pub fn entry_get<'a>(e: &'a Entry, key: &str) -> Option<&'a str> {
    e.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// v1 `block_range` and `parse_prs`: the entries of the `prs:` block, and the lines inside
/// the block v1 ignores (no entry yet, or not `key: value`). None when there is no `prs:`.
pub fn parse_prs(fm: &str) -> Option<(Vec<Entry>, Vec<String>)> {
    let lines: Vec<&str> = fm.lines().collect();
    let start = lines.iter().position(|l| l.starts_with("prs:"))?;
    let mut end = start + 1;
    while end < lines.len() {
        let l = lines[end];
        let cont = l.starts_with([' ', '\t', '-']) || l.trim().is_empty();
        if !cont {
            break;
        }
        end += 1;
    }
    let mut items: Vec<Entry> = Vec::new();
    let mut ignored = Vec::new();
    for l in &lines[start + 1..end] {
        let mut s = l.trim();
        if s.is_empty() {
            continue;
        }
        if let Some(rest) = s.strip_prefix("- ") {
            items.push(Vec::new());
            s = rest.trim();
        }
        let Some(cur) = items.last_mut() else {
            ignored.push(s.to_string());
            continue;
        };
        match key_line(s) {
            Some((k, v)) => {
                let v = unq(v);
                match cur.iter_mut().find(|(ck, _)| ck == k) {
                    Some(slot) => slot.1 = v,
                    None => cur.push((k.to_string(), v)),
                }
            }
            None => ignored.push(s.to_string()),
        }
    }
    Some((items, ignored))
}

/// v1 `Plan.slug`, the plan id when the hub names no `slug`: the initials of the words of
/// the folder name (stop words left out), or the first word cut to 10 characters.
pub fn v1_slug(name: &str) -> String {
    const STOP: &[&str] = &["and", "the", "of", "a", "to", "for", "on", "in"];
    let words: Vec<String> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty() && !STOP.contains(&w.to_ascii_lowercase().as_str()))
        .map(str::to_string)
        .collect();
    let s: String = if words.len() > 1 {
        words
            .iter()
            .filter_map(|w| w.chars().next())
            .collect::<String>()
            .to_ascii_lowercase()
    } else if let Some(w) = words.first() {
        w.to_ascii_lowercase().chars().take(10).collect()
    } else {
        "plan".into()
    };
    let s: String = s.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if s.is_empty() {
        "plan".into()
    } else {
        s
    }
}

/// A `prs[].id` as an item key: characters outside the key pattern become `-`. Err when the
/// result is still not a key (empty, too long, or not starting with a letter or digit).
pub fn sanitize_key(id: &str) -> Result<String, String> {
    let k: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    match ids::item_key(&k) {
        Ok(()) => Ok(k),
        Err(_) => Err(format!("id {id:?} does not make an item key")),
    }
}

/// v1 `PRREF`, searched anywhere in the text: `repo#12`, `owner/repo#12`,
/// `https://github.com/owner/repo/pull/12`. Returns (owner, repo, number).
pub fn parse_pr_ref(s: &str) -> Option<(Option<String>, String, i64)> {
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '-');
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    for (ci, &(i, c)) in chars.iter().enumerate() {
        let sep_len = if c == '#' {
            1
        } else if s[i..].starts_with("/pull/") {
            6
        } else {
            continue;
        };
        let digits: String = s[i + sep_len..]
            .chars()
            .take_while(|d| d.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            continue;
        }
        // The repository: the run of word characters right before the separator.
        let mut j = ci;
        while j > 0 && word(chars[j - 1].1) {
            j -= 1;
        }
        if j == ci {
            continue;
        }
        let repo = s[chars[j].0..i].to_string();
        let mut owner = None;
        if j > 0 && chars[j - 1].1 == '/' {
            let mut k = j - 1;
            while k > 0 && word(chars[k - 1].1) {
                k -= 1;
            }
            if k < j - 1 {
                let o = &s[chars[k].0..chars[j - 1].0];
                // `https://github.com/` is not an owner.
                if o != "github.com" {
                    owner = Some(o.to_string());
                }
            }
        }
        let n = digits.parse().ok()?;
        return Some((owner, repo, n));
    }
    None
}

/// A v1 time (`YYYY-MM-DDTHH:MMZ`, also a date alone or a full RFC 3339 time) as RFC 3339.
pub fn v1_time(s: &str) -> Option<String> {
    let s = s.trim();
    let candidates = [
        s.to_string(),
        s.strip_suffix('Z')
            .map(|t| format!("{t}:00Z"))
            .unwrap_or_default(),
        format!("{s}T00:00:00Z"),
    ];
    candidates
        .iter()
        .find_map(|c| parse_ms(c).ok())
        .map(format_ms)
}

/// One `## Worker report: PR <id> (<date>)` section: the id, the date text and the body (up
/// to the next heading of level one or two).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    /// `<id>`.
    pub id: String,
    /// `<date>`.
    pub date: String,
    /// The text of the section.
    pub body: String,
}

/// The worker report sections of a note's text.
pub fn reports_of(text: &str) -> Vec<Section> {
    let mut out: Vec<Section> = Vec::new();
    let mut cur: Option<(Section, Vec<&str>)> = None;
    let finish = |cur: Option<(Section, Vec<&str>)>, out: &mut Vec<Section>| {
        if let Some((mut s, lines)) = cur {
            s.body = lines
                .join("\n")
                .trim_matches(|c| c == '\n' || c == '\r')
                .trim_end()
                .to_string();
            out.push(s);
        }
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("## Worker report: PR ") {
            finish(cur.take(), &mut out);
            let rest = rest.trim_end();
            let (id, date) = match rest.split_once(' ') {
                Some((id, d)) => (
                    id.to_string(),
                    d.trim()
                        .trim_start_matches('(')
                        .trim_end_matches(')')
                        .to_string(),
                ),
                None => (rest.to_string(), String::new()),
            };
            cur = Some((
                Section {
                    id,
                    date,
                    body: String::new(),
                },
                Vec::new(),
            ));
            continue;
        }
        if line.starts_with("# ") || line.starts_with("## ") {
            finish(cur.take(), &mut out);
            continue;
        }
        if let Some((_, lines)) = cur.as_mut() {
            lines.push(line);
        }
    }
    finish(cur, &mut out);
    out
}

/// The acceptance criteria of an item note: every bullet under a `Done when` heading, in
/// order (agents.md, "An independent review"). A heading of any level whose text is "Done
/// when" (any case, a trailing colon allowed) opens the list, and the next heading closes it.
/// A bullet is `-`, `*`, `+` or a number with `.` or `)`, at any depth, with a task box taken
/// off; a line that goes on from a bullet, with no blank line between, is part of it. The
/// frontmatter and code blocks are skipped.
pub fn done_when(text: &str) -> Vec<String> {
    let (_, body) = split_fm(text);
    let mut out: Vec<String> = Vec::new();
    let (mut inside, mut open) = (false, false);
    let mut fence: Option<&str> = None;
    for line in body.lines() {
        let t = line.trim();
        if let Some(f) = fence {
            if t.starts_with(f) {
                fence = None;
            }
            continue;
        }
        if t.starts_with("```") || t.starts_with("~~~") {
            fence = Some(&t[..3]);
            open = false;
            continue;
        }
        if let Some(title) = heading(t) {
            inside = title
                .trim_end_matches(':')
                .trim_end()
                .eq_ignore_ascii_case("done when");
            open = false;
            continue;
        }
        if !inside || t.is_empty() {
            open = false;
            continue;
        }
        match bullet(t) {
            Some(b) => {
                out.push(b.to_string());
                open = true;
            }
            None if open => {
                if let Some(last) = out.last_mut() {
                    last.push(' ');
                    last.push_str(t);
                }
            }
            None => {}
        }
    }
    out.retain(|c| !c.is_empty());
    out
}

/// The text of a Markdown heading line (`#` to `######`, then a space), else None.
fn heading(t: &str) -> Option<&str> {
    let n = t.bytes().take_while(|b| *b == b'#').count();
    let rest = &t[n..];
    ((1..=6).contains(&n) && (rest.is_empty() || rest.starts_with([' ', '\t'])))
        .then(|| rest.trim().trim_end_matches('#').trim_end())
}

/// The text of a list item line, without its marker and task box, else None.
fn bullet(t: &str) -> Option<&str> {
    let rest = match t.strip_prefix(['-', '*', '+']) {
        Some(r) => r.strip_prefix(' ')?,
        None => {
            let n = t.bytes().take_while(u8::is_ascii_digit).count();
            if n == 0 || n > 9 {
                return None;
            }
            t[n..].strip_prefix(['.', ')'])?.strip_prefix(' ')?
        }
    };
    let rest = rest.trim_start();
    let rest = ["[ ] ", "[x] ", "[X] "]
        .iter()
        .find_map(|b| rest.strip_prefix(b))
        .unwrap_or(rest);
    Some(rest.trim())
}

/// A file name matches a skip pattern (`*` any run, `?` one character), ignoring ASCII case:
/// sync clients name their conflict copies `(conflict …)` or `(Conflicted copy …)`, and the
/// file systems herd runs on mostly ignore case too.
pub fn glob_match(pattern: &str, name: &str) -> bool {
    fn go(p: &[char], n: &[char]) -> bool {
        match p.first() {
            None => n.is_empty(),
            Some('*') => (0..=n.len()).any(|i| go(&p[1..], &n[i..])),
            Some('?') => !n.is_empty() && go(&p[1..], &n[1..]),
            Some(c) => n.first().is_some_and(|x| x.eq_ignore_ascii_case(c)) && go(&p[1..], &n[1..]),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    go(&p, &n)
}

// ----------------------------------------------------------------------- reading

/// What [`read_stable`] read.
#[derive(Debug, Default)]
pub struct Read {
    /// Notes whose two reads agree: path and text.
    pub notes: BTreeMap<PathBuf, String>,
    /// Notes that changed between the two reads, could not be read, or vanished.
    pub refused: Vec<(PathBuf, String)>,
}

/// data.md section 10a: every note is read whole twice, with `pause` between the
/// two passes (500 ms in the CLI); a note is accepted only when both reads give the same
/// bytes. A note that is missing, unreadable or changing is not read and is listed.
pub fn read_stable(
    paths: &[PathBuf],
    read: &dyn Fn(&Path) -> std::io::Result<Vec<u8>>,
    pause: &dyn Fn(),
) -> Read {
    let mut out = Read::default();
    let first: Vec<(PathBuf, std::io::Result<Vec<u8>>)> =
        paths.iter().map(|p| (p.clone(), read(p))).collect();
    pause();
    for (p, a) in first {
        let b = read(&p);
        match (a, b) {
            (Ok(a), Ok(b)) if a == b => {
                out.notes
                    .insert(p, String::from_utf8_lossy(&a).into_owned());
            }
            (Ok(_), Ok(_)) => out.refused.push((p, "changed while it was read".into())),
            (Err(e), _) | (_, Err(e)) => out.refused.push((p, format!("cannot read: {e}"))),
        }
    }
    out
}

// ----------------------------------------------------------------------- mapping

/// One plan folder, mapped.
#[derive(Clone, Debug, Default)]
pub struct Parsed {
    /// The folder's name.
    pub name: String,
    /// `plan.import`'s plan.
    pub plan: Option<ImportPlan>,
    /// v1 tracks the plan: its hub names a planner or a note has a `prs:` entry.
    pub tracked: bool,
    /// The items, in note order.
    pub items: Vec<ImportItem>,
    /// The planner first, then the workers.
    pub sessions: Vec<ImportSession>,
    /// The reports, by note.
    pub reports: Vec<ImportReport>,
    /// What could not be mapped.
    pub unmapped: Vec<String>,
    /// Files left out by a skip pattern.
    pub skipped_files: Vec<String>,
    /// Why the whole plan cannot be imported, if it cannot.
    pub error: Option<String>,
}

/// The hub's file name in a plan folder.
pub fn hub_name(opts: &Opts, plan: &str) -> String {
    opts.hub.replace("{plan}", plan)
}

/// Maps one plan folder. `dir` is the folder (absolute), `notes` the accepted notes of the
/// folder by file name (the hub among them when it was read), `refused` the notes that were
/// not read and why.
pub fn parse_plan(
    dir: &Path,
    notes: &BTreeMap<String, String>,
    refused: &[(String, String)],
    opts: &Opts,
) -> Parsed {
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut out = Parsed {
        name: name.clone(),
        ..Parsed::default()
    };
    let hub = hub_name(opts, &name);
    if let Some((_, why)) = refused.iter().find(|(f, _)| *f == hub) {
        out.error = Some(format!("hub note {hub}: {why}"));
        return out;
    }
    for (f, why) in refused {
        out.unmapped.push(format!(
            "note {f:?} not read ({why}); its entries are not imported"
        ));
    }
    let hub_fm = notes
        .get(&hub)
        .and_then(|t| split_fm(t).0)
        .map(top_scalars)
        .unwrap_or_default();
    // Plan id: the hub's slug, else a slug made from the folder name (v1's rule).
    let slug = v1_slug(&name);
    let id = match hub_fm.get("slug").filter(|s| !s.is_empty()) {
        Some(s) if ids::plan_id(s).is_ok() => s.clone(),
        Some(s) => {
            out.unmapped.push(format!(
                "hub slug {s:?} is not a plan id; the plan id is {slug}"
            ));
            slug
        }
        None => slug,
    };
    let title = clip(&name, 200);
    let source_ref = dir.to_str().map(str::to_string).filter(|p| abs_path_ok(p));
    if source_ref.is_none() {
        out.unmapped.push(format!(
            "folder path {dir:?} cannot be stored as the plan source"
        ));
    }
    out.plan = Some(ImportPlan {
        id: id.clone(),
        title,
        source_kind: SourceKind::MarkdownDir,
        source_ref,
    });
    // The planner: skipped when both are empty.
    let planner = hub_fm.get("planner").filter(|s| !s.is_empty()).cloned();
    let planner_session = hub_fm
        .get("planner_session")
        .filter(|s| !s.is_empty())
        .cloned();
    if let Some(s) = session_of(
        Role::Planner,
        None,
        planner,
        planner_session,
        &mut out.unmapped,
        "the planner",
    ) {
        out.sessions.push(s);
    }
    out.tracked = hub_fm.get("planner").is_some_and(|p| !p.is_empty());
    // The notes, in file-name order.
    struct Raw {
        note: String,
        key: String,
        entry: Entry,
    }
    let mut raws: Vec<Raw> = Vec::new();
    let mut note_reports: Vec<(String, Vec<Section>)> = Vec::new();
    let mut note_fms: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (file, text) in notes {
        if *file == hub || V1_NOT_NOTES.contains(&file.as_str()) {
            continue;
        }
        let (fm, _) = split_fm(text);
        let sections = reports_of(text);
        let Some((entries, ignored)) = fm.and_then(parse_prs) else {
            for s in &sections {
                out.unmapped.push(format!(
                    "report for PR {} in {file:?}: the note has no prs entries",
                    s.id
                ));
            }
            continue;
        };
        out.tracked |= !entries.is_empty();
        for l in ignored {
            out.unmapped
                .push(format!("{file:?}: prs line not read: {l:?}"));
        }
        note_fms.insert(file.clone(), fm.map(top_scalars).unwrap_or_default());
        for e in entries {
            let Some(v1_id) = entry_get(&e, "id").filter(|s| !s.is_empty()) else {
                out.unmapped
                    .push(format!("{file:?}: an entry without an id is not imported"));
                continue;
            };
            match sanitize_key(v1_id) {
                Ok(key) => raws.push(Raw {
                    note: file.clone(),
                    key,
                    entry: e,
                }),
                Err(why) => out
                    .unmapped
                    .push(format!("{file:?}: {why}; the entry is not imported")),
            }
        }
        note_reports.push((file.clone(), sections));
    }
    // Two entries that end with the same key are an error for both.
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    for r in &raws {
        *count.entry(r.key.clone()).or_default() += 1;
    }
    let dup: BTreeSet<String> = count
        .into_iter()
        .filter(|(_, n)| *n > 1)
        .map(|(k, _)| k)
        .collect();
    for k in &dup {
        let from: Vec<String> = raws
            .iter()
            .filter(|r| &r.key == k)
            .map(|r| {
                format!(
                    "{:?} id {:?}",
                    r.note,
                    entry_get(&r.entry, "id").unwrap_or("")
                )
            })
            .collect();
        out.unmapped.push(format!(
            "key {k} comes from more than one entry ({}); none of them is imported",
            from.join(", ")
        ));
    }
    // The entries that map, by note and v1 id, for the reports.
    let mut by_note_id: BTreeMap<(String, String), (String, Option<String>)> = BTreeMap::new();
    for r in raws.iter().filter(|r| !dup.contains(&r.key)) {
        let fm = note_fms.get(&r.note).cloned().unwrap_or_default();
        let note_path = dir.join(&r.note);
        let (item, sess, earliest) = map_entry(
            &r.key,
            &r.entry,
            &r.note,
            &note_path,
            &fm,
            opts,
            &mut out.unmapped,
        );
        let v1_id = entry_get(&r.entry, "id").unwrap_or("").to_string();
        by_note_id.insert((r.note.clone(), v1_id), (r.key.clone(), earliest));
        out.items.push(item);
        if let Some(s) = sess {
            out.sessions.push(s);
        }
    }
    let dropped_keys: BTreeSet<(String, String)> = raws
        .iter()
        .filter(|r| dup.contains(&r.key))
        .map(|r| {
            (
                r.note.clone(),
                entry_get(&r.entry, "id").unwrap_or("").to_string(),
            )
        })
        .collect();
    for (file, sections) in note_reports {
        for s in sections {
            let k = (file.clone(), s.id.clone());
            let Some((key, earliest)) = by_note_id.get(&k) else {
                let why = if dropped_keys.contains(&k) {
                    "its entry is not imported"
                } else {
                    "no entry of the note has that id"
                };
                out.unmapped.push(format!(
                    "report for PR {} ({}) in {file:?} not imported: {why}",
                    s.id, s.date
                ));
                continue;
            };
            if s.body.trim().is_empty() {
                out.unmapped.push(format!(
                    "report for PR {} ({}) in {file:?} is empty",
                    s.id, s.date
                ));
                continue;
            }
            // The date it was written; a missing one is the earliest time the entry gives.
            let created_at = v1_time(&s.date).or_else(|| earliest.clone());
            out.reports.push(ImportReport {
                item: key.clone(),
                body: s.body,
                created_at,
            });
        }
    }
    out
}

/// `s` without control characters, cut to at most `max` bytes on a character boundary.
pub fn clip(s: &str, max: usize) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).collect();
    if s.len() <= max {
        return s;
    }
    let mut cut = max;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    s[..cut].to_string()
}

/// An absolute path that can be stored as a note path or a plan source (`kinds::abs_path`).
pub fn abs_path_ok(p: &str) -> bool {
    p.starts_with('/')
        && p.len() <= 1024
        && !p.split('/').any(|x| x == "..")
        && !p.chars().any(|c| c.is_control() || c == '\\' || c == '"')
}

/// A session from a v1 name and harness session id; None (and a line in `unmapped` when
/// something was given) when nothing usable is left.
fn session_of(
    role: Role,
    item: Option<String>,
    name: Option<String>,
    harness_session: Option<String>,
    unmapped: &mut Vec<String>,
    what: &str,
) -> Option<ImportSession> {
    let name = match name {
        Some(n) if ids::agent_name(&n).is_ok() => Some(n),
        Some(n) => {
            unmapped.push(format!("{what}: name {n:?} is not an agent name; left out"));
            None
        }
        None => None,
    };
    let harness_session = match harness_session {
        Some(h) if herd_protocol::kinds::harness_session(&h).is_ok() => Some(h),
        Some(h) => {
            unmapped.push(format!(
                "{what}: session {h:?} is not a harness session id; left out"
            ));
            None
        }
        None => None,
    };
    if name.is_none() && harness_session.is_none() {
        return None;
    }
    Some(ImportSession {
        role,
        item,
        name,
        harness_session,
    })
}

/// The repository of an entry: `owner/name`, or a bare name with the default owner.
pub fn repo_of(raw: &str, opts: &Opts) -> Option<String> {
    let full = if raw.contains('/') {
        raw.to_string()
    } else {
        format!("{}/{raw}", opts.default_owner.as_deref()?)
    };
    ids::repo(&full).ok().map(|_| full)
}

/// Maps one entry (data.md section 10's table). Returns the item, its worker session and
/// the earliest time the entry gives (RFC 3339).
fn map_entry(
    key: &str,
    e: &Entry,
    note: &str,
    note_path: &Path,
    note_fm: &BTreeMap<String, String>,
    opts: &Opts,
    unmapped: &mut Vec<String>,
) -> (ImportItem, Option<ImportSession>, Option<String>) {
    let mut extra = Map::new();
    let v1_id = entry_get(e, "id").unwrap_or("");
    if v1_id != key {
        extra.insert("v1_id".into(), json!(v1_id));
    }
    let what = format!("{note:?} PR {v1_id}");
    let get = |k: &str| {
        entry_get(e, k)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let title = note_fm
        .get("title")
        .filter(|t| !t.trim().is_empty())
        .map(|t| clip(t, 200))
        .unwrap_or_else(|| clip(note.strip_suffix(".md").unwrap_or(note), 200));
    let note_path = note_path
        .to_str()
        .map(str::to_string)
        .filter(|p| abs_path_ok(p));
    if note_path.is_none() {
        unmapped.push(format!("{what}: the note path cannot be stored"));
    }
    if let Some(d) = note_fm.get("depends_on").filter(|d| !d.is_empty()) {
        extra.insert("depends_on_text".into(), json!(d));
    }
    let mut repo = None;
    if let Some(r) = get("repo") {
        match repo_of(&r, opts) {
            Some(full) => repo = Some(full),
            None => {
                extra.insert("v1_repo".into(), json!(r));
                unmapped.push(format!(
                    "{what}: repo {r:?} is not owner/name and there is no default owner; kept in extra.v1_repo"
                ));
            }
        }
    }
    let ticket = get("ticket").map(|t| clip(&t, 200));
    let mut branch = None;
    if let Some(b) = get("branch") {
        if ids::branch(&b).is_ok() {
            branch = Some(b);
        } else {
            extra.insert("v1_branch".into(), json!(b));
            unmapped.push(format!(
                "{what}: branch {b:?} is not a branch name; kept in extra.v1_branch"
            ));
        }
    }
    let mut pr_number = None;
    if let Some(pr) = get("pr") {
        match parse_pr_ref(&pr) {
            Some((owner, name, n)) => {
                pr_number = Some(n);
                let owner = owner.or_else(|| opts.default_owner.clone());
                let from_pr = owner
                    .map(|o| format!("{o}/{name}"))
                    .filter(|r| ids::repo(r).is_ok());
                match (&repo, from_pr) {
                    (None, Some(r)) => repo = Some(r),
                    (Some(have), Some(r)) if *have != r => {
                        extra.insert("v1_pr".into(), json!(pr));
                        unmapped.push(format!(
                            "{what}: pr {pr:?} names {r}, the entry's repo is {have}; kept in extra.v1_pr"
                        ));
                    }
                    _ => {}
                }
            }
            None => {
                extra.insert("v1_pr".into(), json!(pr));
                unmapped.push(format!(
                    "{what}: pr {pr:?} is not a PR reference; kept in extra.v1_pr"
                ));
            }
        }
    }
    let (state, blocked_from) = match get("status").as_deref() {
        None => (ItemState::Todo, None),
        Some("todo") => (ItemState::Todo, None),
        Some("running") => (ItemState::Running, None),
        Some("draft") => (ItemState::Draft, None),
        Some("ready") => (ItemState::Ready, None),
        Some("blocked") => (ItemState::Blocked, Some(ItemState::Running)),
        Some("merged") => (ItemState::Done, None),
        Some("closed") => (ItemState::Closed, None),
        Some(other) => {
            extra.insert("v1_status".into(), json!(other));
            unmapped.push(format!("{what}: status {other:?} is not a v1 state; the item is todo, kept in extra.v1_status"));
            (ItemState::Todo, None)
        }
    };
    let mut time = |k: &str, extra: &mut Map<String, Value>| -> Option<String> {
        let raw = get(k)?;
        match v1_time(&raw) {
            Some(t) => Some(t),
            None => {
                extra.insert(format!("v1_{k}"), json!(raw));
                unmapped.push(format!(
                    "{what}: {k} {raw:?} is not a time; kept in extra.v1_{k}"
                ));
                None
            }
        }
    };
    let started_at = time("started", &mut extra);
    let updated_at = time("updated", &mut extra);
    if let Some(r) = get("review") {
        extra.insert("v1_review".into(), json!(r));
    }
    const MAPPED: &[&str] = &[
        "id", "repo", "ticket", "branch", "pr", "worker", "session", "status", "started",
        "updated", "review",
    ];
    for (k, v) in e {
        if !MAPPED.contains(&k.as_str()) && !v.is_empty() {
            extra.insert(k.clone(), json!(v));
        }
    }
    let earliest = [&started_at, &updated_at]
        .into_iter()
        .flatten()
        .min_by_key(|t| parse_ms(t).unwrap_or(i64::MAX))
        .cloned();
    let session = session_of(
        Role::Worker,
        Some(key.to_string()),
        get("worker"),
        get("session"),
        unmapped,
        &format!("{what} worker"),
    );
    let item = ImportItem {
        key: key.to_string(),
        title,
        state,
        blocked_from,
        repo,
        ticket,
        branch,
        pr_number,
        note_path,
        started_at,
        updated_at,
        extra,
    };
    (item, session, earliest)
}

// ------------------------------------------------------------ new-style item notes

/// A note's `depends_on`, as the plan source reads it (data.md, Known limits, item 5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Deps {
    /// No `depends_on`, or an empty one (`depends_on:` with nothing under it, `[]`).
    Absent,
    /// Structured: item keys of the same plan, or `plan/key` ids, from a YAML list (`[3a, 3b]`
    /// or `- 3a` lines under the key) or from one line of keys separated by commas
    /// (`3a, 3b`). Each becomes an edge.
    Keys(Vec<String>),
    /// Anything else, verbatim (`none` too): stored in
    /// `extra.depends_on_text`, no edge.
    Text(String),
}

/// An item key, or a `plan/key` item id.
fn is_ref(s: &str) -> bool {
    ids::item_key(s).is_ok() || ids::item_id(s).is_ok()
}

/// The `- value` lines under `key:` (a block list), when `key:` has no value of its own.
/// None when there is no such line.
pub fn block_list(fm: &str, key: &str) -> Option<Vec<String>> {
    let lines: Vec<&str> = fm.lines().collect();
    let start = lines.iter().position(|l| {
        l.strip_prefix(key)
            .and_then(|r| r.strip_prefix(':'))
            .is_some_and(|v| v.trim().is_empty())
    })?;
    let mut out = Vec::new();
    for l in &lines[start + 1..] {
        if l.trim().is_empty() {
            continue;
        }
        if !l.starts_with([' ', '\t', '-']) {
            break;
        }
        match l.trim().strip_prefix('-') {
            Some(v) => out.push(unq(v)),
            None => break,
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Keys when every element is an item key or id, else the elements as text.
fn deps_of_list(elems: Vec<String>, raw: &str) -> Deps {
    let elems: Vec<String> = elems.into_iter().filter(|e| !e.is_empty()).collect();
    if elems.is_empty() {
        return Deps::Absent;
    }
    if elems.iter().all(|e| is_ref(e)) {
        Deps::Keys(elems)
    } else {
        Deps::Text(raw.to_string())
    }
}

/// The `depends_on` of a note's frontmatter (data.md, Known limits, item 5): structured where it
/// is a list of item keys, free text otherwise.
pub fn depends_on(fm: &str) -> Deps {
    let scalars = top_scalars(fm);
    let Some(v) = scalars.get("depends_on") else {
        return Deps::Absent;
    };
    if v.is_empty() {
        return match block_list(fm, "depends_on") {
            Some(list) => {
                let raw = list.join(", ");
                deps_of_list(list, &raw)
            }
            None => Deps::Absent,
        };
    }
    if let Some(inner) = v.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        return deps_of_list(inner.split(',').map(unq).collect(), v);
    }
    if v.eq_ignore_ascii_case("none") {
        return Deps::Text(v.clone());
    }
    deps_of_list(v.split(',').map(|p| p.trim().to_string()).collect(), v)
}

/// One new-style item note: a note whose frontmatter names its item `id` and has no `prs:`
/// block. Its fields are static (id, title, repo, depends_on; herd
/// also reads `kind` when it creates the item, and `ticket`). Its state, sessions and reports
/// live in herd's database only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteItem {
    /// The note's file name.
    pub note: String,
    /// `id`: the item key.
    pub key: String,
    /// `title`, else the file name without `.md`.
    pub title: String,
    /// `kind` (`pr`, `direct`, `research`, `task`), `pr` when absent. Used when the item is
    /// created; a done rule never changes afterwards.
    pub done_rule: herd_protocol::DoneRule,
    /// `repo` as `owner/name` (a bare name gets the default owner).
    pub repo: Option<String>,
    /// `repo` when it is not a repository name (`none (by hand)`): kept in `extra.repo_text`.
    pub repo_text: Option<String>,
    /// `ticket`.
    pub ticket: Option<String>,
    /// `depends_on`.
    pub deps: Deps,
}

/// The new-style item of one note, if it is one (see [`NoteItem`]). A note with a `prs:`
/// block is a v1 note and none; a note with an `id` that is not an item key, or a `kind`
/// that is not one of the four, is none and says why in `unmapped`.
pub fn note_item(
    file: &str,
    text: &str,
    opts: &Opts,
    unmapped: &mut Vec<String>,
) -> Option<NoteItem> {
    let (fm, _) = split_fm(text);
    let fm = fm?;
    let scalars = top_scalars(fm);
    let id = scalars.get("id").filter(|s| !s.is_empty())?;
    if parse_prs(fm).is_some() {
        unmapped.push(format!(
            "{file:?}: id {id:?} is not read: the note has a prs: block, whose entries are the items"
        ));
        return None;
    }
    if ids::item_key(id).is_err() {
        unmapped.push(format!(
            "{file:?}: id {id:?} is not an item key (letters, digits, '.', '_', '-'; at most 32); the note is not read as an item"
        ));
        return None;
    }
    let done_rule = match scalars.get("kind").filter(|s| !s.is_empty()) {
        None => herd_protocol::DoneRule::PrMerged,
        Some(k) => match herd_protocol::DoneRule::from_input_kind(k) {
            Ok(r) => r,
            Err(_) => {
                unmapped.push(format!(
                    "{file:?}: kind {k:?} is not pr, direct, research or task; the note is not read as an item"
                ));
                return None;
            }
        },
    };
    let title = scalars
        .get("title")
        .filter(|t| !t.trim().is_empty())
        .map(|t| clip(t, 200))
        .unwrap_or_else(|| clip(file.strip_suffix(".md").unwrap_or(file), 200));
    let (repo, repo_text) = match scalars.get("repo").filter(|r| !r.is_empty()) {
        None => (None, None),
        Some(r) => match repo_of(r, opts) {
            Some(full) => (Some(full), None),
            None => {
                unmapped.push(format!(
                    "{file:?}: repo {r:?} is not owner/name (or a bare name with a default owner); kept in extra.repo_text"
                ));
                (None, Some(clip(r, 200)))
            }
        },
    };
    let ticket = scalars
        .get("ticket")
        .filter(|t| !t.is_empty())
        .map(|t| clip(t, 200));
    Some(NoteItem {
        note: file.to_string(),
        key: id.clone(),
        title,
        done_rule,
        repo,
        repo_text,
        ticket,
        deps: depends_on(fm),
    })
}
