//! `session.adopt` (wire.md section 8): an agent herd did not start becomes herd's in place.
//!
//! The owner on the web adopts at once; a `local` caller's adoption (the owner's shell, or the
//! agent itself through `herd register`) waits for the owner's approval. A session, a rule,
//! the supervisor and herdd are refused. The row keeps its pane and terminal and gets a role:
//! no launch flags, no hooks, an unknown permission mode. An agent herdr lists without a name
//! gets the name a start gives the role, through herdr's `agent.rename`, before anything is
//! stored. herd renders the role's contract as a start would, and types the profile's
//! `nudges/adopted.txt` line (or the same line built in) once the pane rests, as a
//! `pane.reply` of the owner's. A later `session.restart` gives it herd's argv.

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use herd_profile::harness;
use herd_profile::template::{self, ContractCtx};
use herd_protocol::kinds::SessionAdopt;
use herd_protocol::types::CmdSubmitParams;
use herd_protocol::{ActorKind, CommandKind, CommandStatus, ErrorBody, ErrorCode, Role};
use herd_store::model::{
    Adoption, Command, Decided, NewCommand, Origin, Redecision, Session, Subject,
};
use herd_store::Tx;
use serde_json::{json, Map, Value};

use crate::state::Shared;
use crate::submit::{file_note, loosened_notice, result, ACT_TTL_MS};
use crate::wire::{store_error, Caller};

/// The line herd types into the pane once it adopted the agent.
pub(crate) const LINE: &str = "nudges/adopted.txt";

/// The line herd types when the profile has no `nudges/adopted.txt`: the example profile's.
const BUILT_IN_LINE: &str = include_str!("../../../profiles/example/templates/nudges/adopted.txt");

/// How long herd waits for its observer to list the name herdr gave the agent.
const RENAME_WAIT: Duration = Duration::from_secs(5);

/// Who may adopt: the owner on the web, or a `local` caller (whose adoption waits for the
/// owner). An agent herd runs, a rule, the supervisor and herdd may not.
pub(crate) fn may_adopt(caller: &Caller) -> Result<(), ErrorBody> {
    if caller.owner_web() || caller.actor == ActorKind::Local {
        return Ok(());
    }
    Err(ErrorBody::new(
        ErrorCode::Refused,
        "only the owner adopts an agent: in the web app, or with herd from the agent's pane or a \
         shell",
    )
    .detail("reason", "not_allowed"))
}

/// The params with `session` in place of `pane`: the row bound to that pane now, which must
/// be an agent herd did not start.
async fn by_pane(shared: &Shared, params: &mut Map<String, Value>) -> Result<(), ErrorBody> {
    let Some(pane) = params
        .get("pane")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return Ok(());
    };
    let p2 = pane.clone();
    let row = shared
        .store
        .read(move |v| v.live_session_by_pane(&p2))
        .await
        .map_err(store_error)?;
    let Some(row) = row else {
        return Err(ErrorBody::new(
            ErrorCode::NotFound,
            format!("herd sees no live agent in pane {pane}"),
        )
        .detail("pane", pane));
    };
    if row.role.is_some() {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            format!(
                "session {} in pane {pane} is herd's already: there is nothing to adopt",
                row.id
            ),
        )
        .detail("reason", "state"));
    }
    params.remove("pane");
    params.insert("session".into(), json!(row.id));
    Ok(())
}

/// An adoption checked against the store, herdr and the profile now: what the row gets, and
/// the name herdr has to give the agent first when it lists it without one.
#[derive(Clone)]
struct Checked {
    sid: String,
    adoption: Adoption,
    pane: String,
    terminal: String,
    rename: Option<String>,
}

fn precondition(reason: &str, message: String) -> ErrorBody {
    ErrorBody::new(ErrorCode::Precondition, message).detail("reason", reason.to_string())
}

/// Every check of `session.adopt` but the caller's, in wire.md's order: the row, the role
/// its harness can fill, the plan, the item and its lane, or the desk, the agent herdr lists
/// in the pane now, and the contract herd will write. An agent herdr lists without a name is
/// given the name a start gives the role.
async fn check(shared: &Shared, a: &SessionAdopt) -> Result<Checked, ErrorBody> {
    let sid = a.session.clone().unwrap_or_default();
    let profile = shared.profile();
    let Some(pt) = profile.profile.clone() else {
        return Err(precondition(
            "profile",
            "no approved profile.toml: herd renders no contract".into(),
        ));
    };
    let mut adoption = Adoption {
        role: a.role,
        plan: a.plan.clone(),
        item: a.item.clone(),
        name: None,
        harness_session_id: None,
        harness_session_path: None,
    };
    let (s2, a2, p2, now) = (sid.clone(), adoption.clone(), profile.clone(), shared.now());
    let row: Session = shared
        .store
        .read(move |v| {
            let Some(row) = v.session(&s2)? else {
                return Ok(Err(ErrorBody::new(
                    ErrorCode::NotFound,
                    format!("no session {s2}"),
                )
                .detail("session", s2.clone())));
            };
            if row.role.is_none() {
                if let Some(m) = p2.manifests.get(&row.harness) {
                    if !m.roles.contains(&a2.role) {
                        return Ok(Err(ErrorBody::new(
                            ErrorCode::Refused,
                            format!(
                                "a {} session can't be a {}: its harness manifest does not list \
                                 the role",
                                row.harness, a2.role
                            ),
                        )
                        .detail("reason", "not_allowed")));
                    }
                }
            }
            let (row, _) = match v.adoption_check(&s2, &a2) {
                Ok(x) => x,
                Err(e) => return Ok(Err(store_error(e))),
            };
            if let Some(item) = a2.item.as_deref().and_then(|i| v.item(i).transpose()) {
                let item = item?;
                if let Some((lane, light)) = crate::lanes::Lanes::read(&p2, v, now)?.switched(&item)
                {
                    return Ok(Err(precondition(
                        "sandbox",
                        format!(
                            "item {} is in lane {lane}, which is {light}: its worker runs in \
                             herd's sandbox, and an agent herd did not start has none",
                            item.id
                        ),
                    )
                    .next(format!("herd spawn {}", item.id))));
                }
            }
            Ok::<_, herd_store::Error>(Ok(row))
        })
        .await
        .map_err(store_error)??;
    let Some(manifest) = profile.manifests.get(&row.harness).cloned() else {
        return Err(ErrorBody::new(
            ErrorCode::Refused,
            format!(
                "herd has no harness manifest {}: it can't run the agent",
                row.harness
            ),
        )
        .detail("reason", "not_allowed"));
    };
    let pane = row.pane_id.clone().unwrap_or_default();
    let terminal = row.terminal_id.clone().unwrap_or_default();
    let observer = shared.observer();
    let agent = observer
        .and_then(|o| o.pane_agent(&pane, &terminal))
        .ok_or_else(|| {
            precondition(
                "state",
                format!("herdr lists no agent in pane {pane} now: adopt it once herdr does"),
            )
        })?;
    if agent.harness != row.harness {
        return Err(precondition(
            "state",
            format!(
                "the agent in pane {pane} is {} now, not the {} herd saw: adopt it once herd \
                 sees it again",
                agent.harness, row.harness
            ),
        ));
    }
    // herd finds the agents it types into by their herdr name.
    let (name, rename) = match agent.name.clone() {
        Some(n) => (n, None),
        None => {
            let taken = observer.map(|o| o.agent_names()).unwrap_or_default();
            let n = role_name(a, &taken);
            (n.clone(), Some(n))
        }
    };
    let (s3, h3, n3, r3) = (sid.clone(), row.harness.clone(), name.clone(), a.role);
    let (plan, item) = (a.plan.clone(), a.item.clone());
    let ctx = shared
        .store
        .read(move |v| {
            let plan = plan.or_else(|| v.item(item.as_deref()?).ok().flatten().map(|i| i.plan_id));
            crate::dispatch::contract_ctx(
                v,
                ContractCtx::new(&s3, &h3, r3, &n3),
                plan.as_deref(),
                item.as_deref(),
            )
        })
        .await
        .map_err(store_error)??;
    template::render_contract(&profile.templates, &manifest, &pt, &ctx).map_err(|e| {
        precondition(
            "render",
            format!("the {} contract does not render: {e}", a.role),
        )
    })?;
    adoption.name = Some(name);
    adoption.harness_session_id = agent.session_id;
    adoption.harness_session_path = agent.session_path;
    Ok(Checked {
        sid,
        adoption,
        pane,
        terminal,
        rename,
    })
}

/// The name a start gives the role (harness.md section 2, "Agent names"), past the names
/// herdr's agents hold now.
fn role_name(a: &SessionAdopt, taken: &BTreeSet<String>) -> String {
    let (plan, key) = match a.item.as_deref().and_then(|i| i.split_once('/')) {
        Some((plan, key)) => (Some(plan), Some(key)),
        None => (a.plan.as_deref(), None),
    };
    harness::agent_name(a.role, plan, key, None, &|n| taken.contains(n))
}

/// Before the adoption is stored: herdr renames the agent it lists without a name to the name
/// herd picked, and herd waits until its observer lists it so. The observer never compares
/// the adopted row with a list from before the rename, which would end it `replaced`.
async fn rename(shared: &Shared, c: &Checked) -> Result<(), ErrorBody> {
    let Some(name) = &c.rename else {
        return Ok(());
    };
    let failed = |why: &str| {
        precondition(
            "rename",
            format!(
                "herdr lists the agent in pane {} without a name, and did not rename it {name}: \
                 {why}",
                c.pane
            ),
        )
    };
    let Some(obs) = shared.observer() else {
        return Err(failed("herdr is not connected"));
    };
    obs.rename_agent(&c.pane, Some(name))
        .await
        .map_err(|e| failed(&e))?;
    obs.resync();
    let deadline = Instant::now() + RENAME_WAIT;
    loop {
        let listed = obs.pane_agent(&c.pane, &c.terminal).and_then(|a| a.name);
        if listed.as_deref() == Some(name.as_str()) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            unname(shared, c).await;
            return Err(failed("herdr does not list the agent by the new name"));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// After a rename whose adoption was not stored: the agent goes back to no name, as herdr
/// listed it. herd does not wait for it.
async fn unname(shared: &Shared, c: &Checked) {
    if c.rename.is_some() {
        if let Some(obs) = shared.observer() {
            let _ = obs.rename_agent(&c.pane, None).await;
        }
    }
}

/// The profile's line for an adopted agent, without its newline, or the built-in one when the
/// profile has none.
fn line(shared: &Shared) -> String {
    line_of(shared.profile().templates.get(LINE))
}

fn line_of(profile: Option<&str>) -> String {
    profile
        .filter(|t| !t.trim().is_empty())
        .unwrap_or(BUILT_IN_LINE)
        .trim_end_matches('\n')
        .to_string()
}

/// The subject of an adoption: the session, and its plan and item.
fn subject(a: &SessionAdopt, plan: Option<String>) -> Subject {
    Subject {
        plan,
        item: a.item.clone(),
        session: a.session.clone(),
    }
}

/// `session.adopt` as a dry run: the caller, the target and every check, nothing stored.
/// The status the adoption would get.
pub(crate) async fn dry_run(
    shared: &Shared,
    caller: &Caller,
    params: &mut Map<String, Value>,
) -> Result<CommandStatus, ErrorBody> {
    may_adopt(caller)?;
    by_pane(shared, params).await?;
    check(shared, &SessionAdopt::from_map(params.clone())?).await?;
    Ok(match caller.owner_web() {
        true => CommandStatus::Done,
        false => CommandStatus::Suggested,
    })
}

/// `cmd.submit` of `session.adopt`. The owner's runs now; a `local` caller's is stored
/// `suggested` for the owner, with the checks passed now and made again at approval.
pub(crate) async fn submit(
    shared: &Arc<Shared>,
    caller: &Caller,
    p: &CmdSubmitParams,
    expires_at: Option<i64>,
) -> Result<Command, ErrorBody> {
    may_adopt(caller)?;
    let id = p.id.clone();
    let i2 = id.clone();
    if let Some(c) = shared
        .store
        .read(move |v| v.command(&i2))
        .await
        .map_err(store_error)?
    {
        if c.kind == CommandKind::SessionAdopt.as_str() {
            return Ok(c);
        }
        return Err(store_error(herd_store::Error::IdConflict { id }));
    }
    let mut params = p.params.clone();
    by_pane(shared, &mut params).await?;
    let a = SessionAdopt::from_map(params.clone())?;
    let checked = check(shared, &a).await?;
    let plan = a.plan.clone().or_else(|| {
        a.item
            .as_deref()
            .and_then(herd_profile::rights::plan_of_item)
            .map(str::to_string)
    });
    let new = NewCommand::new(id.clone(), CommandKind::SessionAdopt, Decided::Done)
        .params(Value::Object(params))
        .subject(subject(&a, plan));
    if !caller.owner_web() {
        let ttl = expires_at.unwrap_or(shared.now() + ACT_TTL_MS);
        let mut new = new;
        new.decided = Decided::Suggested;
        let new = new
            .expires_at(ttl)
            .reason("the owner confirms in the web app");
        return shared
            .store
            .write(caller.origin(), move |tx| {
                Ok::<_, herd_store::Error>(tx.submit_command(new)?.command().clone())
            })
            .await
            .map_err(store_error);
    }
    rename(shared, &checked).await?;
    let reply = shared.new_command_id();
    let r2 = reply.clone();
    let c2 = checked.clone();
    // `fresh`: this submit stored the adoption. A repeat of its id gets the stored command.
    let stored = shared
        .store
        .write(caller.origin(), move |tx| {
            let s = tx.submit_command(new)?;
            if !s.is_new() {
                return Ok((s.command().clone(), false));
            }
            Ok((apply(tx, &id, c2, &r2, "owner")?, true))
        })
        .await
        .map_err(store_error);
    let (cmd, fresh) = match stored {
        Ok(x) => x,
        Err(e) => {
            unname(shared, &checked).await;
            return Err(e);
        }
    };
    Ok(match fresh {
        true => deliver(shared, cmd, reply).await,
        false => cmd,
    })
}

/// `cmd.approve` of a suggested `session.adopt`: the checks again, as things are now, then
/// the adoption.
pub(crate) async fn approve(shared: &Arc<Shared>, cmd: Command) -> Result<Value, ErrorBody> {
    let params = match cmd.params.to_value() {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let a = SessionAdopt::from_map(params)?;
    let checked = check(shared, &a).await?;
    rename(shared, &checked).await?;
    let (id, filer) = (cmd.id.clone(), cmd.actor_kind.clone());
    let reply = shared.new_command_id();
    let r2 = reply.clone();
    let c2 = checked.clone();
    let after = shared
        .store
        .write(Origin::owner(), move |tx| {
            tx.approve_command(&id, Redecision::keep())?;
            apply(tx, &id, c2, &r2, &filer)
        })
        .await
        .map_err(store_error);
    let after = match after {
        Ok(c) => c,
        Err(e) => {
            unname(shared, &checked).await;
            return Err(e);
        }
    };
    Ok(result(&deliver(shared, after, reply).await, false))
}

/// The adoption in the command's transaction: the row, the result, and the notice of a
/// loosening the owner did not file (I4).
fn apply(
    tx: &mut Tx<'_>,
    id: &str,
    c: Checked,
    reply: &str,
    filer: &str,
) -> herd_store::Result<Command> {
    let role = c.adoption.role;
    let s = tx.adopt_session(&c.sid, c.adoption)?;
    tx.set_command_result(
        id,
        &json!({
            "session": s.id,
            "role": role.as_str(),
            "name": s.name,
            "plan": s.plan_id,
            "item": s.item_id,
            "reply": reply,
        }),
    )?;
    let name = s.name.as_deref().unwrap_or(&s.id);
    loosened_notice(
        tx,
        filer,
        CommandKind::SessionAdopt,
        &format!(
            "herd adopted {name} ({}) as a {role}: herd acts on it now",
            s.id
        ),
    )?;
    tx.command(id)?.ok_or_else(|| herd_store::Error::NotFound {
        what: "command",
        key: id.to_string(),
    })
}

/// After the adoption committed: the contract file a start would write, then the line, typed
/// as the owner's `pane.reply` once the pane rests. When the contract can't be written, herd
/// types nothing and the result says why.
async fn deliver(shared: &Arc<Shared>, cmd: Command, reply: String) -> Command {
    let sid = cmd.session_id.clone().unwrap_or_default();
    match contract(shared, &sid).await {
        Ok(()) => file_note(shared, &cmd.id, reply, &sid, line(shared)).await,
        Err(e) => note_error(shared, &cmd.id, "contract_error", e).await,
    }
    let id = cmd.id.clone();
    shared
        .store
        .read(move |v| v.command(&id))
        .await
        .ok()
        .flatten()
        .unwrap_or(cmd)
}

async fn note_error(shared: &Shared, id: &str, key: &'static str, message: String) {
    let id = id.to_string();
    let _ = shared
        .store
        .write(Origin::owner(), move |tx| {
            let mut r = tx
                .command(&id)?
                .and_then(|c| c.result.map(|r| r.to_value()))
                .unwrap_or_else(|| json!({}));
            r[key] = json!(message);
            tx.set_command_result(&id, &r)
        })
        .await;
}

/// Renders the adopted session's contract as a start renders it and writes it where `herd
/// contract` reads it.
async fn contract(shared: &Shared, sid: &str) -> Result<(), String> {
    let profile = shared.profile();
    let pt = profile.profile.clone().ok_or("no approved profile.toml")?;
    let s2 = sid.to_string();
    let row = shared
        .store
        .read(move |v| v.session(&s2))
        .await
        .ok()
        .flatten()
        .ok_or_else(|| format!("no session {sid}"))?;
    let role = row
        .role
        .as_deref()
        .and_then(|r| Role::parse(r).ok())
        .ok_or_else(|| format!("session {sid} has no role"))?;
    let manifest = profile
        .manifests
        .get(&row.harness)
        .cloned()
        .ok_or_else(|| format!("no harness manifest {}", row.harness))?;
    let mut ctx = ContractCtx::new(
        sid,
        &row.harness,
        role,
        row.name.as_deref().unwrap_or_default(),
    );
    ctx.harness_session = row.harness_session_id.clone();
    let (plan, item) = (row.plan_id.clone(), row.item_id.clone());
    let ctx = shared
        .store
        .read(move |v| crate::dispatch::contract_ctx(v, ctx, plan.as_deref(), item.as_deref()))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.message)?;
    let text = template::render_contract(&profile.templates, &manifest, &pt, &ctx)
        .map_err(|e| format!("the {role} contract does not render: {e}"))?;
    write_private(&shared.home.contract_file(sid), &text)
        .map_err(|e| format!("the contract file can't be written: {e}"))
}

/// As a start writes its contract: the folder only the owner reads, the file 0600, through a
/// temporary file.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, path)
}

/// `herd register` from the pane of an agent herd did not start (wire.md section 8): besides
/// the registration, the agent's adoption as the plan's planner, filed as the same caller.
/// Its outcome goes into the registration's result as `adopt`. Only for a `local` caller
/// whose pane holds such an agent, and once per registration.
pub(crate) async fn after_register(
    shared: &Arc<Shared>,
    caller: &Caller,
    plan: &str,
    cmd: Command,
) -> Command {
    if caller.actor != ActorKind::Local || cmd.status != CommandStatus::Done || cmd.result.is_some()
    {
        return cmd;
    }
    let Some(pane) = caller.pane.clone() else {
        return cmd;
    };
    let p2 = pane.clone();
    let row = shared
        .store
        .read(move |v| v.live_session_by_pane(&p2))
        .await
        .ok()
        .flatten();
    let Some(row) = row.filter(|r| r.role.is_none()) else {
        return cmd;
    };
    let p = CmdSubmitParams {
        id: shared.new_command_id(),
        kind: CommandKind::SessionAdopt.as_str().to_string(),
        params: json!({ "session": row.id, "role": "planner", "plan": plan })
            .as_object()
            .cloned()
            .unwrap_or_default(),
        ..CmdSubmitParams::default()
    };
    let adopt = match submit(shared, caller, &p, None).await {
        Ok(c) => json!({ "command": c.id, "status": c.status.as_str() }),
        Err(e) => json!({ "error": {
            "code": e.code.as_str(),
            "message": e.message,
            "reason": e.detail.get("reason"),
        }}),
    };
    let id = cmd.id.clone();
    shared
        .store
        .write(caller.origin(), move |tx| {
            tx.set_command_result(&id, &json!({ "adopt": adopt }))?;
            tx.command(&id)
        })
        .await
        .ok()
        .flatten()
        .unwrap_or(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_the_profiles_line_herd_types_the_built_in_one() {
        let want = "Run `herd contract` and follow it.";
        assert_eq!(line_of(None), want);
        assert_eq!(line_of(Some("  \n")), want);
        assert_eq!(
            line_of(Some("Read your contract.\n")),
            "Read your contract."
        );
    }

    #[test]
    fn an_unnamed_agent_gets_the_name_a_start_gives_its_role() {
        let adopt = |role: Role, plan: Option<&str>, item: Option<&str>| SessionAdopt {
            session: Some("s_x".into()),
            pane: None,
            role,
            plan: plan.map(str::to_string),
            item: item.map(str::to_string),
        };
        let none = BTreeSet::new();
        assert_eq!(
            role_name(&adopt(Role::Planner, Some("demo"), None), &none),
            "demo-plan"
        );
        assert_eq!(
            role_name(&adopt(Role::Worker, None, Some("demo/3b")), &none),
            "demo-3b"
        );
        assert_eq!(role_name(&adopt(Role::Desk, None, None), &none), "desk");
        let taken: BTreeSet<String> = ["desk".to_string(), "desk-2".to_string()].into();
        assert_eq!(role_name(&adopt(Role::Desk, None, None), &taken), "desk-3");
    }

    #[test]
    fn only_the_owner_and_a_local_caller_adopt() {
        assert!(may_adopt(&Caller::owner()).is_ok());
        for c in [Caller::rule("r1"), Caller::supervisor()] {
            let e = may_adopt(&c).unwrap_err();
            assert_eq!(e.code, ErrorCode::Refused);
            assert_eq!(e.detail.get("reason"), Some(&json!("not_allowed")));
        }
    }
}
