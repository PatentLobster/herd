//! Editing the profile from the board (profile.md section 4, "Editing from the board"; wire.md
//! "Editing the profile"): `profile.read`, `profile.write` and `profile.set`, for the owner on
//! the web only (the dispatcher refuses every other caller with `refused`, `not_allowed`).
//!
//! A write is checked as herd checks the file when it loads it (a TOML syntax error with its
//! line and column, then [`ack::check_edit`], then the acknowledged profile loaded with the new
//! copy in a scratch directory), refused when the live file changed since the `base_hash` the
//! board read, and otherwise put over the live file by temporary file and rename with the
//! live file's mode ([`ack::stage_live`]; a missing `policy.toml` or `rules.toml` is created
//! with [`ack::create_live`]). Then the profile watcher scans at once, exactly as for a change
//! made by hand: what only tightens is installed, anything else waits in an `ack` for the
//! owner's approve. A write never approves anything.
//!
//! `check: true` is the dry run: the same checks, nothing written, and the result says what the
//! write would do against the approved copy, change by change ([`edit::preview`]).
//!
//! A `profile.set` on a live file that already has a change waiting for the owner is weighed
//! apart from that change when it can be: when the waiting change doesn't touch its keys, the
//! same set is made on the approved copy ([`edit::on_approved`]). The answer's `yours` is what
//! the owner's change does there and `already_waiting` what else waits in the file, which this
//! change didn't make. A change of the owner's that only tightens is then installed with the
//! write, as the watcher installs a tightening, so it applies at once; the waiting change keeps
//! waiting in its `ack`. Nothing that loosens is installed without the owner's approve.

use std::sync::Arc;

use herd_profile::{ack, edit};
use herd_protocol::{CommandKind, ErrorBody, ErrorCode};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::board_api::read_file;
use crate::profile_watch;
use crate::state::{lock, Shared};

/// `profile.read` params.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadParams {
    /// Default `policy.toml`.
    #[serde(default)]
    file: Option<String>,
}

/// `profile.write` params.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WriteParams {
    file: String,
    text: String,
    /// The `hash` `profile.read` gave (`absent` for a file that does not exist). Required to
    /// write; with `check` it may be left out.
    #[serde(default)]
    base_hash: Option<String>,
    #[serde(default)]
    check: bool,
}

/// `profile.set` params: one `path` and `value`, or `sets`, several applied in order and
/// checked and written as one change.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetParams {
    file: String,
    #[serde(default)]
    path: Option<Value>,
    /// The new value; null or left out removes the key.
    #[serde(default)]
    value: Option<Value>,
    #[serde(default)]
    sets: Option<Vec<SetOne>>,
    #[serde(default)]
    base_hash: Option<String>,
    #[serde(default)]
    check: bool,
}

/// One key of a `profile.set` with `sets`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetOne {
    path: Value,
    #[serde(default)]
    value: Option<Value>,
}

/// The most keys one `profile.set` changes.
const SETS_MAX: usize = 16;

/// The files the board may edit: the three TOML files, and each `harness/*.toml` the live
/// profile or its acknowledged copy has.
fn files(shared: &Shared) -> Vec<String> {
    let mut out: Vec<String> = ["profile.toml", "policy.toml", "rules.toml"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let mut harness = std::collections::BTreeSet::new();
    for dir in [shared.home.profile_dir(), shared.home.acked_dir()] {
        let Ok(entries) = std::fs::read_dir(dir.join("harness")) else {
            continue;
        };
        for e in entries.flatten() {
            if let Some(n) = e.file_name().to_str() {
                let rel = format!("harness/{n}");
                if edit::editable(&rel) {
                    harness.insert(rel);
                }
            }
        }
    }
    out.extend(harness);
    out
}

fn allowed(shared: &Shared, file: &str) -> Result<(), ErrorBody> {
    if edit::editable(file) && files(shared).iter().any(|f| f == file) {
        return Ok(());
    }
    Err(ErrorBody::bad_param(
        "file",
        format!(
            "{file} is not a file the board edits: profile.toml, policy.toml, rules.toml or a \
             harness manifest the profile has"
        ),
    )
    .detail("file", file))
}

fn internal(e: impl std::fmt::Display) -> ErrorBody {
    ErrorBody::new(ErrorCode::Internal, e.to_string())
}

fn hash_of(b: Option<&[u8]>) -> String {
    b.map(ack::content_hash)
        .unwrap_or_else(|| ack::ABSENT.to_string())
}

fn changed(file: &str, live_hash: &str, base: &str) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::Precondition,
        format!("{file} changed since you read it: its hash is {live_hash}, not {base}"),
    )
    .detail("reason", "changed")
    .detail("file", file)
    .detail("hash", live_hash)
    .next("read the file again, then make your change on the new version")
}

/// The live and approved bytes of `file`.
/// The live copy and the approved copy, each None when there is none.
type Copies = (Option<Vec<u8>>, Option<Vec<u8>>);

fn read_both(shared: &Shared, file: &str) -> Result<Copies, ErrorBody> {
    let live = read_file(&shared.home.profile_dir(), file)
        .map_err(|e| ErrorBody::bad_param("file", e).detail("file", file))?;
    let approved = read_file(&shared.home.acked_dir(), file).unwrap_or(None);
    Ok((live, approved))
}

/// A new copy, checked.
struct Prepared {
    live: Option<Vec<u8>>,
    live_hash: String,
    hash: String,
    errors: Vec<Value>,
    preview: edit::Preview,
}

/// The checks of a new copy of `file`: the base hash, the size, the syntax, the file's own
/// checks, then the acknowledged profile loaded with it. Nothing is written.
fn prepare(
    shared: &Shared,
    file: &str,
    text: &str,
    base: Option<&str>,
) -> Result<Prepared, ErrorBody> {
    let (live, approved) = read_both(shared, file)?;
    let live_hash = hash_of(live.as_deref());
    if let Some(b) = base {
        if b != live_hash {
            return Err(changed(file, &live_hash, b));
        }
    }
    if text.len() > ack::EDIT_MAX {
        return Err(ErrorBody::bad_param(
            "text",
            format!(
                "{file} may be at most {} KiB here: edit it in the profile directory",
                ack::EDIT_MAX / 1024
            ),
        ));
    }
    let bytes = text.as_bytes();
    let mut errors: Vec<Value> = Vec::new();
    if let Some(e) = edit::syntax_error(text) {
        errors.push(
            json!({"file": file, "line": e.line, "column": e.column, "key": null,
                           "message": e.message, "suggestion": null}),
        );
    }
    if errors.is_empty() {
        for e in errors_of(shared, file, text)? {
            errors.push(
                json!({"file": e.file, "line": e.line, "column": null, "key": e.key,
                               "message": e.message, "suggestion": e.suggestion}),
            );
        }
    }
    let approved_text = approved.as_deref().map(String::from_utf8_lossy);
    let preview = edit::preview(file, approved_text.as_deref(), text);
    Ok(Prepared {
        live,
        live_hash,
        hash: ack::content_hash(bytes),
        errors,
        preview,
    })
}

/// The errors herd finds in `text` (TOML that parses) as the new `file`: the file's own checks,
/// then the acknowledged profile loaded with it, only what this copy brings.
fn errors_of(
    shared: &Shared,
    file: &str,
    text: &str,
) -> Result<Vec<herd_profile::files::ProfileError>, ErrorBody> {
    let bytes = text.as_bytes();
    let list = ack::check_edit(file, bytes);
    if !list.is_empty() {
        return Ok(list);
    }
    let with = herd_profile::check_acked_with(&shared.home, &[(file.to_string(), bytes.to_vec())])
        .map_err(internal)?;
    let before = herd_profile::check_acked_with(&shared.home, &[]).map_err(internal)?;
    Ok(with
        .into_iter()
        .filter(|e| {
            !before
                .iter()
                .any(|b| b.file == e.file && b.key == e.key && b.message == e.message)
        })
        .map(|mut e| {
            if e.line.is_none() && e.file == file {
                e.line = e
                    .key
                    .as_deref()
                    .and_then(|k| herd_profile::files::key_line(text, k));
            }
            e
        })
        .collect())
}

/// A `profile.set` made on the approved copy as well ([`edit::on_approved`]): the owner's own
/// change, apart from what already waits in the live file.
struct Own {
    /// The approved copy with the change made in it, and its hash.
    text: String,
    hash: String,
    /// The hash of the approved copy it was made on.
    approved_hash: String,
    /// Some when it is free or only tightens and the live file has a change that waits: the
    /// write installs it at once, so the owner's change doesn't wait for that change.
    install: Option<ack::ChangeClass>,
}

fn no_base() -> ErrorBody {
    ErrorBody::bad_param(
        "base_hash",
        "a write names the hash it starts from (profile.read's hash, or \"absent\")",
    )
}

fn preview_fields(out: &mut serde_json::Map<String, Value>, p: &edit::Preview) {
    out.insert("class".into(), json!(p.class));
    out.insert("waits".into(), json!(p.waits));
    out.insert("changes".into(), json!(p.changes));
    out.insert("diff".into(), json!(p.diff));
    out.insert("diff_truncated".into(), json!(p.diff_truncated));
}

fn invalid(file: &str, errors: Vec<Value>) -> ErrorBody {
    let first = &errors[0];
    let at = match (first["line"].as_u64(), first["column"].as_u64()) {
        (Some(l), Some(c)) => format!(" line {l} column {c}"),
        (Some(l), None) => format!(" line {l}"),
        _ => String::new(),
    };
    let more = match errors.len() {
        1 => String::new(),
        n => format!(" (and {} more)", n - 1),
    };
    let mut body = ErrorBody::new(
        ErrorCode::BadRequest,
        format!(
            "{}{at}: {}{more}",
            first["file"].as_str().unwrap_or(file),
            first["message"].as_str().unwrap_or("does not check out")
        ),
    )
    .detail("param", "text")
    .detail("reason", "invalid")
    .detail("file", file)
    .detail("errors", Value::Array(errors.clone()));
    if let Some(l) = first["line"].as_u64() {
        body = body.detail("line", l);
    }
    body
}

/// Checks `text` as the new `file`; with `check` answers what a write would do, else writes it
/// and lets the profile watcher install it or file the owner's `ack`. `own`, for a
/// `profile.set`: the owner's change made on the approved copy, installed with the write when
/// it applies at once though the live file has a change that waits.
async fn check_or_write(
    shared: &Arc<Shared>,
    file: String,
    text: String,
    base: Option<String>,
    check: bool,
    extra: serde_json::Map<String, Value>,
    own: Option<Own>,
) -> Result<Value, ErrorBody> {
    if !check && base.is_none() {
        return Err(no_base());
    }
    let own_hash = own.as_ref().map(|o| o.hash.clone());
    let held = shared.profile_lock.lock().await;
    let s = shared.clone();
    let (f2, t2, b2) = (file.clone(), text.clone(), base.clone());
    let prepared = tokio::task::spawn_blocking(move || prepare(&s, &f2, &t2, b2.as_deref()))
        .await
        .map_err(internal)??;
    let mut out = extra;
    out.insert("file".into(), json!(file));
    out.insert("base_hash".into(), json!(prepared.live_hash));
    out.insert("hash".into(), json!(prepared.hash));
    let same = prepared.live.as_deref() == Some(text.as_bytes());
    if check {
        out.insert("check".into(), json!(true));
        out.insert("ok".into(), json!(prepared.errors.is_empty()));
        out.insert("errors".into(), Value::Array(prepared.errors));
        out.insert("changed".into(), json!(!same));
        preview_fields(&mut out, &prepared.preview);
        return Ok(Value::Object(out));
    }
    if !prepared.errors.is_empty() {
        return Err(invalid(&file, prepared.errors));
    }
    preview_fields(&mut out, &prepared.preview);
    if same {
        out.insert("written".into(), json!(false));
        drop(held);
        return Ok(finish(
            shared,
            &file,
            &prepared.hash,
            own_hash.as_deref(),
            out,
        ));
    }
    let home = shared.home.clone();
    let (f2, live_hash) = (file.clone(), prepared.live_hash.clone());
    let wrote = tokio::task::spawn_blocking(move || {
        if live_hash == ack::ABSENT {
            match ack::create_live(&home, &f2, text.as_bytes()) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                Err(e) => Err(e),
            }
        } else {
            match ack::stage_live(&home, &f2, text.as_bytes(), &live_hash) {
                Ok(staged) => staged.commit(),
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Ok(false),
                Err(e) => Err(e),
            }
        }
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    if !wrote {
        let now = tokio::task::spawn_blocking({
            let s = shared.clone();
            let f = file.clone();
            move || read_both(&s, &f).map(|(l, _)| hash_of(l.as_deref()))
        })
        .await
        .map_err(internal)??;
        return Err(changed(&file, &now, &prepared.live_hash));
    }
    // The owner's own change that applies at once, apart from what waits in the live file:
    // installed as the watcher installs a tightening (recorded as herdd's, over the recorded
    // copy), and only over the approved copy it was made on.
    let mut installed = false;
    if let Some((o, class)) = own.and_then(|o| o.install.map(|c| (o, c))) {
        installed = install_own(shared, &file, o, class).await.unwrap_or(false);
    }
    drop(held);
    out.insert("written".into(), json!(true));
    if installed {
        profile_watch::reload(shared).await;
    }
    // The watcher takes it from here, now rather than at its next poll: a tightening is
    // installed, anything else waits in an ack the owner approves.
    profile_watch::scan(shared, false).await;
    Ok(finish(
        shared,
        &file,
        &prepared.hash,
        own_hash.as_deref(),
        out,
    ))
}

/// Installs `o`, the owner's change made on the approved copy, when that copy is still the one
/// it was made on, it checks out, and the profile has been acknowledged. The caller holds the
/// profile lock. True when it is in place.
async fn install_own(
    shared: &Arc<Shared>,
    file: &str,
    o: Own,
    class: ack::ChangeClass,
) -> Result<bool, ErrorBody> {
    if !shared.profile().acked {
        return Ok(false);
    }
    let s = shared.clone();
    let (f, t, base) = (file.to_string(), o.text.clone(), o.approved_hash.clone());
    let staged = tokio::task::spawn_blocking(move || -> Result<Option<ack::Staged>, ErrorBody> {
        let (_, approved) = read_both(&s, &f)?;
        if hash_of(approved.as_deref()) != base || !errors_of(&s, &f, &t)?.is_empty() {
            return Ok(None);
        }
        ack::stage_acked_content(&s.home, &f, t.as_bytes())
            .map(Some)
            .map_err(internal)
    })
    .await
    .map_err(internal)??;
    let Some(staged) = staged else {
        return Ok(false);
    };
    Ok(
        profile_watch::record_install(shared, file, &o.hash, Some(o.approved_hash), class, staged)
            .await,
    )
}

/// Adds what herd did with the written copy: `applied` when the acknowledged copy now has its
/// hash, `ack` the command that waits for the owner's approve when one lists it, and
/// `yours.applied` when the acknowledged copy has the owner's own change (`own_hash`, or the
/// whole copy).
fn finish(
    shared: &Shared,
    file: &str,
    hash: &str,
    own_hash: Option<&str>,
    mut out: serde_json::Map<String, Value>,
) -> Value {
    let approved = read_file(&shared.home.acked_dir(), file)
        .ok()
        .flatten()
        .map(|b| ack::content_hash(&b));
    let pending = lock(&shared.pending)
        .iter()
        .find(|p| p.file == file && p.content_hash == hash)
        .and_then(|p| p.command.clone());
    let applied = approved.as_deref() == Some(hash);
    if let Some(Value::Object(y)) = out.get_mut("yours") {
        let own = own_hash.is_some() && approved.as_deref() == own_hash;
        y.insert("applied".into(), json!(applied || own));
    }
    out.insert("applied".into(), json!(applied));
    out.insert("ack".into(), json!(pending));
    Value::Object(out)
}

/// `profile.read {file}`.
pub(crate) async fn read(shared: &Arc<Shared>, p: ReadParams) -> Result<Value, ErrorBody> {
    let file = p.file.unwrap_or_else(|| "policy.toml".to_string());
    allowed(shared, &file)?;
    let s = shared.clone();
    let f = file.clone();
    let (live, approved) = tokio::task::spawn_blocking(move || read_both(&s, &f))
        .await
        .map_err(internal)??;
    let hash = hash_of(live.as_deref());
    let approved_hash = hash_of(approved.as_deref());
    let mut out = serde_json::Map::new();
    out.insert("file".into(), json!(file));
    out.insert("files".into(), json!(files(shared)));
    out.insert("exists".into(), json!(live.is_some()));
    out.insert("hash".into(), json!(hash));
    out.insert("approved_hash".into(), json!(approved_hash));
    let text = match &live {
        Some(b) if b.len() > ack::EDIT_MAX => {
            out.insert(
                "error".into(),
                json!(format!(
                    "{file} is larger than {} KiB: edit it in the profile directory",
                    ack::EDIT_MAX / 1024
                )),
            );
            None
        }
        Some(b) => match std::str::from_utf8(b) {
            Ok(t) => Some(t.to_string()),
            Err(_) => {
                out.insert("error".into(), json!(format!("{file} is not UTF-8 text")));
                None
            }
        },
        None => Some(String::new()),
    };
    let doc = edit::doc_json;
    out.insert("doc".into(), json!(text.as_deref().and_then(doc)));
    let approved_text = approved.as_deref().map(String::from_utf8_lossy);
    out.insert(
        "approved_doc".into(),
        json!(approved_text.as_deref().and_then(doc)),
    );
    // How the live file stands against the approved copy, and the ack that waits for it.
    let class = match (&text, &live) {
        (Some(t), Some(_)) => edit::class_word(ack::classify(&file, approved_text.as_deref(), t)),
        (_, None) if approved.is_some() => "guarded",
        (_, None) => "unchanged",
        _ => "guarded",
    };
    out.insert("class".into(), json!(class));
    let pending = lock(&shared.pending)
        .iter()
        .find(|p| p.file == file)
        .map(|p| json!({"content_hash": p.content_hash, "command": p.command}));
    out.insert("pending".into(), json!(pending));
    out.insert("text".into(), json!(text));
    if file == "policy.toml" {
        let kinds: Vec<Value> = CommandKind::ALL
            .iter()
            .filter_map(|k| {
                let d = herd_profile::policy::compiled_default(*k)?;
                let m = herd_profile::policy::compiled_max(*k)?;
                Some(json!({"kind": k.as_str(), "default": d.as_str(), "max": m.as_str()}))
            })
            .collect();
        out.insert("kinds".into(), Value::Array(kinds));
    }
    Ok(Value::Object(out))
}

/// `profile.write {file, text, base_hash, check}`.
pub(crate) async fn write(shared: &Arc<Shared>, p: WriteParams) -> Result<Value, ErrorBody> {
    allowed(shared, &p.file)?;
    check_or_write(
        shared,
        p.file,
        p.text,
        p.base_hash,
        p.check,
        serde_json::Map::new(),
        None,
    )
    .await
}

/// `profile.set {file, path, value, base_hash, check}`: one key set, or removed with a null
/// value, comments and order kept; then as `profile.write`.
pub(crate) async fn set(shared: &Arc<Shared>, p: SetParams) -> Result<Value, ErrorBody> {
    allowed(shared, &p.file)?;
    let list: Vec<(Value, Option<Value>)> = match (&p.path, &p.sets) {
        (Some(path), None) => vec![(path.clone(), p.value.clone())],
        (None, Some(sets)) if !sets.is_empty() && sets.len() <= SETS_MAX && p.value.is_none() => {
            sets.iter()
                .map(|s| (s.path.clone(), s.value.clone()))
                .collect()
        }
        (None, Some(_)) => {
            return Err(ErrorBody::bad_param(
                "sets",
                format!("sets has 1 to {SETS_MAX} keys, each with its own path and value"),
            ))
        }
        _ => {
            return Err(ErrorBody::bad_param(
                "path",
                "give path (and value), or sets, not both",
            ))
        }
    };
    // As profile.write: a write names the copy the owner saw the dry run of.
    if !p.check && p.base_hash.is_none() {
        return Err(no_base());
    }
    let mut paths = Vec::with_capacity(list.len());
    for (path, _) in &list {
        paths.push(edit::path_of(path).map_err(|e| ErrorBody::bad_param("path", e))?);
    }
    let s = shared.clone();
    let f = p.file.clone();
    let (live, approved) = tokio::task::spawn_blocking(move || read_both(&s, &f))
        .await
        .map_err(internal)??;
    let live_hash = hash_of(live.as_deref());
    if let Some(b) = &p.base_hash {
        if *b != live_hash {
            return Err(changed(&p.file, &live_hash, b));
        }
    }
    let text = match &live {
        Some(b) => String::from_utf8(b.clone())
            .map_err(|_| ErrorBody::bad_param("file", format!("{} is not UTF-8 text", p.file)))?,
        // A policy or rules file starts from its schema line.
        None if matches!(p.file.as_str(), "policy.toml" | "rules.toml") => {
            "schema = 0\n".to_string()
        }
        None => {
            return Err(ErrorBody::new(
                ErrorCode::NotFound,
                format!("there is no {} to change", p.file),
            )
            .detail("file", p.file.clone()))
        }
    };
    let sets: Vec<(&[edit::Seg], Option<&Value>)> = paths
        .iter()
        .zip(&list)
        .map(|(path, (_, value))| (path.as_slice(), value.as_ref().filter(|v| !v.is_null())))
        .collect();
    let mut new = text.clone();
    for (path, value) in &sets {
        new = edit::set(&new, path, *value).map_err(|e| ErrorBody::bad_param("path", e))?;
    }
    // The owner's own change, apart from what already waits in the live file: made on the
    // approved copy too when the waiting change doesn't touch its keys. `yours` is what it does
    // there; `already_waiting` what else waits in the file, which this change didn't make.
    let approved_text = approved
        .as_deref()
        .map(|b| String::from_utf8_lossy(b).into_owned());
    let own = edit::on_approved(&text, approved_text.as_deref(), &sets);
    let yours = own
        .as_deref()
        .map(|o| edit::preview(&p.file, approved_text.as_deref(), o));
    let already = match &own {
        Some(o) if *o != new => Some(edit::preview(&p.file, Some(o), &new)).filter(|w| w.waits),
        Some(_) => None,
        None => (live.is_some()
            && live != approved
            && ack::classify(&p.file, approved_text.as_deref(), &new) == ack::ChangeClass::Guarded)
            .then(|| edit::preview(&p.file, approved_text.as_deref(), &text)),
    };
    let own = own.map(|o| {
        let class = ack::classify(&p.file, approved_text.as_deref(), &o);
        let waiting = live != approved;
        let install = (waiting
            && matches!(class, ack::ChangeClass::Free | ack::ChangeClass::Tighten))
        .then_some(class);
        Own {
            hash: ack::content_hash(o.as_bytes()),
            text: o,
            approved_hash: hash_of(approved.as_deref()),
            install,
        }
    });
    let mut extra = serde_json::Map::new();
    extra.insert("yours".into(), json!(yours));
    extra.insert("already_waiting".into(), json!(already));
    match &p.path {
        Some(path) => extra.insert("path".into(), path.clone()),
        None => extra.insert(
            "sets".into(),
            Value::Array(
                list.iter()
                    .map(|(path, value)| json!({"path": path, "value": value}))
                    .collect(),
            ),
        ),
    };
    extra.insert("text".into(), json!(new));
    check_or_write(shared, p.file, new, Some(live_hash), p.check, extra, own).await
}
