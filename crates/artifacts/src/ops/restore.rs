//! `artifacts restore CATEGORY/SLUG`: bring the newest trashed folder of that name back.

use crate::caller::{self, Flags};
use crate::error::{Code, Error, Result};
use crate::output::Outcome;
use crate::store::{Key, Store};
use serde_json::json;

pub fn run(store: &Store, path: &str, flags: &Flags) -> Result<Outcome> {
    let key = Key::parse(path.trim_end_matches('/'))
        .ok_or_else(|| Error::new(Code::OutsideRoot, format!("restore takes <category>/<slug>, got {path:?}")))?;
    let mut warnings = Vec::new();
    let who = caller::detect(store.config(), flags, &mut warnings);
    let (key, trash) = store.restore(&key, &who)?;
    let committed = super::commit(store, &key, "restore", &who, &mut warnings);
    Ok(Outcome {
        plain: format!("{} restored from {trash}", key.path()),
        result: json!({"path": key.path(), "trash": trash, "committed": committed}),
        warnings,
    })
}
