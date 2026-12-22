//! `artifacts url DIR`: print the page address. It does not look whether a server runs.

use crate::error::Result;
use crate::output::Outcome;
use crate::store::Store;
use serde_json::json;

pub fn run(store: &Store, dir: &str) -> Result<Outcome> {
    let key = store.resolve(dir)?;
    store.get(&key)?;
    let url = store.url(&key);
    Ok(Outcome { plain: url.clone(), result: json!({"url": url, "path": key.path()}), warnings: Vec::new() })
}
