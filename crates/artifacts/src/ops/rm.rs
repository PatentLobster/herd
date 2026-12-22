//! `artifacts rm DIR [--reason TEXT]`: move the folder into the trash
//! inside the store. Nothing is deleted.

use crate::caller::{self, Flags};
use crate::error::Result;
use crate::output::Outcome;
use crate::store::Store;
use serde_json::json;

pub fn run(store: &Store, dir: &str, reason: Option<&str>, flags: &Flags) -> Result<Outcome> {
    let key = store.resolve(dir)?;
    let mut warnings = Vec::new();
    let who = caller::detect(store.config(), flags, &mut warnings);
    let (key, trash) = store.trash(&key, reason, &who)?;
    let committed = super::commit(store, &key, "rm", &who, &mut warnings);
    Ok(Outcome {
        plain: format!("{} moved to {trash}", key.path()),
        result: json!({"path": key.path(), "trash": trash, "committed": committed}),
        warnings,
    })
}
