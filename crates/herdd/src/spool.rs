//! Spool replay (wire.md section 9): at start before the socket accepts requests, then on
//! every scan; channel `spool`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use herd_protocol::spool::{spool_file_name, spoolable, SpoolFile};
use herd_protocol::{methods, parse_ms, CommandKind, EventKind, Response};
use herd_store::model::{EventDraft, Origin, Subject};

use crate::dispatch::{self, Transport};
use crate::state::Shared;

enum Entry {
    Good(PathBuf, Box<SpoolFile>),
    Bad(PathBuf, String),
}

fn list(dir: &Path) -> Vec<Entry> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let path = e.path();
        if !path.is_file() || path.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        match std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|b| serde_json::from_slice::<SpoolFile>(&b).map_err(|e| e.to_string()))
        {
            Ok(f) => out.push(Entry::Good(path, Box::new(f))),
            Err(why) => out.push(Entry::Bad(path, format!("malformed: {why}"))),
        }
    }
    out
}

async fn reject(
    shared: &Shared,
    path: &Path,
    command: String,
    session: Option<String>,
    code: &str,
    message: String,
) {
    let rejected = shared.home.spool_rejected_dir();
    let _ = std::fs::create_dir_all(&rejected);
    if let Some(name) = path.file_name() {
        let _ = std::fs::rename(path, rejected.join(name));
    }
    let code = code.to_string();
    let _ = shared
        .store
        .write(Origin::herdd(), move |tx| {
            let mut subject = Subject::none();
            subject.session = session.clone();
            tx.append_event(
                EventDraft::new(EventKind::SpoolRejected)
                    .subject(subject.clone())
                    .field("command", command.clone())
                    .field("code", code.clone())
                    .field("message", message.clone()),
            )?;
            tx.append_event(
                EventDraft::new(EventKind::NoticeRaised)
                    .subject(subject)
                    .field("kind", "spool")
                    .field(
                        "text",
                        format!("spooled command {command} was rejected: {message}"),
                    ),
            )?;
            Ok::<(), herd_store::Error>(())
        })
        .await;
}

/// Replays the whole spool once.
pub(crate) async fn replay(shared: &Arc<Shared>) {
    let dir = shared.home.spool_dir();
    let mut good = Vec::new();
    for e in list(&dir) {
        match e {
            Entry::Good(p, f) => good.push((p, f)),
            Entry::Bad(p, why) => {
                let stem = p
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                reject(shared, &p, stem, None, "bad_request", why).await;
            }
        }
    }
    good.sort_by(|a, b| {
        (a.1.spooled_at.as_str(), a.1.params.id.as_str())
            .cmp(&(b.1.spooled_at.as_str(), b.1.params.id.as_str()))
    });
    let max_age_d = shared
        .profile()
        .profile
        .as_ref()
        .map(|p| p.watch.spool_max_age_d)
        .unwrap_or(7) as i64;
    for (path, f) in good {
        // wire.md section 4, rule 4: a file from another api or rev waits for a herdd that speaks
        // it (a restarted daemon after an upgrade); the version is not a reason to reject.
        // It still ages out like any other file.
        let age_ok = parse_ms(&f.spooled_at)
            .map(|at| shared.now() - at <= max_age_d * 86_400_000)
            .unwrap_or(false);
        if age_ok && (f.api != herd_protocol::API || f.rev != herd_protocol::REV) {
            continue;
        }
        let session = f.ctx.as_ref().and_then(|c| c.session.clone());
        let id = f.params.id.clone();
        let name_ok =
            path.file_name().and_then(|n| n.to_str()) == Some(spool_file_name(&id).as_str());
        let kind = CommandKind::parse(&f.params.kind).ok();
        let kind_ok =
            f.method == methods::CMD_SUBMIT && kind.is_some_and(|k| spoolable(k, &f.params.params));
        if !name_ok || !kind_ok || !age_ok {
            let why = if !name_ok {
                "misnamed"
            } else if !kind_ok {
                "not a kind that may be spooled"
            } else {
                "too old"
            };
            reject(shared, &path, id, session, "refused", why.to_string()).await;
            continue;
        }
        let req = f.to_request();
        match dispatch::handle(shared, req, Transport::Spool(f.spooled_at.clone())).await {
            Response::Ok { result, .. } => {
                let status = result
                    .pointer("/command/status")
                    .and_then(|s| s.as_str())
                    .unwrap_or("");
                if status == "refused" {
                    reject(
                        shared,
                        &path,
                        id,
                        session,
                        "refused",
                        "the command was refused".into(),
                    )
                    .await;
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
            Response::Err { error, .. } => {
                if error.code == herd_protocol::ErrorCode::Unavailable {
                    continue;
                }
                reject(
                    shared,
                    &path,
                    id,
                    session,
                    error.code.as_str(),
                    error.message,
                )
                .await;
            }
        }
    }
}

/// Replays on every spool scan.
pub(crate) async fn run(shared: Arc<Shared>) {
    loop {
        tokio::time::sleep(shared.timings.spool_scan).await;
        replay(&shared).await;
    }
}
