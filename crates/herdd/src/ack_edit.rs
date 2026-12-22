//! Approving an `ack` with the owner's changes (profile.md section 4).
//!
//! `ack.file` hands the owner on the web the live content of one file an `ack` lists, under
//! the file-name rules of `ack.diff`. `ack.approve_edited` takes the owner's edited copies:
//! each must name a listed file, start from the live hash (which must still be the listed
//! one) and pass the checks herd runs when it loads that file, and the acknowledged profile
//! must still load with every copy installed. Then, in one transaction, the
//! ack is approved, every installed file is recorded as the owner's acknowledgement on the web
//! (the edited ones with the owner's hash, so the check of profile.md section 9 accepts them),
//! and the command's result keeps which files were edited, the agent's and the owner's hash
//! and where the agent's version is kept. The copies go in place after the commit: the edited
//! content over the live file and as the acknowledged copy, the unedited files exactly as a
//! plain approve installs them.

use std::sync::Arc;

use herd_profile::ack;
use herd_protocol::kinds::{Ack, AckFile};
use herd_protocol::types::{AckApproveEditedParams, AckEdit, AckFileParams, AckFileResult};
use herd_protocol::{CommandKind, CommandStatus, ErrorBody, ErrorCode, EventKind};
use herd_store::model::{Command, EventDraft, Origin, Redecision};
use serde_json::{json, Value};

use crate::board_api::{listed_files, read_file};
use crate::profile_watch;
use crate::state::Shared;
use crate::submit;
use crate::wire::{store_error, to_value, Caller};

async fn ack_command(shared: &Shared, id: &str) -> Result<Command, ErrorBody> {
    let cid = id.to_string();
    let c = shared
        .store
        .read(move |v| v.command(&cid))
        .await
        .map_err(store_error)?
        .ok_or_else(|| {
            ErrorBody::new(ErrorCode::NotFound, format!("no command {id}")).detail("command", id)
        })?;
    if c.kind != CommandKind::Ack.as_str() {
        return Err(ErrorBody::bad_param(
            "id",
            format!("command {} is a {}, not an ack", c.id, c.kind),
        ));
    }
    Ok(c)
}

/// The live content of `file`, checked as `ack.diff` reads it: a profile file name that stays
/// under `profile/`, present, at most [`ack::EDIT_MAX`] bytes, UTF-8.
fn live_text(shared: &Shared, file: &str) -> Result<(Vec<u8>, String), String> {
    if !ack::is_profile_file(file) {
        return Err(format!("{file} is not a profile file"));
    }
    let bytes = read_file(&shared.home.profile_dir(), file)?
        .ok_or_else(|| format!("{file} was removed from the profile: there is nothing to edit"))?;
    if bytes.len() > ack::EDIT_MAX {
        return Err(format!(
            "{file} is larger than {} KiB: edit it in the profile directory",
            ack::EDIT_MAX / 1024
        ));
    }
    let hash = ack::content_hash(&bytes);
    if std::str::from_utf8(&bytes).is_err() {
        return Err(format!("{file} is not UTF-8 text"));
    }
    Ok((bytes, hash))
}

/// `ack.file {id, file}`: the web app only (the dispatcher refuses other transports).
pub(crate) async fn ack_file(shared: &Arc<Shared>, p: AckFileParams) -> Result<Value, ErrorBody> {
    let c = ack_command(shared, &p.id).await?;
    let listed = listed_files(&c.params.to_value());
    let Some(entry) = listed.iter().find(|f| f.file == p.file).cloned() else {
        return Err(ErrorBody::bad_param(
            "file",
            format!("{} is not listed in ack {}", p.file, c.id),
        )
        .detail("reason", "not_listed"));
    };
    let s = shared.clone();
    let file = p.file.clone();
    let read = tokio::task::spawn_blocking(move || {
        // The hash of a file that leads outside profile/ (or is no profile file) is never read.
        let hash = ack::is_profile_file(&file)
            .then(|| read_file(&s.home.profile_dir(), &file).ok().flatten())
            .flatten()
            .map(|b| ack::content_hash(&b));
        (live_text(&s, &file), hash)
    })
    .await
    .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))?;
    let (text, hash) = read;
    let mut out = AckFileResult {
        id: c.id.clone(),
        file: entry.file.clone(),
        listed_hash: entry.content_hash.clone(),
        live_hash: hash.unwrap_or_else(|| ack::ABSENT.to_string()),
        ..AckFileResult::default()
    };
    match text {
        Ok((bytes, _)) => out.content = Some(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) => out.error = Some(e),
    }
    out.matches = out.live_hash == out.listed_hash;
    Ok(to_value(&out))
}

fn changed(file: &str, message: String) -> ErrorBody {
    ErrorBody::new(ErrorCode::Precondition, message)
        .detail("reason", "changed")
        .detail("file", file)
        .next("open the review again: herd files a new ack for the new version")
}

/// One edit, checked: the agent's bytes and hash (the listed one) and the owner's.
struct Checked {
    file: String,
    agent: Vec<u8>,
    agent_hash: String,
    owner: Vec<u8>,
    owner_hash: String,
}

/// Every refusal of `ack.approve_edited` that needs the files: a changed file first, then
/// the checks of each edited copy. Nothing is written here.
fn check_edits(shared: &Shared, a: &Ack, edits: &[AckEdit]) -> Result<Vec<Checked>, ErrorBody> {
    let mut out = Vec::new();
    for e in edits {
        let listed = a
            .files
            .iter()
            .find(|f| f.file == e.file)
            .map(|f| f.content_hash.clone())
            .unwrap_or_default();
        let (agent, live_hash) = live_text(shared, &e.file).map_err(|why| {
            if why.contains("removed") {
                changed(&e.file, why)
            } else {
                ErrorBody::bad_param("edits", why).detail("file", e.file.clone())
            }
        })?;
        if live_hash != e.base_hash {
            return Err(changed(
                &e.file,
                format!(
                    "{} changed since you opened it: its hash is {live_hash}, not {}",
                    e.file, e.base_hash
                ),
            ));
        }
        if live_hash != listed {
            return Err(changed(
                &e.file,
                format!(
                    "{} changed after this ack was filed: it no longer has the listed hash",
                    e.file
                ),
            ));
        }
        out.push(Checked {
            file: e.file.clone(),
            agent,
            agent_hash: live_hash,
            owner: e.content.as_bytes().to_vec(),
            owner_hash: ack::content_hash(e.content.as_bytes()),
        });
    }
    let mut errors = Vec::new();
    for c in &out {
        errors.extend(ack::check_edit(&c.file, &c.owner));
    }
    if errors.is_empty() {
        errors = load_errors(shared, a, &out)?;
    }
    if let Some(first) = errors.first() {
        let at = first.line.map(|l| format!(" line {l}")).unwrap_or_default();
        let more = match errors.len() {
            1 => String::new(),
            n => format!(" (and {} more)", n - 1),
        };
        let list: Vec<Value> = errors
            .iter()
            .map(|e| {
                json!({"file": e.file, "line": e.line, "key": e.key, "message": e.message,
                       "suggestion": e.suggestion})
            })
            .collect();
        let mut body = ErrorBody::new(
            ErrorCode::BadRequest,
            format!("{}{at}: {}{more}", first.file, first.message),
        )
        .detail("param", "edits")
        .detail("reason", "invalid")
        .detail("file", first.file.clone())
        .detail("errors", Value::Array(list));
        if let Some(l) = first.line {
            body = body.detail("line", l);
        }
        return Err(body);
    }
    Ok(out)
}

/// The errors the acknowledged profile would have on its next load because of the owner's
/// edits (the checks across files, such as a role that allows a harness no manifest has):
/// `state/acked/` with every file this approve installs is loaded in a scratch copy, once
/// with the owner's copies and once with the agent's versions (what a plain approve would
/// install); only the errors the edits bring are returned, with the line of the key they
/// name in the owner's copy.
fn load_errors(
    shared: &Shared,
    a: &Ack,
    out: &[Checked],
) -> Result<Vec<herd_profile::files::ProfileError>, ErrorBody> {
    let internal = |e: std::io::Error| ErrorBody::new(ErrorCode::Internal, e.to_string());
    // The unedited files a plain approve installs (submit::stage): live hash still the
    // listed one and the file valid on its own.
    let mut unedited = Vec::new();
    for f in a
        .files
        .iter()
        .filter(|f| !out.iter().any(|c| c.file == f.file))
    {
        if let Ok(b) = std::fs::read(shared.home.profile_dir().join(&f.file)) {
            if ack::content_hash(&b) == f.content_hash && ack::file_errors(&f.file, &b).is_empty() {
                unedited.push((f.file.clone(), b));
            }
        }
    }
    let mut with: Vec<(String, Vec<u8>)> = out
        .iter()
        .map(|c| (c.file.clone(), c.owner.clone()))
        .collect();
    with.extend(unedited.iter().cloned());
    let mut errors = herd_profile::check_acked_with(&shared.home, &with).map_err(internal)?;
    if errors.is_empty() {
        return Ok(errors);
    }
    let mut plain: Vec<(String, Vec<u8>)> = out
        .iter()
        .filter(|c| ack::file_errors(&c.file, &c.agent).is_empty())
        .map(|c| (c.file.clone(), c.agent.clone()))
        .collect();
    plain.extend(unedited);
    let before = herd_profile::check_acked_with(&shared.home, &plain).map_err(internal)?;
    let same = |x: &herd_profile::files::ProfileError, y: &herd_profile::files::ProfileError| {
        x.file == y.file && x.key == y.key && x.message == y.message
    };
    errors.retain(|e| !before.iter().any(|b| same(e, b)));
    for e in &mut errors {
        if e.line.is_some() {
            continue;
        }
        let owner = out.iter().find(|c| c.file == e.file);
        if let (Some(c), Some(k)) = (owner, e.key.as_deref()) {
            if let Ok(text) = std::str::from_utf8(&c.owner) {
                e.line = herd_profile::files::key_line(text, k);
            }
        }
    }
    Ok(errors)
}

/// `ack.approve_edited {id, edits, confirm}`: the owner on the web only.
pub(crate) async fn approve_edited(
    shared: &Arc<Shared>,
    caller: &Caller,
    p: AckApproveEditedParams,
) -> Result<Value, ErrorBody> {
    if !caller.owner_web() {
        return Err(ErrorBody::new(
            ErrorCode::OwnerRequired,
            "only the owner on the web channel approves profile files with changes",
        ));
    }
    if !p.confirm {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            "approving with changes takes confirm: show the owner which files they edited first",
        )
        .detail("reason", "confirm"));
    }
    if p.edits.is_empty() {
        return Err(ErrorBody::bad_param(
            "edits",
            "give at least one edited file, or use cmd.approve",
        ));
    }
    let c = ack_command(shared, &p.id).await?;
    if c.status != CommandStatus::Suggested {
        return Err(ErrorBody::new(
            ErrorCode::Precondition,
            format!("command {} is {}, not suggested", c.id, c.status),
        )
        .detail("reason", "state"));
    }
    let a = match c.params.to_value() {
        Value::Object(m) => Ack::from_map(m)?,
        _ => return Err(ErrorBody::new(ErrorCode::Internal, "the ack has no params")),
    };
    for (i, e) in p.edits.iter().enumerate() {
        if p.edits[..i].iter().any(|x| x.file == e.file) {
            return Err(ErrorBody::bad_param(
                "edits",
                format!("{} is edited twice: give each file once", e.file),
            )
            .detail("file", e.file.clone()));
        }
        if !a.files.iter().any(|f| f.file == e.file) {
            return Err(ErrorBody::bad_param(
                "edits",
                format!("{} is not listed in ack {}", e.file, c.id),
            )
            .detail("file", e.file.clone())
            .detail("reason", "not_listed"));
        }
    }
    let held = shared.profile_lock.lock().await;
    let s = shared.clone();
    let edits = p.edits.clone();
    let a2 = a.clone();
    let checked = tokio::task::spawn_blocking(move || check_edits(&s, &a2, &edits))
        .await
        .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))??;
    // Past every refusal: keep the agent's versions, then stage. Nothing is in place yet.
    let internal = |e: std::io::Error| ErrorBody::new(ErrorCode::Internal, e.to_string());
    let mut kept = Vec::new();
    let mut acked = Vec::new();
    let mut lives = Vec::new();
    for ch in &checked {
        kept.push(ack::keep_agent_version(&shared.home, &ch.agent).map_err(internal)?);
        acked.push(ack::stage_acked_content(&shared.home, &ch.file, &ch.owner).map_err(internal)?);
        lives.push(
            ack::stage_live(&shared.home, &ch.file, &ch.owner, &ch.agent_hash).map_err(|e| {
                if e.kind() == std::io::ErrorKind::InvalidData {
                    changed(&ch.file, e.to_string())
                } else {
                    internal(e)
                }
            })?,
        );
    }
    let unedited = Ack {
        files: a
            .files
            .iter()
            .filter(|f| !checked.iter().any(|ch| ch.file == f.file))
            .cloned()
            .collect::<Vec<AckFile>>(),
    };
    let (staged, installed) = submit::stage(shared, &unedited);
    let edited: Vec<Value> = checked
        .iter()
        .zip(&kept)
        .map(|(ch, k)| {
            json!({"file": ch.file, "agent_hash": ch.agent_hash, "owner_hash": ch.owner_hash,
                   "agent_copy": k, "agent_size": ch.agent.len()})
        })
        .collect();
    let record: Vec<(String, String, String)> = checked
        .iter()
        .map(|ch| {
            (
                ch.file.clone(),
                ch.owner_hash.clone(),
                ch.agent_hash.clone(),
            )
        })
        .collect();
    let id = c.id.clone();
    let filer = c.actor_kind.clone();
    let result = json!({
        "installed": installed.iter().map(|(f, h)| json!({"file": f, "content_hash": h})).collect::<Vec<_>>(),
        "edited": edited,
    });
    let after = shared
        .store
        .write(Origin::owner(), move |tx| {
            tx.approve_command(&id, Redecision::keep())?;
            for (file, hash) in &installed {
                submit::ack_policy(tx, file, hash)?;
            }
            for (file, owner, agent) in &record {
                tx.set_policy(
                    &format!("ack:{file}"),
                    owner,
                    EventDraft::new(EventKind::PolicyLoosened)
                        .field("what", "ack")
                        .field(
                            "detail",
                            json!({"file": file, "content_hash": owner, "edited": true,
                                   "agent_hash": agent}),
                        ),
                )?;
            }
            let names: Vec<&str> = record.iter().map(|(f, ..)| f.as_str()).collect();
            let text = if installed.is_empty() {
                format!(
                    "profile files acknowledged with the owner's changes: {}",
                    names.join(", ")
                )
            } else {
                format!(
                    "profile files acknowledged: {}; with the owner's changes: {}",
                    submit::files_of(&installed),
                    names.join(", ")
                )
            };
            // I4: the owner's own approve of herdd's ack raises no notice.
            submit::loosened_notice(tx, &filer, CommandKind::Ack, &text)?;
            tx.set_command_result(&id, &result)
        })
        .await
        .map_err(store_error)?;
    // The copies go in place only after the transaction that records them: the edited copy
    // over the live file first (unless an agent wrote it again meanwhile), then the
    // acknowledged copies.
    for l in lives {
        let _ = l.commit();
    }
    submit::commit(acked);
    submit::commit(staged);
    drop(held);
    profile_watch::reload(shared).await;
    profile_watch::scan(shared, false).await;
    Ok(submit::result(&after, false))
}
