//! `artifacts touch DIR [--title T] [--description D] [--link LABEL=URL] [--claude-url URL]
//! [--if-match V]`: record an update as a new version and who made it, then commit the folder.

use crate::caller::{self, Flags};
use crate::error::{Result, Warning};
use crate::output::{py_json, Outcome};
use crate::store::{Store, Update};
use serde_json::json;

pub fn run(store: &Store, dir: &str, update: &Update, flags: &Flags) -> Result<Outcome> {
    let key = store.resolve(dir)?;
    let mut warnings = Vec::new();
    let who = caller::detect(store.config(), flags, &mut warnings);
    let rec = store.record(&key, update, &who, "touch")?;
    let key = rec.key.clone();
    super::note_no_session(&who, &mut warnings);
    // Files an agent writes straight into the folder pass no gate; say so when it is past one.
    if let Some(why) = store.weight(&key).ok().and_then(|w| store.over_limit(&w)) {
        warnings.push(Warning::new("over_limit", format!("{} holds {why}", key.path())));
    }
    let committed = super::commit(store, &key, "update", &who, &mut warnings);
    // v1's four keys, in v1's order, and the version; the envelope adds `path`.
    let plain = json!({"dir": store.dir_path(&key), "url": store.url(&key), "updated": rec.updated,
                       "committed": committed, "version": rec.version});
    let mut result = plain.clone();
    result["path"] = json!(key.path());
    Ok(Outcome { plain: py_json(&plain), result, warnings })
}
