//! The spool file format (wire.md section 9): one `cmd.submit` request object plus
//! `spooled_at`, written by the CLI when herdd cannot answer and replayed by herdd.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::envelope::{Ctx, Request, API, REV};
use crate::kinds::ItemMilestone;
use crate::methods;
use crate::types::CmdSubmitParams;
use crate::values::{CommandKind, Milestone};

/// One spool file. Explicit fields, no serde flatten (numbers stay intact under every
/// serde_json feature set).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpoolFile {
    /// The request id.
    pub id: String,
    /// Always `"cmd.submit"`.
    pub method: String,
    /// The command; `expires_at` is never set in a spool file.
    pub params: CmdSubmitParams,
    /// The writer's api (wire.md section 4, rule 5).
    pub api: u32,
    /// The writer's revision (wire.md section 4, rule 5).
    pub rev: u32,
    /// The caller context at the time of writing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ctx: Option<Ctx>,
    /// RFC 3339 time of writing.
    pub spooled_at: String,
}

impl SpoolFile {
    /// A spool file for this command, with this build's `api` and `rev`.
    pub fn new(
        request_id: impl Into<String>,
        params: CmdSubmitParams,
        ctx: Option<Ctx>,
        spooled_at: impl Into<String>,
    ) -> SpoolFile {
        SpoolFile {
            id: request_id.into(),
            method: methods::CMD_SUBMIT.to_string(),
            params,
            api: API,
            rev: REV,
            ctx,
            spooled_at: spooled_at.into(),
        }
    }

    /// The request herdd replays.
    pub fn to_request(&self) -> Request {
        let params = match serde_json::to_value(&self.params) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        };
        Request {
            id: self.id.clone(),
            method: self.method.clone(),
            params,
            api: Some(self.api),
            rev: Some(self.rev),
            ctx: self.ctx.clone(),
        }
    }
}

/// Whether a command may be spooled: `item.set`, `item.report`, `session.finish`, and
/// `item.milestone` except `ready` or `force` (a gate needs an answer). Decodes milestone
/// params through [`ItemMilestone`]; params that do not decode are not spoolable.
///
/// An item-scoped record (`item.report`, `item.milestone`) is spoolable only when it names
/// its item: nothing is resolved at replay (wire.md section 9), and by then the pane may
/// belong to another session.
pub fn spoolable(kind: CommandKind, params: &Map<String, Value>) -> bool {
    let names_item = params.get("item").and_then(Value::as_str).is_some();
    match kind {
        CommandKind::ItemSet | CommandKind::SessionFinish => true,
        CommandKind::ItemReport => names_item,
        CommandKind::ItemMilestone => match ItemMilestone::from_map(params.clone()) {
            Ok(m) => m.milestone != Milestone::Ready && !m.force && names_item,
            Err(_) => false,
        },
        _ => false,
    }
}

/// An item-scoped record that would be spoolable if it named its item.
pub fn needs_item_to_spool(kind: CommandKind, params: &Map<String, Value>) -> bool {
    let mut with_item = params.clone();
    with_item.insert("item".into(), Value::String("plan/key".into()));
    !spoolable(kind, params) && spoolable(kind, &with_item)
}

/// `<command id>.json`.
pub fn spool_file_name(command_id: &str) -> String {
    format!("{command_id}.json")
}
