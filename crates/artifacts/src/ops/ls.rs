//! `artifacts ls [QUERY] [--category C] [--session ID]`: newest first.

use crate::error::{Result, Warning};
use crate::output::Outcome;
use crate::store::{Artifact, Store};
use serde_json::{json, Value};

/// One row of `ls --json`. `path`, `title` and `updated` are the three
/// fields of wire.md section 12.
pub fn row(store: &Store, a: &Artifact) -> Value {
    json!({
        "path": a.key.path(),
        "category": a.key.category,
        "slug": a.key.slug,
        "title": a.title(),
        "description": a.description(),
        "created": a.created(),
        "updated": a.updated(),
        "harness": a.meta.get("harness").cloned().unwrap_or(Value::Null),
        "has_index": a.has_index,
        "url": store.url(&a.key),
        "dir": store.dir_path(&a.key),
        "links": a.links(),
        "sessions": a.sessions(),
        "version": a.version(),
        "author": a.author().map_or(Value::Null, |e| Value::Object(e.clone())),
    })
}

pub fn run(store: &Store, query: Option<&str>, category: Option<&str>, session: Option<&str>) -> Result<Outcome> {
    let listing = store.list()?;
    let shown: Vec<&Artifact> = listing
        .artifacts
        .iter()
        .filter(|a| query.is_none_or(|q| a.matches(q)))
        .filter(|a| category.is_none_or(|c| a.key.category == c))
        .filter(|a| session.is_none_or(|s| a.made_by(&[s])))
        .collect();
    let plain = shown.iter().map(|a| a.line()).collect::<Vec<_>>().join("\n");
    let rows: Vec<Value> = shown.iter().map(|a| row(store, a)).collect();
    // A meta.json that cannot be read no longer vanishes without a word.
    let warnings = listing
        .skipped
        .iter()
        .map(|s| Warning::new("meta_skipped", format!("{} is not listed: {}", s.path, s.reason)))
        .collect();
    let skipped: Vec<&str> = listing.skipped.iter().map(|s| s.path.as_str()).collect();
    Ok(Outcome { plain, result: json!({"rows": rows, "skipped": skipped}), warnings })
}
