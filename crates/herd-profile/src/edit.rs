//! The owner's edits of profile files from the board (profile.md section 4, "Editing from the
//! board"; wire.md `profile.read`, `profile.write`, `profile.set`).
//!
//! - [`editable`]: which files the board may write.
//! - [`set`]: one key set or removed, format-preserving: comments, order and spacing stay.
//! - [`syntax_error`]: a TOML syntax error with its line and column.
//! - [`preview`]: what a new copy changes against the approved one, each change marked as
//!   applying at once or waiting for the owner's approval, and a unified diff.
//! - [`on_approved`]: the owner's [`set`]s made on the approved copy too, when a change already
//!   waiting in the live file doesn't touch their keys, so herdd can weigh and apply the
//!   owner's change apart from it.
//!
//! Nothing here writes a file: herdd checks and writes (`ack::stage_live`, `ack::create_live`)
//! and its profile watcher installs or files an `ack` exactly as for a change made by hand.

use std::collections::BTreeSet;

use serde::Serialize;
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, TableLike, Value};

use crate::ack::{self, ChangeClass};
use crate::diff;

/// The most parts a [`set`] path may have.
pub const PATH_MAX: usize = 8;

/// Whether the board may write `rel`: `profile.toml`, `policy.toml`, `rules.toml` or a
/// `harness/<name>.toml`. Templates are edited in the profile directory. herdd also requires a
/// harness file to be one the profile already has.
pub fn editable(rel: &str) -> bool {
    match rel {
        "profile.toml" | "policy.toml" | "rules.toml" => true,
        r => r.starts_with("harness/") && ack::is_profile_file(r),
    }
}

/// The word for a change class on the wire: `unchanged`, `free`, `tighten` or `guarded`.
pub fn class_word(c: ChangeClass) -> &'static str {
    match c {
        ChangeClass::Unchanged => "unchanged",
        ChangeClass::Free => "free",
        ChangeClass::Tighten => "tighten",
        ChangeClass::Guarded => "guarded",
    }
}

/// One part of a [`set`] path: a key of a table, or for an array of tables (`[[lane]]`) the
/// `name` of one of its tables or its position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seg {
    /// A key; in an array of tables, the table whose `name` is this.
    Key(String),
    /// A position in an array of tables, from 0.
    Index(usize),
}

impl std::fmt::Display for Seg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Seg::Key(k) => write!(f, "{k}"),
            Seg::Index(i) => write!(f, "{i}"),
        }
    }
}

/// The path of a [`set`] from its JSON form: a list of strings and positions.
pub fn path_of(v: &serde_json::Value) -> Result<Vec<Seg>, String> {
    let list = v
        .as_array()
        .ok_or("path is a list of keys, such as [\"levels\", \"pr.merge\"]")?;
    if list.is_empty() || list.len() > PATH_MAX {
        return Err(format!("path has 1 to {PATH_MAX} parts"));
    }
    list.iter()
        .map(|p| match p {
            serde_json::Value::String(s) if !s.is_empty() && s.len() <= 128 => {
                Ok(Seg::Key(s.clone()))
            }
            serde_json::Value::Number(n) => n
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .map(Seg::Index)
                .ok_or_else(|| format!("{n} is not a position")),
            other => Err(format!("{other} is not a key or a position")),
        })
        .collect()
}

enum Node<'a> {
    /// A table; `root` for the document itself.
    T(&'a mut dyn TableLike, bool),
    /// `[[name]]` tables.
    Aot(&'a mut ArrayOfTables),
    /// An inline array (of inline tables, when a path goes through it).
    Arr(&'a mut Array),
    /// Not there: a removal under it removes nothing.
    Missing,
}

fn node_of<'a>(item: &'a mut Item, at: &str) -> Result<Node<'a>, String> {
    match item {
        Item::Table(t) => Ok(Node::T(t, false)),
        Item::ArrayOfTables(a) => Ok(Node::Aot(a)),
        Item::Value(Value::InlineTable(t)) => Ok(Node::T(t, false)),
        Item::Value(Value::Array(a)) => Ok(Node::Arr(a)),
        _ => Err(format!("{at} is a value, not a table")),
    }
}

fn named(t: &dyn TableLike, name: &str) -> bool {
    t.get("name").and_then(Item::as_str) == Some(name)
}

fn step<'a>(node: Node<'a>, seg: &Seg, create: bool, at: &str) -> Result<Node<'a>, String> {
    match node {
        Node::Missing => Ok(Node::Missing),
        Node::T(t, root) => {
            let Seg::Key(k) = seg else {
                return Err(format!("{at} is a table: name a key, not a position"));
            };
            if t.get(k).is_none() {
                if !create {
                    return Ok(Node::Missing);
                }
                // A new table at the top is a [table] of its own; inside one it is an inline
                // table on its key's line, as the example profile writes a lane's dim and dark.
                let fresh = if root {
                    Item::Table(Table::new())
                } else {
                    Item::Value(Value::InlineTable(InlineTable::new()))
                };
                t.insert(k, fresh);
            }
            let item = t
                .get_mut(k)
                .ok_or_else(|| format!("{at}.{k} cannot be made"))?;
            node_of(item, &format!("{at}.{k}"))
        }
        Node::Aot(a) => {
            let t = match seg {
                Seg::Key(name) => a.iter_mut().find(|t| named(*t, name)),
                Seg::Index(i) => a.get_mut(*i),
            };
            match t {
                Some(t) => Ok(Node::T(t, false)),
                None if create => Err(format!("{at} has no table {seg}")),
                None => Ok(Node::Missing),
            }
        }
        Node::Arr(arr) => {
            let v = match seg {
                Seg::Key(name) => arr
                    .iter_mut()
                    .find(|v| v.as_inline_table().is_some_and(|t| named(t, name))),
                Seg::Index(i) => arr.get_mut(*i),
            };
            match v {
                Some(Value::InlineTable(t)) => Ok(Node::T(t, false)),
                Some(_) => Err(format!("{at}[{seg}] is not a table")),
                None if create => Err(format!("{at} has no table {seg}")),
                None => Ok(Node::Missing),
            }
        }
    }
}

fn to_value(v: &serde_json::Value) -> Result<Value, String> {
    Ok(match v {
        serde_json::Value::Null => {
            return Err("null removes a key; it cannot be inside a value".into())
        }
        serde_json::Value::Bool(b) => Value::from(*b),
        serde_json::Value::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => Value::from(i),
            (None, Some(f)) => Value::from(f),
            _ => return Err(format!("{n} is not a TOML number")),
        },
        serde_json::Value::String(s) => Value::from(s.as_str()),
        serde_json::Value::Array(a) => {
            let mut out = Array::new();
            for x in a {
                out.push(to_value(x)?);
            }
            Value::Array(out)
        }
        serde_json::Value::Object(m) => {
            let mut t = InlineTable::new();
            for (k, x) in m {
                t.insert(k, to_value(x)?);
            }
            Value::InlineTable(t)
        }
    })
}

fn to_item(v: &serde_json::Value, root: bool) -> Result<Item, String> {
    match (v, root) {
        // A table at the top, such as `[reviews]` turned on: a [table] of its own.
        (serde_json::Value::Object(m), true) => {
            let mut t = Table::new();
            for (k, x) in m {
                t.insert(k, Item::Value(to_value(x)?));
            }
            Ok(Item::Table(t))
        }
        _ => Ok(Item::Value(to_value(v)?)),
    }
}

/// Sets the key at `path` to `value` (JSON: a string, number, boolean, list or table), or
/// removes it when `value` is None, and gives the new text. Everything else stays as written:
/// comments, order, spacing, and a replaced value's own trailing comment. Missing tables on the
/// way are made: a [table] at the top, an inline table inside one. In an array of tables a
/// part names a table by its `name` (a lane) or its position. A path that ends at a name in
/// one of [`NAMED_LISTS`] (`["lane", "docs"]`) sets, adds or removes that whole table. Removing
/// what is not there changes nothing.
pub fn set(text: &str, path: &[Seg], value: Option<&serde_json::Value>) -> Result<String, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| {
        format!("the file does not parse: {}", e.message().trim())
    })?;
    let (last, parents) = path.split_last().ok_or("give a path")?;
    let Seg::Key(key) = last else {
        return Err("the last part of a path is a key".into());
    };
    // A whole table of a named list (`["lane", "docs"]`): the list is made when it is missing.
    if let ([Seg::Key(list)], Some(_)) = (parents, value) {
        if NAMED_LISTS.contains(&list.as_str()) && doc.get(list).is_none() {
            doc.insert(list, Item::ArrayOfTables(ArrayOfTables::new()));
        }
    }
    let mut node = Node::T(doc.as_table_mut(), true);
    let mut at = String::new();
    for seg in parents {
        node = step(node, seg, value.is_some(), &at)?;
        if !at.is_empty() {
            at.push('.');
        }
        at.push_str(&seg.to_string());
    }
    match node {
        Node::Missing => {}
        Node::T(t, root) => match value {
            None => {
                t.remove(key);
            }
            Some(v) => {
                let mut item = to_item(v, root)?;
                match t.get_mut(key) {
                    Some(slot) => {
                        // The key and its line stay; a value keeps its own comment.
                        if let (Some(old), Some(new)) = (slot.as_value(), item.as_value_mut()) {
                            *new.decor_mut() = old.decor().clone();
                        }
                        *slot = item;
                    }
                    None => {
                        t.insert(key, item);
                    }
                }
            }
        },
        Node::Aot(a) => named_table(a, key, value, &at)?,
        Node::Arr(_) => {
            return Err(format!(
                "{at} is a list of tables: name one of them, then a key in it"
            ))
        }
    }
    Ok(doc.to_string())
}

/// The lists of tables whose tables have a `name` (`[[lane]]`): a [`set`] path of the list and
/// a name sets that whole table, adds it at the end when there is none, or removes it.
pub const NAMED_LISTS: &[&str] = &["lane"];

/// The whole table named `name` of a list of tables: replaced in place (the comments above it
/// stay), added at the end when there is none, or removed with no value. The table's `name`
/// comes first; a `name` in the value is ignored.
fn named_table(
    a: &mut ArrayOfTables,
    name: &str,
    value: Option<&serde_json::Value>,
    at: &str,
) -> Result<(), String> {
    let Some(v) = value else {
        a.retain(|t| !named(t, name));
        return Ok(());
    };
    let serde_json::Value::Object(m) = v else {
        return Err(format!(
            "{at} {name} is a table: give its keys, such as {{\"max_hours\": 8}}"
        ));
    };
    let mut t = Table::new();
    t.insert("name", Item::Value(Value::from(name)));
    for (k, x) in m {
        if k != "name" {
            t.insert(k, Item::Value(to_value(x)?));
        }
    }
    let at = a.iter().position(|t| named(t, name));
    match at.and_then(|i| a.get_mut(i)) {
        Some(old) => {
            *t.decor_mut() = old.decor().clone();
            *old = t;
        }
        None => a.push(t),
    }
    Ok(())
}

/// A TOML text as JSON (tables as objects, dates as strings), for the board to read values
/// from; None when it does not parse.
pub fn doc_json(text: &str) -> Option<serde_json::Value> {
    let t = text.parse::<toml::Table>().ok()?;
    serde_json::to_value(t).ok()
}

/// The value at `path` in a file read by [`doc_json`], found as [`set`] finds it (a key of a
/// table, a table of a list by its `name` or its position); None when it is not there.
pub fn value_at<'a>(doc: &'a serde_json::Value, path: &[Seg]) -> Option<&'a serde_json::Value> {
    use serde_json::Value as J;
    let mut v = doc;
    for seg in path {
        v = match (v, seg) {
            (J::Object(m), Seg::Key(k)) => m.get(k)?,
            (J::Array(a), Seg::Key(k)) => a
                .iter()
                .find(|t| t.get("name").and_then(J::as_str) == Some(k))?,
            (J::Array(a), Seg::Index(i)) => a.get(*i)?,
            _ => return None,
        };
    }
    Some(v)
}

/// The owner's [`set`]s made on the approved copy as well, so they can be weighed, and applied,
/// apart from a change that already waits in the live file. Only when each path is the same
/// in `live` and in `approved` (the waiting change doesn't touch it), so a value the board
/// worked out from the live file means the same there, and no path names a table by its
/// position, which can be another table in the other copy. None otherwise, when there is no
/// approved copy, or when a set can't be made on it.
pub fn on_approved(
    live: &str,
    approved: Option<&str>,
    sets: &[(&[Seg], Option<&serde_json::Value>)],
) -> Option<String> {
    let approved = approved?;
    let (l, a) = (doc_json(live)?, doc_json(approved)?);
    for (path, _) in sets {
        if path.iter().any(|s| matches!(s, Seg::Index(_)))
            || value_at(&l, path) != value_at(&a, path)
        {
            return None;
        }
    }
    let mut out = approved.to_string();
    for (path, value) in sets {
        out = set(&out, path, *value).ok()?;
    }
    Some(out)
}

/// A TOML syntax error: where it is (1-based line and column) and what it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SyntaxError {
    /// The 1-based line.
    pub line: u32,
    /// The 1-based column, in characters.
    pub column: u32,
    /// The parser's words.
    pub message: String,
}

/// The first TOML syntax error of `text`, or None when it parses as TOML.
pub fn syntax_error(text: &str) -> Option<SyntaxError> {
    let e = text.parse::<DocumentMut>().err()?;
    let at = e.span().map(|s| s.start).unwrap_or(0).min(text.len());
    let at = (0..=at)
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0);
    let before = &text[..at];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    let message = e.message().trim().to_string();
    Some(SyntaxError {
        line: u32::try_from(line).unwrap_or(u32::MAX),
        column: u32::try_from(column).unwrap_or(u32::MAX),
        message: if message.is_empty() {
            "invalid TOML".into()
        } else {
            message
        },
    })
}

/// One change of a new copy, in words, and whether it waits for the owner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Change {
    /// One short clause per change, as `ack.diff` gives them.
    pub what: Vec<String>,
    /// True: it waits for the owner's approval; false: it applies at once. Every change of a
    /// file that waits waits: herd installs a file whole, so nothing in it applies before the
    /// approve.
    pub waits: bool,
    /// True when this change loosens: alone it would wait too. A change of a file that waits
    /// with `loosens` false waits only because another change in the file loosens.
    pub loosens: bool,
}

/// What a new copy of a profile file would do against the approved copy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Preview {
    /// [`class_word`] of the whole file: what herd does once it is written.
    pub class: &'static str,
    /// True when the file waits for the owner's approval (`guarded`).
    pub waits: bool,
    /// Each change, marked.
    pub changes: Vec<Change>,
    /// A unified diff from the approved copy to the new one.
    pub diff: String,
    /// True when the diff was cut at its cap.
    pub diff_truncated: bool,
}

/// What `new` would change against the approved copy `approved` (None: there is none) of
/// `rel`. The class of the whole file is herd's own ([`ack::classify`]): it decides what
/// happens. For `policy.toml` and `profile.toml` each top-level key that differs is one change
/// (each kind of `[levels]` and each `[[lane]]` by name on its own), and `loosens` says whether
/// it would wait if it were the only one; if the file waits but no single change loosens (two
/// changes that loosen only together), every change is marked as loosening. When the file
/// waits, every change waits with it; when it doesn't, none does.
pub fn preview(rel: &str, approved: Option<&str>, new: &str) -> Preview {
    let class = ack::classify(rel, approved, new);
    let waits = class == ChangeClass::Guarded;
    let (diff, diff_truncated) = diff::unified(
        approved.unwrap_or(""),
        new,
        &format!("approved/{rel}"),
        &format!("new/{rel}"),
    );
    let mut changes = match (class, approved) {
        (ChangeClass::Unchanged, _) => Vec::new(),
        (_, Some(a)) if matches!(rel, "policy.toml" | "profile.toml") => parts(rel, a, new),
        _ => Vec::new(),
    };
    if changes.is_empty() && class != ChangeClass::Unchanged {
        changes.push(Change {
            what: diff::summary(rel, approved, Some(new)),
            waits,
            loosens: waits,
        });
    }
    let none_loosens = !changes.iter().any(|c| c.loosens);
    for c in &mut changes {
        c.waits = waits;
        c.loosens = waits && (c.loosens || none_loosens);
    }
    Preview {
        class: class_word(class),
        waits,
        changes,
        diff,
        diff_truncated,
    }
}

/// The candidates of [`preview`]: the approved table with one part of the new one put in.
fn parts(rel: &str, approved: &str, new: &str) -> Vec<Change> {
    let (Ok(a), Ok(l)) = (approved.parse::<toml::Table>(), new.parse::<toml::Table>()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let keys: BTreeSet<&String> = a.keys().chain(l.keys()).collect();
    let mut one = |cand: toml::Table, label: String| {
        let Ok(text) = toml::to_string(&cand) else {
            return;
        };
        let parses = match rel {
            "policy.toml" => crate::files::parse_policy(&text).is_ok(),
            _ => crate::files::parse_profile(&text).is_ok(),
        };
        if !parses {
            // This part does not stand alone (it needs another part): say what it touches,
            // and let the file's class mark it.
            out.push(Change {
                what: vec![format!("changes {label}")],
                waits: true,
                loosens: true,
            });
            return;
        }
        let what = diff::summary(rel, Some(approved), Some(&text));
        let loosens = ack::classify(rel, Some(approved), &text) == ChangeClass::Guarded;
        out.push(Change {
            what,
            waits: loosens,
            loosens,
        });
    };
    for k in keys {
        let (x, y) = (a.get(k), l.get(k));
        if x == y {
            continue;
        }
        let sub_tables = |v: Option<&toml::Value>| match v {
            None => Some(toml::Table::new()),
            Some(toml::Value::Table(t)) => Some(t.clone()),
            _ => None,
        };
        if k == "levels" {
            if let (Some(xa), Some(ya)) = (sub_tables(x), sub_tables(y)) {
                let kinds: BTreeSet<&String> = xa.keys().chain(ya.keys()).collect();
                for kind in kinds {
                    if xa.get(kind) == ya.get(kind) {
                        continue;
                    }
                    let mut t = xa.clone();
                    match ya.get(kind) {
                        Some(v) => t.insert(kind.clone(), v.clone()),
                        None => t.remove(kind),
                    };
                    let mut cand = a.clone();
                    cand.insert(k.clone(), toml::Value::Table(t));
                    one(cand, format!("levels.\"{kind}\""));
                }
                continue;
            }
        }
        if k == "lane" {
            if let (Some(xl), Some(yl)) = (lanes(x), lanes(y)) {
                let names: BTreeSet<&String> = xl.iter().chain(yl.iter()).map(|(n, _)| n).collect();
                for name in names {
                    let xv = xl.iter().find(|(n, _)| n == name).map(|(_, v)| v);
                    let yv = yl.iter().find(|(n, _)| n == name).map(|(_, v)| v);
                    if xv == yv {
                        continue;
                    }
                    let mut list: Vec<toml::Value> = xl.iter().map(|(_, v)| v.clone()).collect();
                    let at = xl.iter().position(|(n, _)| n == name);
                    match (at, yv) {
                        (Some(i), Some(v)) => list[i] = v.clone(),
                        (Some(i), None) => {
                            list.remove(i);
                        }
                        (None, Some(v)) => list.push(v.clone()),
                        (None, None) => {}
                    }
                    let mut cand = a.clone();
                    if list.is_empty() {
                        cand.remove(k);
                    } else {
                        cand.insert(k.clone(), toml::Value::Array(list));
                    }
                    one(cand, format!("lane {name}"));
                }
                continue;
            }
        }
        let mut cand = a.clone();
        match y {
            Some(v) => cand.insert(k.clone(), v.clone()),
            None => cand.remove(k),
        };
        one(cand, format!("[{k}]"));
    }
    out
}

/// The `[[lane]]` tables by name; None when they are not tables with unique names.
fn lanes(v: Option<&toml::Value>) -> Option<Vec<(String, toml::Value)>> {
    let Some(v) = v else {
        return Some(Vec::new());
    };
    let list = v.as_array()?;
    let mut out: Vec<(String, toml::Value)> = Vec::new();
    for x in list {
        let name = x.as_table()?.get("name")?.as_str()?.to_string();
        if out.iter().any(|(n, _)| *n == name) {
            return None;
        }
        out.push((name, x.clone()));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(parts: &[&str]) -> Vec<Seg> {
        parts.iter().map(|s| Seg::Key(s.to_string())).collect()
    }

    const POLICY: &str = r#"schema = 0

[levels]                     # one line per kind
"nudge.continue" = "suggest" # keep an eye on it
"pr.merge" = "click"

# The docs lane.
[[lane]]
name = "docs"
dim = { "nudge.continue" = "click" }
max_hours = 8

[[lane]]
name = "app"
max_hours = 4
"#;

    #[test]
    fn a_set_keeps_comments_and_the_values_own_comment() {
        let out = set(
            POLICY,
            &p(&["levels", "nudge.continue"]),
            Some(&json!("click")),
        )
        .unwrap();
        assert!(
            out.contains("\"nudge.continue\" = \"click\" # keep an eye on it"),
            "{out}"
        );
        assert!(
            out.contains("[levels]                     # one line per kind"),
            "{out}"
        );
        assert!(out.contains("# The docs lane."), "{out}");
        assert_eq!(
            out.replacen(
                "\"nudge.continue\" = \"click\" #",
                "\"nudge.continue\" = \"suggest\" #",
                1
            ),
            POLICY
        );
    }

    #[test]
    fn a_lane_is_named_and_a_missing_table_is_made_inline() {
        let out = set(
            POLICY,
            &p(&["lane", "app", "dark", "pr.merge"]),
            Some(&json!("auto")),
        )
        .unwrap();
        assert!(out.contains("dark = { \"pr.merge\" = \"auto\" }"), "{out}");
        let t: toml::Table = out.parse().unwrap();
        let lanes = t["lane"].as_array().unwrap();
        assert_eq!(lanes[1]["dark"]["pr.merge"].as_str(), Some("auto"));
        assert!(lanes[0].get("dark").is_none());
        let out = set(&out, &p(&["lane", "docs", "dim", "nudge.continue"]), None).unwrap();
        assert!(out.contains("dim = {}"), "{out}");
        let out = set(
            &out,
            &[
                Seg::Key("lane".into()),
                Seg::Index(0),
                Seg::Key("max_hours".into()),
            ],
            Some(&json!(2)),
        )
        .unwrap();
        assert!(out.contains("max_hours = 2"), "{out}");
        assert!(set(&out, &p(&["lane", "nope", "max_hours"]), Some(&json!(1))).is_err());
    }

    #[test]
    fn a_top_table_is_turned_on_and_off_and_removing_nothing_is_no_change() {
        let out = set(POLICY, &p(&["reviews"]), Some(&json!({}))).unwrap();
        assert!(out.trim_end().ends_with("[reviews]"), "{out}");
        let out = set(
            &out,
            &p(&["merge", "queue"]),
            Some(&json!(["example-org/app"])),
        )
        .unwrap();
        assert!(
            out.contains("[merge]\nqueue = [\"example-org/app\"]"),
            "{out}"
        );
        let back = set(&out, &p(&["reviews"]), None).unwrap();
        assert!(!back.contains("[reviews]"), "{back}");
        assert_eq!(set(POLICY, &p(&["cleanup", "x"]), None).unwrap(), POLICY);
        assert!(set(POLICY, &p(&["lane"]), Some(&json!(1))).is_ok());
        assert!(set("a = [", &p(&["x"]), None).is_err());
    }

    #[test]
    fn a_whole_lane_is_added_replaced_and_removed_by_its_name() {
        let lane = json!({"match": {"repo": "example-org/docs"}, "dark": {"nudge.ci": "auto"}, "max_hours": 6});
        let out = set(POLICY, &p(&["lane", "web"]), Some(&lane)).unwrap();
        assert!(out.contains("# The docs lane."), "{out}");
        let t: toml::Table = out.parse().unwrap();
        let lanes = t["lane"].as_array().unwrap();
        assert_eq!(lanes.len(), 3, "{out}");
        assert_eq!(lanes[2]["name"].as_str(), Some("web"));
        assert_eq!(lanes[2]["match"]["repo"].as_str(), Some("example-org/docs"));
        assert_eq!(lanes[2]["max_hours"].as_integer(), Some(6));
        assert!(out.contains("[[lane]]\nname = \"web\""), "{out}");
        // Replaced in place: the comment above the docs lane stays, and its place.
        let out = set(&out, &p(&["lane", "docs"]), Some(&json!({"max_hours": 2}))).unwrap();
        assert!(
            out.contains("# The docs lane.\n[[lane]]\nname = \"docs\"\nmax_hours = 2"),
            "{out}"
        );
        let t: toml::Table = out.parse().unwrap();
        assert_eq!(
            t["lane"].as_array().unwrap()[0]["name"].as_str(),
            Some("docs")
        );
        assert!(t["lane"].as_array().unwrap()[0].get("dim").is_none());
        let out = set(&out, &p(&["lane", "app"]), None).unwrap();
        let t: toml::Table = out.parse().unwrap();
        let names: Vec<&str> = t["lane"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["docs", "web"]);
        assert_eq!(set(&out, &p(&["lane", "nope"]), None).unwrap(), out);
        assert!(set(&out, &p(&["lane", "x"]), Some(&json!(3))).is_err());
        // A file with no lane yet gets its first [[lane]].
        let out = set(
            "schema = 0\n",
            &p(&["lane", "docs"]),
            Some(&json!({"max_hours": 8})),
        )
        .unwrap();
        assert_eq!(
            out,
            "schema = 0\n\n[[lane]]\nname = \"docs\"\nmax_hours = 8\n"
        );
        assert!(crate::files::parse_policy(&out).is_ok(), "{out}");
    }

    #[test]
    fn paths_come_from_json() {
        assert_eq!(
            path_of(&json!(["lane", 1, "dark"])).unwrap(),
            vec![
                Seg::Key("lane".into()),
                Seg::Index(1),
                Seg::Key("dark".into())
            ]
        );
        assert!(path_of(&json!([])).is_err());
        assert!(path_of(&json!("levels")).is_err());
        assert!(path_of(&json!([""])).is_err());
    }

    #[test]
    fn a_syntax_error_has_its_line_and_column() {
        let e = syntax_error("schema = 0\n[levels]\n\"pr.merge\" = \n").unwrap();
        assert_eq!(e.line, 3, "{e:?}");
        assert!(e.column > 1, "{e:?}");
        assert!(syntax_error(POLICY).is_none());
    }

    #[test]
    fn the_preview_marks_each_change() {
        let tighter = POLICY.replace("\"pr.merge\" = \"click\"", "\"pr.merge\" = \"suggest\"");
        let p1 = preview("policy.toml", Some(POLICY), &tighter);
        assert_eq!(p1.class, "tighten");
        assert!(!p1.waits && p1.changes.iter().all(|c| !c.waits), "{p1:?}");
        assert!(p1.diff.contains("-\"pr.merge\" = \"click\""), "{}", p1.diff);
        let both = tighter.replace(
            "\"nudge.continue\" = \"suggest\"",
            "\"nudge.continue\" = \"auto\"",
        );
        let p2 = preview("policy.toml", Some(POLICY), &both);
        assert_eq!(p2.class, "guarded");
        assert_eq!(p2.changes.len(), 2, "{p2:?}");
        // The file waits, so the tightening in it waits too: herd installs the file whole.
        // Only the first change loosens.
        let waits: Vec<bool> = p2.changes.iter().map(|c| c.waits).collect();
        assert_eq!(waits, vec![true, true], "{p2:?}");
        let loosens: Vec<bool> = p2.changes.iter().map(|c| c.loosens).collect();
        assert_eq!(loosens, vec![true, false], "{p2:?}");
        assert!(
            p2.changes[0].what.join(" ").contains("nudge.continue"),
            "{p2:?}"
        );
        assert!(!p1.changes.iter().any(|c| c.loosens), "{p1:?}");
        let comment = POLICY.replace("# The docs lane.", "# The docs lane, for the docs.");
        let p3 = preview("policy.toml", Some(POLICY), &comment);
        assert!(!p3.waits && p3.changes.len() == 1, "{p3:?}");
        let p4 = preview("rules.toml", None, "schema = 0\n");
        assert!(p4.waits, "{p4:?}");
        assert!(preview("policy.toml", Some(POLICY), POLICY)
            .changes
            .is_empty());
    }

    #[test]
    fn a_change_is_made_on_the_approved_copy_only_where_the_waiting_change_does_not_reach() {
        // A change waits in the live file: [merge] direct and lane docs' match.
        let live = format!(
            "{}\n[merge]\ndirect = [\"example-org/app\"]\n",
            POLICY.replace(
                "name = \"docs\"\n",
                "name = \"docs\"\nmatch = { repo = \"example-org/docs\" }\n"
            )
        );
        let one = |path: &[&str], v: Option<serde_json::Value>| -> Option<String> {
            let path = p(path);
            on_approved(&live, Some(POLICY), &[(&path, v.as_ref())])
        };
        // A key the waiting change doesn't touch: made on the approved copy, which keeps its
        // comments and gets nothing of the waiting change.
        let a = one(&["levels", "pr.merge"], Some(json!("suggest"))).unwrap();
        assert_eq!(
            a,
            POLICY.replace("\"pr.merge\" = \"click\"", "\"pr.merge\" = \"suggest\"")
        );
        // Another key of a lane the waiting change touched is still the owner's own.
        let a = one(&["lane", "docs", "max_hours"], Some(json!(2))).unwrap();
        assert!(a.contains("max_hours = 2") && !a.contains("match"), "{a}");
        // A key both copies lack: made on both.
        let a = one(&["reviews"], Some(json!({}))).unwrap();
        assert!(a.contains("[reviews]") && !a.contains("[merge]"), "{a}");
        // What the waiting change touches can't be told apart from it.
        assert_eq!(one(&["merge", "direct"], None), None);
        assert_eq!(one(&["merge"], Some(json!({"queue": []}))), None);
        assert_eq!(
            one(&["lane", "docs"], Some(json!({"max_hours": 1}))),
            None,
            "the whole lane differs"
        );
        // A table by its position can be another table in the other copy.
        let at = [
            Seg::Key("lane".into()),
            Seg::Index(0),
            Seg::Key("max_hours".into()),
        ];
        assert_eq!(
            on_approved(&live, Some(POLICY), &[(&at, Some(&json!(2)))]),
            None
        );
        // No approved copy: nothing to make it on.
        let path = p(&["reviews"]);
        assert_eq!(on_approved(&live, None, &[(&path, None)]), None);
        // value_at finds a lane by its name.
        let doc = doc_json(&live).unwrap();
        assert_eq!(
            value_at(&doc, &p(&["lane", "app", "max_hours"])),
            Some(&json!(4))
        );
        assert_eq!(value_at(&doc, &p(&["lane", "nope", "max_hours"])), None);
    }

    #[test]
    fn only_the_three_files_and_harness_manifests_are_editable() {
        for ok in [
            "profile.toml",
            "policy.toml",
            "rules.toml",
            "harness/claude.toml",
        ] {
            assert!(editable(ok), "{ok}");
        }
        for no in [
            "templates/nudges/ci.txt",
            "../policy.toml",
            "harness/../x.toml",
            "harness/a/b.toml",
            "x.toml",
            "harness/.x.toml",
        ] {
            assert!(!editable(no), "{no}");
        }
    }
}
