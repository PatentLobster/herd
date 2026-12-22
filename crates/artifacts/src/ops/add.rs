//! `artifacts add CATEGORY SLUG SRC… --title T [--description D]`: publish
//! files that already exist somewhere else with one command.

use crate::caller::{self, Flags};
use crate::error::Result;
use crate::output::{py_json, Outcome};
use crate::store::{NewRequest, Store};
use serde_json::json;
use std::path::PathBuf;

pub fn run(store: &Store, req: &NewRequest, sources: &[PathBuf], flags: &Flags) -> Result<Outcome> {
    let mut warnings = Vec::new();
    let who = caller::detect(store.config(), flags, &mut warnings);
    let added = store.add(req, sources, &who, &mut warnings)?;
    super::note_no_session(&who, &mut warnings);
    let committed = super::commit(store, &added.key, "update", &who, &mut warnings);
    let plain = json!({"dir": store.dir_path(&added.key), "url": store.url(&added.key), "updated": added.updated,
                       "committed": committed, "copied": added.copied, "version": added.version});
    let mut result = plain.clone();
    result["path"] = json!(added.key.path());
    result["bytes"] = json!(added.bytes);
    result["created"] = json!(added.created);
    Ok(Outcome { plain: py_json(&plain), result, warnings })
}
