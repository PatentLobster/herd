//! `artifacts new CATEGORY SLUG --title T [--description D] [--force]`.

use crate::caller::{self, Flags};
use crate::error::Result;
use crate::output::{py_json, Outcome};
use crate::store::{NewRequest, Store};
use serde_json::json;

pub fn run(store: &Store, req: &NewRequest, flags: &Flags) -> Result<Outcome> {
    let mut warnings = Vec::new();
    let who = caller::detect(store.config(), flags, &mut warnings);
    let made = store.create(req, &who)?;
    if made.created {
        super::note_no_session(&who, &mut warnings);
    }
    let dir = store.dir_path(&made.key);
    // v1's three keys, in v1's order, and the version; the envelope adds two.
    let plain =
        json!({"dir": dir, "index": dir.join("index.html"), "url": store.url(&made.key), "version": made.version});
    let mut result = plain.clone();
    result["path"] = json!(made.key.path());
    result["created"] = json!(made.created);
    Ok(Outcome { plain: py_json(&plain), result, warnings })
}
